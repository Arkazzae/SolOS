//! Functional SIO2 serial transport with explicitly disconnected ports.
//!
//! Independently implemented from register facts and SDK packet builders:
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/sio/sio2man/src/sio2man.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/input/padman/src/padData.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/memorycard/mcman/src/mcsio2.c>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/SIO/Sio2.cpp>
//! <https://psi-rockin.github.io/ps2tek/index.html#sio2registers>
//!
//! The supported SDK profile has equal 9-bit input/output lengths in SEND3
//! (bits8..16 /18..26). Unequal lengths, mixed PIO/DMA input and differing DMA
//! block geometry remain explicit errors, rather than guessed wire protocols.
//! DMA supplies one padded block per descriptor; its stride is independent of
//! the serial length. Only serial bytes are clocked to the absent device.
//! Padding is an explicit functional profile, not a hardware capture: default
//! FF agrees with PCSX2's disconnected-pad/card full-block path; Zero is an
//! optional profile value. Neither produces a connected-device identification.
//!
//! SEND3[0] prepares a new batch as in PCSX2. CTRL start has priority over the
//! simultaneously retained reset bits (SDK writes3BC then3BD), preserving input.
//! Completion requires a nonempty descriptor list and actual consumed bytes.
//! The bridge additionally waits for an armed DMA12 destination to accept its
//! bytes before publishing the functional transfer IRQ. No cycle timing claim.
use crate::mc::MemoryCard;
use std::{collections::VecDeque, fmt};

pub const BASE: u32 = 0x1f80_8200;
pub const IRQ: u32 = 1 << 17;
pub const FIFO_CAPACITY: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported(&'static str),
    Capacity,
}
impl Error {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Unsupported(reason) => reason,
            Self::Capacity => "SIO2 functional FIFO capacity exceeded",
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SIO2: {}", self.reason())
    }
}
impl std::error::Error for Error {}

/// What a descriptor's first byte found waiting. SEND3 port fields 0 and 1
/// address each port's pad; fields 2 and 3 address its slot-1 memory card,
/// which is how MCMAN's `(((port & 1) + 2) & 3)` builds its descriptors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Device {
    Pad(usize),
    Card(usize),
    Absent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DmaPadding {
    #[default]
    Ones,
    Zero,
}
impl DmaPadding {
    fn value(self) -> u8 {
        match self {
            Self::Ones => 0xff,
            Self::Zero => 0,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Input {
    Pio,
    Dma { block_bytes: u32, blocks: u32 },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Descriptor {
    port: u8,
    length: u32,
}

pub mod buttons {
    pub const SELECT: u16 = 1 << 0;
    pub const L3: u16 = 1 << 1;
    pub const R3: u16 = 1 << 2;
    pub const START: u16 = 1 << 3;
    pub const UP: u16 = 1 << 4;
    pub const RIGHT: u16 = 1 << 5;
    pub const DOWN: u16 = 1 << 6;
    pub const LEFT: u16 = 1 << 7;
    pub const L2: u16 = 1 << 8;
    pub const R2: u16 = 1 << 9;
    pub const L1: u16 = 1 << 10;
    pub const R1: u16 = 1 << 11;
    pub const TRIANGLE: u16 = 1 << 12;
    pub const CIRCLE: u16 = 1 << 13;
    pub const CROSS: u16 = 1 << 14;
    pub const SQUARE: u16 = 1 << 15;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PadState {
    pub connected: bool,
    pub config_mode: bool,
    pub analog_mode: bool,
    pub pressure_mode: bool,
    pub buttons: u16,
    pub right_stick: (u8, u8),
    pub left_stick: (u8, u8),
    pub pressure: [u8; 12],
    /// Which poll byte drives each motor, as the last 0x4d command set it;
    /// 0xff 0xff is the factory answer of a pad nobody has mapped.
    pub vibration_map: [u8; 2],
}
impl PadState {
    fn set_buttons(&mut self, held: u16) {
        use buttons::*;
        self.buttons = held;
        // A digital host pad has two pressure levels. Use the byte order
        // in ps2sdk's padButtonStatus, including when enabling mode 0x79
        // with buttons already held.
        self.pressure = [
            RIGHT, LEFT, UP, DOWN, TRIANGLE, CIRCLE, CROSS, SQUARE, L1, R1, L2, R2,
        ]
        .map(|mask| if held & mask == 0 { 255 } else { 0 });
    }
}

impl Default for PadState {
    fn default() -> Self {
        Self {
            connected: false,
            config_mode: false,
            analog_mode: true,
            pressure_mode: false,
            buttons: 0xffff,
            right_stick: (0x80, 0x80),
            left_stick: (0x80, 0x80),
            pressure: [0; 12],
            vibration_map: [0xff, 0xff],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub batch_id: u64,
    pub control: u32,
    pub interrupt_status: u32,
    pub response: [u32; 3],
    pub input_bytes: usize,
    pub output_bytes: usize,
    pub active: bool,
    pub descriptor: usize,
    pub wire_bytes: u64,
    pub input_padding_bytes: u64,
    pub completed_batches: u64,
    pub dma_padding: DmaPadding,
    pub pad_connected: [bool; 2],
    pub pad_buttons: [u16; 2],
    pub card_connected: [bool; 2],
    pub card_commands: [u64; 2],
    pub card_auth_commands: [u64; 2],
    pub card_unknown_commands: [u64; 2],
    pub card_last_command: [u8; 2],
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Sio2 {
    batch_id: u64,
    send3: [u32; 16],
    port_control: [u32; 8],
    control: u32,
    response: [u32; 3],
    unknown: [u32; 2],
    interrupt_status: u32,
    last_input: u8,
    last_output: u8,
    input: VecDeque<u8>,
    output: VecDeque<u8>,
    source: Option<Input>,
    prepared: bool,
    active: bool,
    complete: bool,
    irq_emitted: bool,
    descriptors: Vec<Descriptor>,
    descriptor: usize,
    packet_byte: u32,
    ports_seen: u8,
    missing: u16,
    wire_bytes: u64,
    input_padding_bytes: u64,
    completed_batches: u64,
    dma_padding: DmaPadding,
    pads: [PadState; 2],
    cards: [MemoryCard; 2],
    current_device: Device,
    current_command: u8,
    last_query_index: u8,
    card_packet: Vec<u8>,
    trace_in: Vec<u8>,
    trace_out: Vec<u8>,
}
impl Default for Sio2 {
    fn default() -> Self {
        Self::new()
    }
}
impl Sio2 {
    pub fn new() -> Self {
        Self {
            batch_id: 0,
            send3: [0; 16],
            port_control: [0; 8],
            control: 0,
            response: [0, 0xf, 0],
            unknown: [0; 2],
            interrupt_status: 0,
            last_input: 0,
            last_output: 0xff,
            input: VecDeque::new(),
            output: VecDeque::new(),
            source: None,
            prepared: false,
            active: false,
            complete: false,
            irq_emitted: false,
            descriptors: Vec::new(),
            descriptor: 0,
            packet_byte: 0,
            ports_seen: 0,
            missing: 0,
            wire_bytes: 0,
            input_padding_bytes: 0,
            completed_batches: 0,
            dma_padding: DmaPadding::Ones,
            pads: [PadState::default(), PadState::default()],
            cards: [MemoryCard::new(), MemoryCard::new()],
            current_device: Device::Absent,
            current_command: 0,
            last_query_index: 0,
            card_packet: Vec::new(),
            trace_in: Vec::new(),
            trace_out: Vec::new(),
        }
    }
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            batch_id: self.batch_id,
            control: self.control,
            interrupt_status: self.interrupt_status,
            response: self.response,
            input_bytes: self.input.len(),
            output_bytes: self.output.len(),
            active: self.active,
            descriptor: self.descriptor,
            wire_bytes: self.wire_bytes,
            input_padding_bytes: self.input_padding_bytes,
            completed_batches: self.completed_batches,
            dma_padding: self.dma_padding,
            pad_connected: [self.pads[0].connected, self.pads[1].connected],
            pad_buttons: [self.pads[0].buttons, self.pads[1].buttons],
            card_connected: [self.cards[0].is_present(), self.cards[1].is_present()],
            card_commands: [self.cards[0].commands(), self.cards[1].commands()],
            card_auth_commands: [self.cards[0].auth_commands(), self.cards[1].auth_commands()],
            card_unknown_commands: [
                self.cards[0].unknown_commands(),
                self.cards[1].unknown_commands(),
            ],
            card_last_command: [self.cards[0].last_command(), self.cards[1].last_command()],
        }
    }
    pub fn connect_pad(&mut self, port: u8) {
        if let Some(pad) = self.pads.get_mut(port as usize) {
            pad.connected = true;
        }
    }
    pub fn disconnect_pad(&mut self, port: u8) {
        if let Some(pad) = self.pads.get_mut(port as usize) {
            pad.connected = false;
        }
    }
    pub fn set_pad_buttons(&mut self, port: u8, buttons: u16) {
        if let Some(pad) = self.pads.get_mut(port as usize) {
            pad.set_buttons(buttons);
        }
    }
    pub fn press_button(&mut self, port: u8, button_mask: u16) {
        if let Some(pad) = self.pads.get_mut(port as usize) {
            pad.set_buttons(pad.buttons & !button_mask);
        }
    }
    pub fn release_button(&mut self, port: u8, button_mask: u16) {
        if let Some(pad) = self.pads.get_mut(port as usize) {
            pad.set_buttons(pad.buttons | button_mask);
        }
    }
    pub fn set_pad_sticks(&mut self, port: u8, left: (u8, u8), right: (u8, u8)) {
        if let Some(pad) = self.pads.get_mut(port as usize) {
            pad.left_stick = left;
            pad.right_stick = right;
        }
    }
    pub fn pads(&self) -> [PadState; 2] {
        self.pads
    }
    pub fn restore_pads(&mut self, pads: [PadState; 2]) {
        self.pads = pads;
    }
    /// Plug a freshly formatted 8 MiB card into a port's slot 1.
    pub fn connect_card(&mut self, port: u8) {
        if let Some(card) = self.cards.get_mut(port as usize) {
            card.connect_formatted();
        }
    }
    /// Slot 1 of a port hosting a saved image; false refuses bytes that are
    /// not a whole card and leaves the slot as it was.
    pub fn connect_card_image(&mut self, port: u8, rows: Vec<u8>) -> bool {
        self.cards
            .get_mut(port as usize)
            .is_some_and(|card| card.connect_image(rows))
    }
    /// A borrowed view of one port's card, for a host that reads its image.
    pub fn card(&self, port: usize) -> Option<&MemoryCard> {
        self.cards.get(port)
    }
    /// Both card slots for a host that saves files onto them itself
    /// (ioman's `mcs` file layer).
    pub fn cards_mut(&mut self) -> [&mut MemoryCard; 2] {
        let [first, second] = &mut self.cards;
        [first, second]
    }
    pub fn disconnect_card(&mut self, port: u8) {
        if let Some(card) = self.cards.get_mut(port as usize) {
            card.disconnect();
        }
    }
    pub fn cards(&self) -> [MemoryCard; 2] {
        self.cards.clone()
    }
    pub fn restore_cards(&mut self, cards: [MemoryCard; 2]) {
        self.cards = cards;
    }
    pub fn set_dma_padding(&mut self, padding: DmaPadding) -> Result<(), Error> {
        if self.active || !self.input.is_empty() || !self.output.is_empty() {
            return Err(Error::Unsupported(
                "cannot change SIO2 padding during a transfer",
            ));
        }
        self.dma_padding = padding;
        Ok(())
    }
    fn prepare(&mut self) {
        self.batch_id = self.batch_id.wrapping_add(1);
        self.input.clear();
        self.output.clear();
        self.source = None;
        self.prepared = true;
        self.active = false;
        self.complete = false;
        self.irq_emitted = false;
        self.descriptors.clear();
        self.descriptor = 0;
        self.packet_byte = 0;
        self.ports_seen = 0;
        self.missing = 0;
        self.response = [0, 0xf, 0];
        self.current_device = Device::Absent;
        self.current_command = 0;
        self.last_query_index = 0;
        self.card_packet.clear();
    }
    fn plan(&self) -> Result<Vec<Descriptor>, Error> {
        let mut plan = Vec::new();
        for &word in &self.send3 {
            let input = (word >> 8) & 0x1ff;
            let output = (word >> 18) & 0x1ff;
            if word & ((1 << 17) | (1 << 27)) != 0 {
                return Err(Error::Unsupported(
                    "SIO2 requires verified equal 9-bit SEND3 lengths",
                ));
            }
            if input == 0 && output == 0 {
                break;
            }
            if input != output {
                return Err(Error::Unsupported(
                    "SIO2 requires verified equal 9-bit SEND3 lengths",
                ));
            }
            plan.push(Descriptor {
                port: (word & 3) as u8,
                length: input,
            });
        }
        if plan.is_empty() {
            return Err(Error::Unsupported(
                "empty SIO2 transfer has no verified completion",
            ));
        }
        Ok(plan)
    }
    fn validate_geometry(
        &self,
        plan: &[Descriptor],
        block_bytes: u32,
        blocks: u32,
    ) -> Result<(), Error> {
        if block_bytes == 0
            || !block_bytes.is_multiple_of(4)
            || block_bytes as usize > FIFO_CAPACITY
        {
            return Err(Error::Unsupported("unsupported SIO2 DMA block size"));
        }
        if blocks as usize != plan.len() || plan.iter().any(|d| d.length > block_bytes) {
            return Err(Error::Unsupported(
                "SIO2 DMA requires one complete block per descriptor",
            ));
        }
        Ok(())
    }
    pub(crate) fn batch_id(&self) -> u64 {
        self.batch_id
    }
    pub(crate) fn configure_dma(&mut self, block_bytes: u32, blocks: u32) -> Result<(), Error> {
        let plan = self.plan()?;
        self.validate_geometry(&plan, block_bytes, blocks)?;
        match self.source {
            None => {
                self.source = Some(Input::Dma {
                    block_bytes,
                    blocks,
                })
            }
            Some(Input::Dma {
                block_bytes: old_bytes,
                blocks: old_blocks,
            }) if old_bytes == block_bytes && old_blocks == blocks => {}
            _ => return Err(Error::Unsupported("mixed or changed SIO2 DMA/PIO geometry")),
        }
        Ok(())
    }
    pub(crate) fn validate_output_dma(&self, block_bytes: u32, blocks: u32) -> Result<bool, Error> {
        match self.source {
            None => Ok(false),
            Some(Input::Dma {
                block_bytes: input_bytes,
                blocks: input_blocks,
            }) if block_bytes == input_bytes && blocks == input_blocks => Ok(true),
            _ => Err(Error::Unsupported(
                "SIO2 input/output DMA block geometry differs",
            )),
        }
    }
    pub fn push_fifo_byte(&mut self, data: u8) -> Result<(), Error> {
        if matches!(self.source, Some(Input::Dma { .. })) {
            return Err(Error::Unsupported("mixed SIO2 PIO and DMA input"));
        }
        if self.input.len() == FIFO_CAPACITY {
            return Err(Error::Capacity);
        }
        self.source = Some(Input::Pio);
        self.last_input = data;
        self.input.push_back(data);
        Ok(())
    }
    pub(crate) fn push_dma_word(&mut self, word: u32) -> bool {
        if self.input.len() > FIFO_CAPACITY - 4 {
            return false;
        }
        self.input.extend(word.to_le_bytes());
        true
    }
    pub(crate) fn peek_dma_word(&self) -> Option<u32> {
        if self.output.len() < 4 {
            return None;
        }
        Some(u32::from_le_bytes(std::array::from_fn(|i| self.output[i])))
    }
    pub(crate) fn consume_dma_word(&mut self) {
        for _ in 0..4 {
            self.last_output = self.output.pop_front().unwrap();
        }
    }
    pub fn pop_fifo_byte(&mut self) -> u8 {
        self.last_output = self.output.pop_front().unwrap_or(0xff);
        self.last_output
    }
    fn handle_pad_byte(&mut self, port: usize, packet_byte: u32, in_byte: u8) -> u8 {
        match packet_byte {
            0 => 0xff,
            1 => {
                self.current_command = in_byte;
                let pad = &self.pads[port];
                if pad.config_mode {
                    0xf3
                } else if pad.pressure_mode {
                    0x79
                } else if pad.analog_mode {
                    0x73
                } else {
                    0x41
                }
            }
            2 => 0x5a,
            _ => {
                let pad = &mut self.pads[port];
                match self.current_command {
                    // Button map: an analog DualShock 2 has its two button
                    // bytes and two sticks; a digital one answers nothing.
                    0x41 => {
                        if pad.analog_mode || pad.pressure_mode {
                            match packet_byte {
                                3 | 4 => 0xff,
                                5 => 0x03,
                                8 => 0x5a,
                                _ => 0x00,
                            }
                        } else {
                            0x00
                        }
                    }
                    0x42 => match packet_byte {
                        3 => (pad.buttons & 0xff) as u8,
                        4 => ((pad.buttons >> 8) & 0xff) as u8,
                        5 => pad.right_stick.0,
                        6 => pad.right_stick.1,
                        7 => pad.left_stick.0,
                        8 => pad.left_stick.1,
                        9..=20 if pad.pressure_mode => pad.pressure[(packet_byte - 9) as usize],
                        _ => 0x00,
                    },
                    0x43 => {
                        if packet_byte == 3 {
                            pad.config_mode = in_byte == 1;
                        }
                        0x00
                    }
                    0x44 => {
                        if packet_byte == 3 {
                            pad.analog_mode = in_byte == 1;
                        }
                        0x00
                    }
                    0x45 => match packet_byte {
                        3 => 0x03,
                        4 => 0x02,
                        5 => 0x01,
                        6 => 0x02,
                        7 => 0x01,
                        _ => 0x00,
                    },
                    0x46 => match packet_byte {
                        5 => 0x01,
                        6 => 0x02,
                        8 => 0x0a,
                        _ => 0x00,
                    },
                    0x47 => match packet_byte {
                        5 => 0x02,
                        7 => 0x01,
                        _ => 0x00,
                    },
                    0x4c => match packet_byte {
                        3 => {
                            self.last_query_index = in_byte;
                            0x00
                        }
                        5 => {
                            if self.last_query_index == 0 {
                                0x04
                            } else {
                                0x07
                            }
                        }
                        6 => {
                            if self.last_query_index == 0 {
                                0x01
                            } else {
                                0x03
                            }
                        }
                        _ => 0x00,
                    },
                    // Vibration map: each write returns the slot's previous
                    // byte, so the driver learns what mapping the pad held.
                    0x4d => match packet_byte {
                        3 => {
                            let previous = pad.vibration_map[0];
                            pad.vibration_map[0] = in_byte;
                            previous
                        }
                        4 => {
                            let previous = pad.vibration_map[1];
                            pad.vibration_map[1] = in_byte;
                            previous
                        }
                        _ => 0xff,
                    },
                    0x4f => {
                        if packet_byte >= 3 && in_byte != 0 {
                            pad.pressure_mode = true;
                        }
                        0x00
                    }
                    _ => 0x00,
                }
            }
        }
    }

    /// Performs only bounded real serial work on already received bytes.
    pub fn advance(&mut self, budget: u32) {
        if !self.active {
            return;
        }
        for _ in 0..budget {
            if self.input.is_empty() || self.output.len() == FIFO_CAPACITY {
                break;
            }
            let descriptor = self.descriptors[self.descriptor];
            let in_byte = self.input.pop_front().unwrap_or(0);
            if self.packet_byte < descriptor.length {
                if self.packet_byte == 0 {
                    self.ports_seen |= 1 << (descriptor.port & 1);
                    let port = (descriptor.port & 1) as usize;
                    if descriptor.port >= 2 {
                        // SEND3 port fields 2 and 3 are the memory cards of
                        // ports 0 and 1, and MCMAN frames every command with
                        // a 0x81 header byte.
                        self.current_device =
                            if in_byte == 0x81 && self.cards[port].is_present() {
                                Device::Card(port)
                            } else {
                                self.missing |= 1 << self.descriptor;
                                Device::Absent
                            };
                    } else if in_byte == 0x01 && self.pads[port].connected {
                        self.current_device = Device::Pad(port);
                    } else {
                        self.current_device = Device::Absent;
                        self.missing |= 1 << self.descriptor;
                    }
                    // Per-descriptor missing bits follow SDK padData callers.
                    // The nibble answers 0x6C's device scan: 0x1 when nothing
                    // the packet addressed is missing, 0xD when something is,
                    // which is what MCMAN's `(stat6c & 0xF000) == 0x1000` and
                    // padData's error bit read as success and failure.
                    let present = if self.missing == 0 { 0x1000 } else { 0xd000 };
                    self.response[0] = present
                        | (self.ports_seen.count_ones() << 8)
                        | (u32::from(self.missing) << 16);
                }
                self.wire_bytes += 1;
                match self.current_device {
                    Device::Pad(port) => {
                        let out_byte = self.handle_pad_byte(port, self.packet_byte, in_byte);
                        self.trace_in.push(in_byte);
                        self.trace_out.push(out_byte);
                        self.output.push_back(out_byte);
                    }
                    Device::Card(port) => {
                        // A card answers the whole command once its last byte
                        // has arrived; the IOP reads replies after the
                        // transfer IRQ anyway, so the reply is emitted whole.
                        self.card_packet.push(in_byte);
                        if self.card_packet.len() as u32 == descriptor.length {
                            let response = self.cards[port].handle_packet(&self.card_packet);
                            self.trace_in.append(&mut self.card_packet.clone());
                            self.trace_out.extend(response.iter());
                            self.output.extend(response);
                            self.card_packet.clear();
                        }
                    }
                    Device::Absent => {
                        self.trace_in.push(in_byte);
                        self.trace_out.push(0xff);
                        self.output.push_back(0xff);
                    }
                }
            } else {
                self.input_padding_bytes += 1;
                self.output.push_back(self.dma_padding.value());
            }
            self.packet_byte += 1;
            let stride = match self.source {
                Some(Input::Dma { block_bytes, .. }) => block_bytes,
                _ => descriptor.length,
            };
            if self.packet_byte == stride {
                self.current_device = Device::Absent;
                self.current_command = 0;
                self.card_packet.clear();
                self.descriptor += 1;
                self.packet_byte = 0;
                if self.descriptor == self.descriptors.len() {
                    self.active = false;
                    self.complete = true;
                    self.prepared = false;
                    self.completed_batches += 1;
                    if std::env::var_os("PS2_SIO2_TRACE").is_some() {
                        let hex = |bytes: &[u8]| bytes
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect::<String>();
                        eprintln!(
                            "SIO2BATCH missing={:04x} stat6c={:08x} in={} out={}",
                            self.missing,
                            self.response[0],
                            hex(&self.trace_in),
                            hex(&self.trace_out)
                        );
                    }
                    self.trace_in.clear();
                    self.trace_out.clear();
                    break;
                }
            }
        }
    }
    pub(crate) fn publish_interrupt(&mut self, output_dma_armed: bool) -> bool {
        if !self.complete || self.irq_emitted || output_dma_armed {
            return false;
        }
        self.irq_emitted = true;
        self.interrupt_status |= 1;
        true
    }
    /// Word register values. The FIFOs are byte ports even for a word access.
    pub fn read_register(&mut self, offset: u32) -> Option<u32> {
        Some(match offset {
            0..=0x3c if offset.is_multiple_of(4) => self.send3[(offset / 4) as usize],
            0x40..=0x5c if offset.is_multiple_of(4) => {
                self.port_control[((offset - 0x40) / 4) as usize]
            }
            0x60 => u32::from(self.last_input),
            0x64 => u32::from(self.pop_fifo_byte()),
            0x68 => self.control,
            0x6c..=0x74 if offset.is_multiple_of(4) => {
                self.response[((offset - 0x6c) / 4) as usize]
            }
            0x78 => self.unknown[0],
            0x7c => self.unknown[1],
            0x80 => self.interrupt_status,
            _ => return None,
        })
    }
    /// Value/mask are byte strobes, so ISTAT W1C and FIFO writes never perform
    /// a destructive read-modify-write of a data port.
    pub fn write_register(&mut self, offset: u32, value: u32, mask: u32) -> Result<bool, Error> {
        if mask == 0 {
            return Ok(offset <= 0x80 && offset.is_multiple_of(4));
        }
        let merge = |old| (old & !mask) | (value & mask);
        match offset {
            0..=0x3c if offset.is_multiple_of(4) => {
                if offset == 0 {
                    self.prepare();
                } else if self.active {
                    return Err(Error::Unsupported(
                        "SIO2 descriptor changed during transfer",
                    ));
                }
                self.send3[(offset / 4) as usize] = merge(self.send3[(offset / 4) as usize]);
            }
            0x40..=0x5c if offset.is_multiple_of(4) => {
                let target = &mut self.port_control[((offset - 0x40) / 4) as usize];
                *target = merge(*target);
            }
            0x60 => {
                if mask & 0xff != 0 {
                    self.push_fifo_byte(value as u8)?;
                }
            }
            0x64 | 0x6c..=0x74 => {} // Read-only response ports.
            0x68 => {
                self.control = merge(self.control);
                if value & mask & 1 != 0 {
                    if self.prepared && !self.active && !self.complete {
                        let plan = self.plan()?;
                        if let Some(Input::Dma {
                            block_bytes,
                            blocks,
                        }) = self.source
                        {
                            self.validate_geometry(&plan, block_bytes, blocks)?;
                        }
                        self.descriptors = plan;
                        self.active = true;
                    }
                } else if value & mask & 0xc != 0 {
                    self.prepare();
                }
            }
            0x78 => self.unknown[0] = merge(self.unknown[0]),
            0x7c => self.unknown[1] = merge(self.unknown[1]),
            0x80 => self.interrupt_status &= !(value & mask),
            _ => return Ok(false),
        }
        Ok(true)
    }
}
