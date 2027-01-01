//! Flipper register model. Register layouts and protocol details were checked
//! against the Dolphin project's HW/{ProcessorInterface,VideoInterface,
//! MemoryInterface,DVD/DVDInterface,SI/SI,EXI/EXI_Channel} sources:
//! <https://github.com/dolphin-emu/dolphin/tree/master/Source/Core/Core/HW>.
//!
//! Timing currently advances one nominal CPU cycle at a time. Disc data is
//! supplied by the host only after a real read; absent devices stay absent.

use crate::memory::MemoryError;
use savestate::{State, state};
use std::cell::Cell;

pub const PI_DI: u32 = 1 << 2;
pub const PI_SI: u32 = 1 << 3;
pub const PI_EXI: u32 = 1 << 4;
pub const PI_AI: u32 = 1 << 5;
pub const PI_DSP: u32 = 1 << 6;
pub const PI_MI: u32 = 1 << 7;
pub const PI_VI: u32 = 1 << 8;
pub const PI_PE_TOKEN: u32 = 1 << 9;
pub const PI_PE_FINISH: u32 = 1 << 10;
pub const PI_CP: u32 = 1 << 11;
const CPU_HZ: u64 = 486_000_000;

pub const PAD_LEFT: u16 = 0x0001;
pub const PAD_RIGHT: u16 = 0x0002;
pub const PAD_DOWN: u16 = 0x0004;
pub const PAD_UP: u16 = 0x0008;
pub const PAD_Z: u16 = 0x0010;
pub const PAD_R: u16 = 0x0020;
pub const PAD_L: u16 = 0x0040;
pub const PAD_A: u16 = 0x0100;
pub const PAD_B: u16 = 0x0200;
pub const PAD_X: u16 = 0x0400;
pub const PAD_Y: u16 = 0x0800;
pub const PAD_START: u16 = 0x1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PadInput {
    pub connected: bool,
    /// Native controller bit order, matching PAD_* constants.
    pub buttons: u16,
    pub stick_x: u8,
    pub stick_y: u8,
    pub c_stick_x: u8,
    pub c_stick_y: u8,
    pub trigger_l: u8,
    pub trigger_r: u8,
    pub analog_a: u8,
    pub analog_b: u8,
}

impl Default for PadInput {
    fn default() -> Self {
        Self {
            connected: true,
            buttons: 0,
            stick_x: 128,
            stick_y: 128,
            c_stick_x: 128,
            c_stick_y: 128,
            trigger_l: 0,
            trigger_r: 0,
            analog_a: 0,
            analog_b: 0,
        }
    }
}

state!(PadInput {
    connected,
    buttons,
    stick_x,
    stick_y,
    c_stick_x,
    c_stick_y,
    trigger_l,
    trigger_r,
    analog_a,
    analog_b
});

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscRequest {
    pub offset: u64,
    pub address: u32,
    pub length: usize,
}

state!(DiscRequest {
    offset,
    address,
    length
});

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ExiChannel {
    regs: [u32; 5],
    command: u32,
    command_bytes: u8,
    cursor: u32,
}

state!(ExiChannel {
    regs,
    command,
    command_bytes,
    cursor
});

// Read acknowledgements let the bus preserve its immutable read API while
// SI input register reads still consume the hardware's new-data latches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ReadAcks(Cell<u8>);

impl State for ReadAcks {
    fn save(&self, out: &mut Vec<u8>) {
        self.0.get().save(out);
    }
    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        let mut bits = 0u8;
        bits.load(input)?;
        if bits & !15 != 0 {
            return Err(savestate::BadState);
        }
        self.0.set(bits);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Devices {
    pub gx: crate::gx::Gx,
    pub dsp: crate::dsp::Dsp,
    pi: [u32; 13],
    vi: [u16; 0x3b],
    mi: [u16; 0x2e],
    cp: [u16; 0x20],
    pe: [u16; 8],
    di: [u32; 10],
    ai: [u32; 4],
    ai_phase: u64,
    di_error: u32,
    /// The drive's audio streaming (DTK), as Dolphin's DVDInterface keeps it: a track (start and
    /// length in bytes) playing from a position, the next one queued, and whether to stop at the
    /// track's end. The position moves a 32-byte block on every 28 samples the audio interface's
    /// stream counter plays, and the block is decoded (Dolphin's StreamADPCM) from bytes the host
    /// reads ahead from the disc.
    dtk_playing: bool,
    dtk_stop: bool,
    dtk_position: u64,
    dtk_start: u64,
    dtk_length: u32,
    dtk_next_start: u64,
    dtk_next_length: u32,
    dtk_samples: u32,
    /// The ADPCM history, two samples a channel.
    dtk_history: [i32; 4],
    /// Disc bytes read ahead for the stream, from `dtk_cache_start`; not in save states (they are
    /// read again).
    dtk_cache: Vec<u8>,
    dtk_cache_start: u64,
    dtk_request: Option<(u64, usize)>,
    dtk_requested: bool,
    /// Decoded stream frames at the stream's rate, not yet mixed into the audio: a host queue.
    dtk_out: std::collections::VecDeque<[i16; 2]>,
    disc_present: bool,
    disc_request: Option<DiscRequest>,
    disc_request_claimed: bool,
    /// CPU clocks until a read the host already served is reported done,
    /// and how it ended (1 read, 2 error): the drive takes its time.
    di_busy: u64,
    di_outcome: u8,
    si: [u32; 16],
    si_buffer: [u8; 128],
    si_read_acks: ReadAcks,
    pub pad: PadInput,
    pad_mode: u8,
    // SI channels 1..3 follow the original device payload in state version 16.
    extra_pads: [PadInput; 3],
    extra_modes: [u8; 3],
    exi: [ExiChannel; 3],
    sram: [u8; 0x44],
    /// Optional caller-supplied, decoded IPL ROM; not a fabricated firmware.
    ipl: Vec<u8>,
    /// Bytes already transmitted by the emulated UART, awaiting host capture.
    /// This output buffer is not a pending guest hardware FIFO.
    uart_output: Vec<u8>,
    cycles: u64,
    vi_phase: u64,
    vi_halfline: u32,
    pub fields: u64,
    si_poll_lines: u32,
    /// The CPU's write-gather pipe: bytes not yet sent as a 32-byte burst.
    /// They go to wherever the PI's write pointer is when the burst leaves.
    pub(crate) gather: [u8; 32],
    pub(crate) gathered: u8,
    /// The graphics FIFO's read pointer reached its breakpoint.
    cp_breakpoint: bool,
    /// Reading stopped at a breakpoint and stays stopped until the game turns the breakpoint's
    /// interrupt off or disables reading (GXDisableBreakPt, GXEnableBreakPt). The SDK's interrupt
    /// handler only turns the breakpoint off, which clears its status: the frame queues of
    /// Neversoft's games and of Shadow the Hedgehog keep the graphics processor at a frame's
    /// breakpoint until the retrace callback moves it, so it does not copy into the picture on
    /// screen. Dolphin resumes at once; with that, those games wait forever.
    cp_halted: bool,
    /// The graphics processor runs behind the CPU, as in Dolphin's single-core mode: new FIFO data
    /// or a CP control write wakes it, and a slot of clocks later it reads commands until their
    /// cost has spent the slot, carrying what it overspent (as a debt) to the next slot. Games
    /// depend on that lag: their breakpoint callbacks move the breakpoint on before the graphics
    /// processor gets there.
    gpu_asleep: bool,
    gpu_wait: u64,
    gpu_slot: u64,
    gpu_debt: u64,
    /// A command the graphics processor could not run, reported by the CPU's next step.
    gpu_fault: Option<String>,
    /// The memory cards in slots A and B (EXI channels 0 and 1, device 0).
    /// Not in save states: the host keeps the cards.
    cards: [Option<Box<crate::card::MemoryCard>>; 2],
}

impl Default for Devices {
    fn default() -> Self {
        let mut vi = [0; 0x3b];
        vi[0] = (240 << 4) | 6;
        vi[1] = 1;
        vi[3] = 429;
        vi[6] = 3;
        vi[7] = 24;
        vi[8] = 3;
        vi[9] = 24;
        vi[0x30 / 2] = 0x1000 | 263;
        vi[0x32 / 2] = 430;
        vi[0x34 / 2] = 0x1000 | 1;
        vi[0x36 / 2] = 1;
        let mut pi = [0; 13];
        pi[0] = 0x10000;
        pi[0x28 / 4] = 0x1ff;
        pi[0x2c / 4] = 0x2465_00b1;
        pi[0x30 / 4] = 0x0249_2492;
        let mut sram = [0; 0x44];
        sram[0x17] = 0x0c; // Stereo, initial configuration complete, English.
        sram[4..6].copy_from_slice(&0x000cu16.to_be_bytes());
        sram[6..8].copy_from_slice(&0xfff0u16.to_be_bytes());
        Self {
            gx: Default::default(),
            dsp: Default::default(),
            pi,
            vi,
            mi: [0; 0x2e],
            cp: [0; 0x20],
            pe: [0; 8],
            di: [0; 10],
            ai: [0x42, 0, 0, 0],
            ai_phase: 0,
            di_error: 0,
            dtk_playing: false,
            dtk_stop: false,
            dtk_position: 0,
            dtk_start: 0,
            dtk_length: 0,
            dtk_next_start: 0,
            dtk_next_length: 0,
            dtk_samples: 0,
            dtk_history: [0; 4],
            dtk_cache: Vec::new(),
            dtk_cache_start: 0,
            dtk_request: None,
            dtk_requested: false,
            dtk_out: std::collections::VecDeque::new(),
            disc_present: false,
            disc_request: None,
            disc_request_claimed: false,
            di_busy: 0,
            di_outcome: 0,
            si: [0; 16],
            si_buffer: [0; 128],
            si_read_acks: ReadAcks::default(),
            pad: PadInput::default(),
            pad_mode: 3,
            extra_pads: [PadInput { connected: false, ..PadInput::default() }; 3],
            extra_modes: [3; 3],
            exi: std::array::from_fn(|_| ExiChannel::default()),
            sram,
            ipl: Vec::new(),
            uart_output: Vec::new(),
            cycles: 0,
            vi_phase: 0,
            vi_halfline: 0,
            fields: 0,
            si_poll_lines: 0,
            gather: [0; 32],
            gathered: 0,
            cp_breakpoint: false,
            cp_halted: false,
            gpu_asleep: true,
            gpu_wait: 0,
            gpu_slot: 0,
            gpu_debt: 0,
            gpu_fault: None,
            cards: [None, None],
        }
    }
}

// IPL contents are external immutable media. The remaining fields include all
// device protocol cursors, pending reads, beam phases and interrupt latches.
state!(Devices {
    gx,
    dsp,
    pi,
    vi,
    mi,
    cp,
    pe,
    di,
    ai,
    ai_phase,
    di_error,
    dtk_playing,
    dtk_stop,
    dtk_position,
    dtk_start,
    dtk_length,
    dtk_next_start,
    dtk_next_length,
    dtk_samples,
    dtk_history,
    disc_present,
    disc_request,
    disc_request_claimed,
    di_busy,
    di_outcome,
    si,
    si_buffer,
    si_read_acks,
    pad,
    pad_mode,
    exi,
    sram,
    cycles,
    vi_phase,
    vi_halfline,
    fields,
    si_poll_lines,
    gather,
    gathered,
    cp_breakpoint,
    cp_halted,
    gpu_asleep,
    gpu_wait,
    gpu_slot,
    gpu_debt
});

/// The stream's bytes read ahead of its position: a quarter of a second at 48 kHz.
const DTK_AHEAD: u64 = 12_000 / 28 * 32;

/// A DTK ADPCM sample from its nibble and the block header's scale (low nibble) and filter (high
/// nibble), with two samples of history at six bits of extra precision (Dolphin's StreamADPCM).
fn dtk_sample(nibble: i32, header: i32, history: &mut [i32]) -> i16 {
    let predicted = match header >> 4 {
        1 => history[0] * 0x3c,
        2 => history[0] * 0x73 - history[1] * 0x34,
        3 => history[0] * 0x62 - history[1] * 0x37,
        _ => 0,
    };
    let predicted = ((predicted + 0x20) >> 6).clamp(-0x20_0000, 0x1f_ffff);
    let current = ((i32::from(((nibble << 12) as u16) as i16) >> (header & 15)) << 6) + predicted;
    history[1] = history[0];
    history[0] = current;
    (current >> 6).clamp(-0x8000, 0x7fff) as i16
}

/// The clocks between waking the graphics processor and its first slot, and its slot when it
/// has no debt (Dolphin's GPU_TIME_SLOT_SIZE).
const GPU_SLOT: u64 = 1000;

fn error(address: u32, message: impl Into<String>) -> MemoryError {
    MemoryError::Device {
        address,
        message: message.into(),
    }
}

impl Devices {
    pub(crate) fn set_card(&mut self, slot: usize, card: Option<crate::card::MemoryCard>) {
        if let Some(card) = &card {
            // The console's SRAM holds the flash ID the card was formatted
            // with, and its checksum.
            let id = card.flash_id();
            self.sram[0x18 + slot * 12..0x24 + slot * 12].copy_from_slice(&id);
            self.sram[0x3e + slot] = id.iter().fold(0u8, |sum, &b| sum.wrapping_add(b)) ^ 0xff;
        }
        if self.cards[slot].is_some() != card.is_some() {
            // Inserted or removed: the EXT interrupt.
            self.exi[slot].regs[0] |= 0x800;
        }
        self.cards[slot] = card.map(Box::new);
        if self.cards[slot].is_some() {
            self.exi[slot].regs[0] |= 0x1000;
        } else {
            self.exi[slot].regs[0] &= !0x1000;
        }
    }

    pub(crate) fn card(&self, slot: usize) -> Option<&crate::card::MemoryCard> {
        self.cards.get(slot)?.as_deref()
    }

    pub(crate) fn card_mut(&mut self, slot: usize) -> Option<&mut crate::card::MemoryCard> {
        self.cards.get_mut(slot)?.as_deref_mut()
    }

    /// The card on `channel` when it is the selected device (chip select 0).
    fn selected_card(&mut self, channel: usize) -> Option<&mut crate::card::MemoryCard> {
        if channel < 2 && (self.exi[channel].regs[0] >> 7) & 7 == 1 {
            self.cards[channel].as_deref_mut()
        } else {
            None
        }
    }

    /// Whether a register's read left something for the next catch-up (a mail taken, an SI buffer read).
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub(crate) fn read_left_work(&self) -> bool {
        self.si_read_acks.0.get() != 0 || self.dsp.quiet_clocks() == 0
    }

    /// Whether a store (of 8 bytes at most) may complete a burst of the write-gather pipe.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub(crate) fn gather_pipe_may_fill(&self) -> bool {
        self.gathered >= 24
    }

    /// Empties the CPU's write-gather pipe without writing it out.
    pub(crate) fn reset_gather_pipe(&mut self) {
        self.gathered = 0;
    }

    /// A write to the GX FIFO port (0xcc008000). The CPU's write-gather pipe
    /// sends 32-byte bursts to the FIFO in RAM the PI points at, wrapping at
    /// its end. While the graphics FIFO is linked to the CPU's (CP control
    /// bit 4), each burst moves the graphics FIFO's write pointer on too, and
    /// wakes the graphics processor, which reads it from RAM later; otherwise, as
    /// while a display list is built or with a separate graphics FIFO, the
    /// bursts only go to RAM (Dolphin's GatherPipeBursted).
    pub fn fifo_write(&mut self, bytes: &[u8], ram: &mut [u8]) -> Result<(), crate::gx::GxError> {
        for &byte in bytes {
            self.gather[usize::from(self.gathered)] = byte;
            self.gathered += 1;
            if self.gathered == 32 {
                self.gathered = 0;
                // Until the PI has a FIFO (its end set), the bursts go nowhere.
                if self.pi[4] == 0 {
                    continue;
                }
                let at = (self.pi[5] & 0x01ff_ffe0) as usize;
                if let Some(slot) = ram.get_mut(at..at + 32) {
                    slot.copy_from_slice(&self.gather);
                }
                let pointer = self.pi[5] & 0x03ff_ffe0;
                self.pi[5] = if pointer == self.pi[4] & 0x03ff_ffe0 {
                    (self.pi[3] & 0x03ff_ffe0) | 0x0400_0000
                } else {
                    (pointer + 32) | (self.pi[5] & 0x0400_0000)
                };
                if self.cp[1] & 0x10 != 0 {
                    let write = self.cp_pointer(0x34);
                    let next = if write == self.cp_pointer(0x24) { self.cp_pointer(0x20) } else { write + 32 };
                    self.set_cp_pointer(0x34, next);
                    // The distance grows with reads disabled too (Dolphin's GatherPipeBursted).
                    let distance = self.cp_pointer(0x30) + 32;
                    self.set_cp_pointer(0x30, distance);
                    self.wake_gpu();
                }
            }
        }
        Ok(())
    }

    /// A graphics FIFO pointer from its two CP registers (low half at
    /// `register`).
    fn cp_pointer(&self, register: usize) -> u32 {
        u32::from(self.cp[register / 2]) | (u32::from(self.cp[register / 2 + 1]) << 16)
    }

    fn set_cp_pointer(&mut self, register: usize, value: u32) {
        self.cp[register / 2] = value as u16;
        self.cp[register / 2 + 1] = (value >> 16) as u16;
    }

    /// Whether the graphics FIFO's read pointer is at its enabled breakpoint.
    fn at_breakpoint(&self) -> bool {
        self.cp[1] & 0x20 != 0 && self.cp_pointer(0x38) == self.cp_pointer(0x3c)
    }

    /// Schedules the graphics processor's next slot, unless one is already due (Dolphin's RunGpu).
    fn wake_gpu(&mut self) {
        if self.gpu_asleep {
            self.gpu_asleep = false;
            self.gpu_wait = GPU_SLOT;
            self.gpu_slot = GPU_SLOT;
        }
    }

    /// The graphics processor's slots come as the CPU's clocks pass; it sleeps when it has
    /// nothing left to do.
    pub fn gpu_tick(&mut self, cycles: u64, ram: &mut [u8]) {
        if self.gpu_asleep {
            return;
        }
        if cycles < self.gpu_wait {
            self.gpu_wait -= cycles;
            return;
        }
        let late = cycles - self.gpu_wait;
        match self.run_gpu((self.gpu_slot + late) as i64, ram) {
            Some(next) => {
                self.gpu_wait = next;
                self.gpu_slot = next;
            }
            None => self.gpu_asleep = true,
        }
    }

    /// A command the graphics processor could not run.
    pub fn take_gpu_fault(&mut self) -> Option<String> {
        self.gpu_fault.take()
    }

    /// The graphics processor reads its FIFO from RAM, 32 bytes at a time,
    /// while reads are enabled, the FIFO holds data, the read pointer is
    /// not at an enabled breakpoint and the slot's clocks last (Dolphin's
    /// RunGpuOnCpu); then the status and the CP interrupt follow the
    /// breakpoint and the watermarks. The clocks until the next slot, or
    /// none when it is idle.
    fn run_gpu(&mut self, clocks: i64, ram: &mut [u8]) -> Option<u64> {
        let mut available = clocks - self.gpu_debt as i64;
        if self.cp[1] & 1 == 0 || self.cp_halted || available < 0 {
            self.cp_breakpoint = self.at_breakpoint();
            self.cp_halted |= self.cp_breakpoint;
            self.gpu_debt = (-available).max(0) as u64;
            return if available >= 0 { None } else { Some(self.gpu_debt + GPU_SLOT) };
        }
        let _phase = crate::phase::enter(crate::phase::GX);
        let bp_enabled = self.cp[1] & 0x20 != 0;
        let bp_target = self.cp_pointer(0x3c);
        let fifo_end = self.cp_pointer(0x24);
        let fifo_base = self.cp_pointer(0x20);
        let mut read = self.cp_pointer(0x38);
        let mut distance = self.cp_pointer(0x30);

        const MAX_BURST: usize = 2048;
        let mut burst = [0u8; MAX_BURST];

        while distance != 0 && !(bp_enabled && read == bp_target) && available >= 0 {
            let to_end = fifo_end.saturating_sub(read) + 32;
            let mut chunk = distance.min(to_end);
            if bp_enabled && bp_target > read {
                chunk = chunk.min(bp_target - read);
            }
            let chunk = ((chunk as usize).min(MAX_BURST)) & !31;
            let chunk = if chunk == 0 { 32 } else { chunk };
            let chunk_u32 = chunk as u32;

            let at = (read & 0x01ff_ffe0) as usize;
            if let Some(bytes) = ram.get(at..at + chunk) {
                burst[..chunk].copy_from_slice(bytes);
            }
            let next = if read + chunk_u32 >= fifo_end + 32 { fifo_base } else { read + chunk_u32 };
            read = next;
            distance = distance.saturating_sub(chunk_u32);
            let result = self.gx.write_fifo(&burst[..chunk], ram);
            available -= std::mem::take(&mut self.gx.cycles) as i64;
            if let Err(error) = result {
                self.set_cp_pointer(0x38, read);
                self.set_cp_pointer(0x30, distance);
                self.gpu_fault = Some(format!("graphics FIFO at {read:#010x}: {error}"));
                self.gpu_debt = 0;
                self.cp_breakpoint = bp_enabled && read == bp_target;
                self.cp_halted |= self.cp_breakpoint;
                return None;
            }
        }
        self.set_cp_pointer(0x38, read);
        self.set_cp_pointer(0x30, distance);
        self.cp_breakpoint = bp_enabled && read == bp_target;
        self.cp_halted |= self.cp_breakpoint;
        self.gpu_debt = (-available).max(0) as u64;
        if available >= 0 { None } else { Some(self.gpu_debt + GPU_SLOT) }
    }

    /// The CP status register: overflow and underflow of the watermarks,
    /// read and command idle, breakpoint.
    pub(crate) fn cp_status(&self) -> u16 {
        let distance = self.cp_pointer(0x30);
        let idle = distance == 0 || self.cp_pointer(0x38) == self.cp_pointer(0x34);
        let commands_idle = distance == 0 || self.at_breakpoint() || self.cp[1] & 1 == 0;
        u16::from(distance > self.cp_pointer(0x28))
            | u16::from(distance < self.cp_pointer(0x2c)) << 1
            | u16::from(idle) << 2
            | u16::from(commands_idle && self.gx.pending_bytes() == 0) << 3
            | u16::from(self.cp_breakpoint) << 4
    }

    fn cp_interrupt(&self) -> bool {
        let status = self.cp_status();
        let control = self.cp[1];
        control & 1 != 0
            && ((status & 0x10 != 0 && control & 2 != 0)
                || (status & 1 != 0 && control & 4 != 0)
                || (status & 2 != 0 && control & 8 != 0))
    }

    /// Host input becomes visible only when the SI next polls/transfers.
    pub fn set_pad(&mut self, input: PadInput) {
        self.pad = input;
    }

    /// All four ports, in SI order. Empty ports do not answer device probes.
    pub fn set_pads(&mut self, [first, second, third, fourth]: [PadInput; 4]) {
        self.pad = first;
        self.extra_pads = [second, third, fourth];
    }

    /// The low byte of a 0x40 poll requests stop, rumble or hard stop.
    pub fn pad_motors(&self) -> [bool; 4] {
        std::array::from_fn(|i| {
            let pad = if i == 0 { self.pad } else { self.extra_pads[i - 1] };
            pad.connected && self.si[0x30 / 4] & (0x80 >> i) != 0
                && self.si[i * 3] & 0x00ff_00ff == 0x0040_0001
        })
    }

    pub(crate) fn save_ports(&self, out: &mut Vec<u8>) {
        self.extra_pads.save(out);
        self.extra_modes.save(out);
    }

    pub(crate) fn load_ports(&mut self, input: &mut &[u8], version: u32) -> Result<(), savestate::BadState> {
        if version == 15 {
            self.extra_pads = [PadInput { connected: false, ..PadInput::default() }; 3];
            self.extra_modes = [3; 3];
        } else {
            self.extra_pads.load(input)?;
            self.extra_modes.load(input)?;
            if self.extra_modes.iter().any(|&mode| mode > 7) {
                return Err(savestate::BadState);
            }
        }
        Ok(())
    }

    /// Drain bytes transmitted through the IPL development UART. Hardware
    /// transfers complete immediately in this coarse peripheral model; output
    /// remains queued here until the host consumes it.
    pub fn take_debug_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.uart_output)
    }

    pub(crate) fn after_load(&mut self) -> Result<(), savestate::BadState> {
        if self.pad_mode > 7 || self.exi.iter().any(|ch| ch.command_bytes > 4) {
            return Err(savestate::BadState);
        }
        if let Some(request) = &self.disc_request
            && (request.length == 0
                || request.length > crate::memory::RAM_SIZE
                || self.di[7] & 1 == 0)
        {
            return Err(savestate::BadState);
        }
        // Reissue only an unserved read. During drive latency RAM already has
        // the bytes, and the next event is the drive's completion interrupt.
        self.disc_request_claimed = self.di_outcome != 0;
        self.dtk_out.clear();
        self.dtk_cache.clear();
        self.dtk_cache_start = 0;
        self.dtk_requested = false;
        self.dtk_request = None;
        self.uart_output.clear();
        Ok(())
    }

    /// Swapping media latches the cover interrupt. Discard read-ahead from the old disc.
    pub fn replace_disc(&mut self) -> Result<(), &'static str> {
        if self.disc_request.is_some() || self.di[7] & 1 != 0 {
            return Err("GameCube disc drive is busy");
        }
        self.set_disc_present(false);
        self.dtk_playing = false;
        self.dtk_stop = false;
        self.dtk_out.clear();
        self.dtk_cache.clear();
        self.dtk_request = None;
        self.dtk_requested = false;
        self.di_error = 0;
        self.set_disc_present(true);
        Ok(())
    }

    pub fn set_disc_present(&mut self, present: bool) {
        if self.disc_present != present {
            self.di[1] |= 4;
        }
        self.disc_present = present;
        self.di[1] = (self.di[1] & !1) | u32::from(!present);
    }

    pub fn load_ipl(&mut self, decoded_rom: &[u8]) -> Result<(), MemoryError> {
        if decoded_rom.len() != 0x20_0000 {
            return Err(error(0xcc00_6800, "IPL ROM must contain exactly 2 MiB"));
        }
        self.ipl = decoded_rom.to_vec();
        Ok(())
    }

    pub fn sram(&self) -> &[u8; 0x44] {
        &self.sram
    }

    pub fn take_disc_request(&mut self) -> Option<DiscRequest> {
        if self.disc_request_claimed {
            return None;
        }
        let request = self.disc_request.clone()?;
        self.disc_request_claimed = true;
        Some(request)
    }

    pub(crate) fn matches_disc_request(&self, request: &DiscRequest) -> bool {
        self.disc_request.as_ref() == Some(request) && self.di[7] & 1 != 0 && self.di_outcome == 0
    }

    /// The host has the bytes in RAM; the drive reports the read done after
    /// a command latency and its transfer time (a quarter of the real
    /// drive's, about 12 MB/s), as games expect reads to finish later than
    /// they start them.
    pub(crate) fn finish_disc_read(&mut self, success: bool) {
        let length = self.disc_request.as_ref().map_or(0, |request| request.length as u64);
        self.di_busy = 50_000 + length * 40;
        self.di_outcome = if success { 1 } else { 2 };
    }

    fn complete_disc_read(&mut self) {
        let success = std::mem::take(&mut self.di_outcome) == 1;
        if success {
            if let Some(request) = &self.disc_request {
                self.di[5] = self.di[5].wrapping_add(request.length as u32);
                self.di[6] = self.di[6].saturating_sub(request.length as u32);
            }
            self.di[0] |= 1 << 4;
            self.di_error = 0;
        } else {
            self.di[0] |= 1 << 2;
            self.di_error = 0x031100;
        }
        self.di[7] &= !1;
        self.disc_request = None;
        self.disc_request_claimed = false;
    }

    /// The stream moves a 32-byte block on every 28 samples played; at a track's end it goes on
    /// with the queued one, or stops if asked to (Dolphin's AdvanceDTK).
    fn advance_dtk(&mut self, samples: u32) {
        self.dtk_samples += samples;
        while self.dtk_samples >= 28 && self.dtk_playing {
            self.dtk_samples -= 28;
            if self.dtk_position >= self.dtk_start + u64::from(self.dtk_length) {
                (self.dtk_position, self.dtk_start, self.dtk_length) =
                    (self.dtk_next_start, self.dtk_next_start, self.dtk_next_length);
                if self.dtk_stop {
                    (self.dtk_stop, self.dtk_playing) = (false, false);
                    break;
                }
                self.dtk_history = [0; 4];
            }
            self.decode_dtk_block();
            self.dtk_position += 32;
        }
        // Read a quarter of a second ahead.
        let cached_end = self.dtk_cache_start + self.dtk_cache.len() as u64;
        if self.dtk_playing && !self.dtk_requested
            && (self.dtk_position < self.dtk_cache_start || self.dtk_position + DTK_AHEAD / 2 > cached_end)
        {
            self.dtk_request = Some((self.dtk_position, DTK_AHEAD as usize));
            self.dtk_requested = true;
        }
    }

    /// The block at the stream's position as 28 frames, scaled by the stream's volume (AIVR), or
    /// silence when its bytes have not been read yet.
    fn decode_dtk_block(&mut self) {
        let at = self.dtk_position.wrapping_sub(self.dtk_cache_start) as usize;
        let Some(block) = self.dtk_cache.get(at..at + 32).map(|b| <[u8; 32]>::try_from(b).unwrap()) else {
            self.dtk_out.extend([[0i16; 2]; 28]);
            return;
        };
        let volume = [self.ai[1] & 0xff, (self.ai[1] >> 8) & 0xff].map(|v| v as i32);
        for &byte in &block[4..] {
            let mut frame = [0i16; 2];
            for (channel, sample) in frame.iter_mut().enumerate() {
                let nibble = if channel == 0 { byte & 15 } else { byte >> 4 };
                let (first, second) = self.dtk_history.split_at_mut(2);
                let history = if channel == 0 { first } else { second };
                let decoded = dtk_sample(i32::from(nibble), i32::from(block[channel]), history);
                *sample = (i32::from(decoded) * volume[channel] >> 8) as i16;
            }
            self.dtk_out.push_back(frame);
        }
        // At most a second waits for the mixer.
        while self.dtk_out.len() > 48_000 {
            self.dtk_out.pop_front();
        }
    }

    /// Whether a host has something to do after this slice: a disc read to serve, the audio
    /// stream to read ahead, the UART's text, or a new field since `fields` (its pad and picture).
    pub(crate) fn host_attention(&self, fields: u64) -> bool {
        (self.disc_request.is_some() && !self.disc_request_claimed)
            || self.dtk_request.is_some() || !self.uart_output.is_empty() || self.fields != fields
    }

    /// The host reads the stream's bytes: where and how many.
    pub fn take_stream_request(&mut self) -> Option<(u64, usize)> {
        self.dtk_request.take()
    }

    pub fn complete_stream_read(&mut self, offset: u64, data: &[u8]) {
        self.dtk_cache.clear();
        self.dtk_cache.extend_from_slice(data);
        self.dtk_cache_start = offset;
        self.dtk_requested = false;
    }

    /// The sound since the last call, as the audio DMA plays it (32 kHz stereo, its pairs as in
    /// RAM) with the disc's stream mixed in, its 48 kHz frames picked at the same times.
    pub fn take_audio(&mut self) -> Vec<i16> {
        let mut audio = self.dsp.take_audio();
        if self.dtk_out.is_empty() {
            return audio;
        }
        let frames = audio.len() / 2;
        if frames == 0 {
            // No DMA: the stream alone, at two thirds of its frames.
            let count = self.dtk_out.len() * 2 / 3;
            audio = (0..count).flat_map(|k| self.dtk_out[k * 3 / 2]).collect();
            self.dtk_out.drain(..(count * 3 / 2).min(self.dtk_out.len()));
            return audio;
        }
        for k in 0..frames {
            if let Some(frame) = self.dtk_out.get(k * 3 / 2) {
                for (out, &stream) in audio[k * 2..k * 2 + 2].iter_mut().zip(frame) {
                    *out = (i32::from(*out) + i32::from(stream)).clamp(-0x8000, 0x7fff) as i16;
                }
            }
        }
        self.dtk_out.drain(..(frames * 3 / 2).min(self.dtk_out.len()));
        audio
    }

    fn di_fail(&mut self, code: u32) {
        self.di_error = code;
        self.di[0] |= 4;
        self.di[7] &= !1;
        self.disc_request = None;
        self.disc_request_claimed = false;
    }

    fn start_di(&mut self, ram: &mut [u8]) {
        let command = (self.di[2] >> 24) as u8;
        if command == 0xe0 {
            self.di[8] = self.di_error | if self.disc_present { 0 } else { 0x0300_0000 };
            self.di[0] |= 16;
            self.di[7] &= !1;
            return;
        }
        if !self.disc_present {
            self.di_fail(0x023a00);
            return;
        }
        match command {
            0xa8 => {
                if self.di[7] & 6 != 2 {
                    self.di_fail(0x052400);
                    return;
                }
                let subtype = self.di[2] & 0xff;
                let (offset, length) = match subtype {
                    0 => (self.di[3] as u64 * 4, self.di[4] as usize),
                    0x40 => (0, 0x20),
                    _ => {
                        self.di_fail(0x052400);
                        return;
                    }
                };
                let length = length.min(self.di[6] as usize);
                if length == 0 || length > crate::RAM_SIZE {
                    self.di_fail(0x052400);
                    return;
                }
                self.disc_request = Some(DiscRequest {
                    offset,
                    address: self.di[5],
                    length,
                });
                self.disc_request_claimed = false;
            }
            // The drive's identity, by DMA: revision, device code, firmware
            // date (the values Dolphin answers with).
            0x12 => {
                let length = (self.di[4] as usize).min(self.di[6] as usize).min(0x20);
                let start = (self.di[5] & 0x01ff_ffe0) as usize;
                let Some(target) = ram.get_mut(start..start + length) else {
                    self.di_fail(0x052100);
                    return;
                };
                let mut reply = [0u8; 0x20];
                reply[..4].copy_from_slice(&0x0000_0002u32.to_be_bytes());
                reply[4..8].copy_from_slice(&0x2006_0526u32.to_be_bytes());
                reply[8..12].copy_from_slice(&0x4100_0000u32.to_be_bytes());
                target.copy_from_slice(&reply[..length]);
                self.di[5] = self.di[5].wrapping_add(length as u32);
                self.di[6] -= length as u32;
                self.di[7] &= !1;
                self.di[0] |= 16;
            }
            // These commands change mechanical state but transfer no data.
            0xab | 0xe3 => {
                self.di[7] &= !1;
                self.di[0] |= 16;
            }
            // Audio streaming: 0 starts a track (offset in words, length in bytes) or queues the
            // next one, (0, 0) stops at the track's end; 1 stops.
            0xe1 => {
                match (self.di[2] >> 16) & 0xff {
                    0 => {
                        let (offset, length) = (u64::from(self.di[3]) << 2, self.di[4]);
                        if offset == 0 && length == 0 {
                            self.dtk_stop = true;
                        } else if !self.dtk_stop {
                            (self.dtk_next_start, self.dtk_next_length) = (offset, length);
                            if !self.dtk_playing {
                                (self.dtk_start, self.dtk_length, self.dtk_position) = (offset, length, offset);
                                self.dtk_history = [0; 4];
                                self.dtk_playing = true;
                            }
                        }
                    }
                    1 => (self.dtk_stop, self.dtk_playing) = (false, false),
                    _ => {
                        self.di_fail(0x052001);
                        return;
                    }
                }
                self.di[7] &= !1;
                self.di[0] |= 16;
            }
            // The stream's status in the immediate buffer: playing, the position (in words, at
            // 32 KiB), the track's start (in words) and its length.
            0xe2 => {
                self.di[8] = match (self.di[2] >> 16) & 0xff {
                    0 => u32::from(self.dtk_playing),
                    1 => ((self.dtk_position & !0x7fff) >> 2) as u32,
                    2 => (self.dtk_start >> 2) as u32,
                    3 => self.dtk_length,
                    _ => {
                        self.di_fail(0x052001);
                        return;
                    }
                };
                self.di[7] &= !1;
                self.di[0] |= 16;
            }
            // The audio buffer's configuration (streaming on or off), as the IPL sends it.
            0xe4 => {
                self.di[7] &= !1;
                self.di[0] |= 16;
            }
            _ => self.di_fail(0x052000),
        }
    }

    pub fn interrupt_cause(&self) -> u32 {
        let mut cause = self.pi[0];
        let di = self.di[0];
        if ((di >> 1) & di & 0x2a != 0) || self.di[1] & 6 == 6 {
            cause |= PI_DI;
        }
        let si = self.si_csr();
        if si & 0xc000_0000 == 0xc000_0000 || si & 0x1800_0000 == 0x1800_0000 {
            cause |= PI_SI;
        }
        if self.cp_interrupt() {
            cause |= PI_CP;
        }
        if self
            .exi
            .iter()
            .any(|ch| ((ch.regs[0] >> 1) & ch.regs[0] & 0x405) != 0)
        {
            cause |= PI_EXI;
        }
        if self.mi[0x1c / 2] & self.mi[0x1e / 2] != 0 {
            cause |= PI_MI;
        }
        if (0..4).any(|i| self.vi[(0x30 + i * 4) / 2] & 0x9000 == 0x9000) {
            cause |= PI_VI;
        }
        if self.dsp.interrupt_pending() {
            cause |= PI_DSP;
        }
        if self.ai[0] & 12 == 12 {
            cause |= PI_AI;
        }
        if self.gx.token_interrupt && self.pe[5] & 1 != 0 {
            cause |= PI_PE_TOKEN;
        }
        if self.gx.draw_done && self.pe[5] & 2 != 0 {
            cause |= PI_PE_FINISH;
        }
        cause
    }

    pub fn interrupt_pending(&self) -> bool {
        self.interrupt_cause() & self.pi[1] & 0xffff != 0
    }

    pub fn xfb_address(&self) -> u32 {
        let top = ((self.vi[0x1c / 2] as u32) << 16) | self.vi[0x1e / 2] as u32;
        let raw = if self.vi[1] & 4 == 0 && self.vi_halfline >= self.field_halflines(false) {
            ((self.vi[0x24 / 2] as u32) << 16) | self.vi[0x26 / 2] as u32
        } else {
            top
        };
        if top & (1 << 28) != 0 {
            (raw & 0x00ff_ffff) << 5
        } else {
            raw & 0x00ff_ffff
        }
    }

    /// The two fields' framebuffers, top then bottom.
    pub fn xfb_fields(&self) -> (u32, u32) {
        let top = ((self.vi[0x1c / 2] as u32) << 16) | self.vi[0x1e / 2] as u32;
        let bottom = ((self.vi[0x24 / 2] as u32) << 16) | self.vi[0x26 / 2] as u32;
        let address = |raw: u32| if top & (1 << 28) != 0 { (raw & 0x00ff_ffff) << 5 } else { raw & 0x00ff_ffff };
        (address(top), address(bottom))
    }

    pub fn interlaced(&self) -> bool {
        self.vi[1] & 4 == 0
    }

    pub fn xfb_stride(&self) -> usize {
        (self.vi[0x48 / 2] & 0xff) as usize * 32
    }
    pub fn xfb_width(&self) -> usize {
        ((self.vi[0x48 / 2] >> 8) & 0x7f) as usize * 16
    }
    pub fn xfb_height(&self) -> usize {
        ((self.vi[0] >> 4) & 0x3ff) as usize
    }

    fn field_halflines(&self, even: bool) -> u32 {
        let blank = if even { 0x10 } else { 0x0c };
        let count = 3 * (self.vi[0] as u32 & 15)
            + 2 * ((self.vi[0] as u32 >> 4) & 0x3ff)
            + (self.vi[(blank + 2) / 2] as u32 & 0x3ff)
            + (self.vi[blank / 2] as u32 & 0x3ff);
        count.max(1)
    }

    /// Clocks during which catching up would only count time: nothing ends, no line starts and no
    /// sample falls due in them. The sample counter counts on by itself, and is only bounded by the
    /// interrupt it may raise and the disc's audio it may need.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub(crate) fn quiet_clocks(&self) -> u64 {
        if self.si_read_acks.0.get() != 0 {
            return 0;
        }
        let mut quiet = self.dsp.quiet_clocks();
        let mut limit = |clocks: u64| quiet = quiet.min(clocks);
        if self.di_busy != 0 {
            limit(self.di_busy);
        }
        for card in self.cards.iter().flatten() {
            if card.busy_clocks() != 0 {
                limit(card.busy_clocks());
            }
        }
        if self.ai[0] & 1 != 0 {
            let period = if self.ai[0] & 2 != 0 { 10_116u64 } else { 15_174u64 };
            let next = period.saturating_sub(self.ai_phase);
            if self.dtk_playing {
                limit(next);
            }
            if self.ai[0] & 16 == 0 {
                let distance = self.ai[3].wrapping_sub(self.ai[2]);
                let distance = if distance == 0 { 1u64 << 32 } else { u64::from(distance) };
                limit(next + (distance - 1).saturating_mul(period));
            }
        }
        if self.vi[1] & 1 != 0 {
            let hlw = (self.vi[3] as u64 & 0x3ff).max(1);
            let halfline_cycles = hlw * if self.vi[0x6c / 2] & 1 == 0 { 36 } else { 18 };
            limit(halfline_cycles.saturating_sub(self.vi_phase));
        }
        if !self.gpu_asleep {
            limit(self.gpu_wait);
        }
        quiet
    }

    pub fn tick(&mut self, cycles: u64) {
        self.apply_si_read_acks();
        if self.di_busy != 0 {
            self.di_busy = self.di_busy.saturating_sub(cycles);
            if self.di_busy == 0 {
                self.complete_disc_read();
            }
        }
        for slot in 0..2 {
            if let Some(card) = self.cards[slot].as_deref_mut()
                && card.tick(cycles)
            {
                self.exi[slot].regs[0] |= 2;
            }
        }
        self.cycles = self.cycles.wrapping_add(cycles);
        if self.ai[0] & 1 != 0 {
            // GameCube's actual dividers produce ~48043/~32028 Hz.
            let period = if self.ai[0] & 2 != 0 {
                10_116u64
            } else {
                15_174u64
            };
            let elapsed = self.ai_phase as u128 + cycles as u128;
            let samples = (elapsed / period as u128) as u64;
            self.ai_phase = (elapsed % period as u128) as u64;
            let old = self.ai[2];
            self.ai[2] = old.wrapping_add(samples as u32);
            if self.dtk_playing {
                self.advance_dtk(samples as u32);
            }
            let distance = self.ai[3].wrapping_sub(old) as u64;
            let distance = if distance == 0 { 1u64 << 32 } else { distance };
            if samples >= distance && self.ai[0] & 16 == 0 {
                self.ai[0] |= 8;
            }
        }
        if self.vi[1] & 1 == 0 {
            return;
        }
        let hlw = (self.vi[3] as u64 & 0x3ff).max(1);
        // HLW counts samples of the 13.5 MHz picture: 36 CPU clocks each with
        // the 27 MHz VI clock, 18 with the 54 MHz one (progressive output).
        let halfline_cycles = hlw * if self.vi[0x6c / 2] & 1 == 0 { 36 } else { 18 };
        self.vi_phase = self.vi_phase.saturating_add(cycles);
        while self.vi_phase >= halfline_cycles {
            self.vi_phase -= halfline_cycles;
            self.vi_halfline += 1;
            let odd = self.field_halflines(false);
            let total = odd + self.field_halflines(true);
            if self.vi_halfline == odd {
                self.fields = self.fields.wrapping_add(1);
            }
            if self.vi_halfline >= total {
                self.vi_halfline = 0;
                self.fields = self.fields.wrapping_add(1);
            }
            for i in 0..4 {
                let high = self.vi[(0x30 + i * 4) / 2];
                let hct = self.vi[(0x32 + i * 4) / 2] as u64 & 0x7ff;
                if 1 + self.vi_halfline / 2 == (high & 0x7ff) as u32
                    && self.vi_halfline & 1 == u32::from(hct > hlw)
                {
                    self.vi[(0x30 + i * 4) / 2] |= 0x8000;
                }
            }
            if self.vi_halfline & 1 == 0 {
                self.si_poll_lines += 1;
                let interval = ((self.si[0x30 / 4] >> 16) & 0x3ff).max(7);
                if self.si_poll_lines >= interval {
                    self.si_poll_lines = 0;
                    self.poll_pad();
                }
            }
        }
    }

    fn port(&mut self, channel: usize) -> (PadInput, &mut u8) {
        if channel == 0 {
            (self.pad, &mut self.pad_mode)
        } else {
            (self.extra_pads[channel - 1], &mut self.extra_modes[channel - 1])
        }
    }

    fn pad_data(p: PadInput, mode: u8) -> [u8; 8] {
        let buttons = (p.buttons & 0x1f7f) | 0x80;
        let low = match mode {
            0 | 5..=7 => {
                ((p.c_stick_x as u32) << 24)
                    | ((p.c_stick_y as u32) << 16)
                    | (((p.trigger_l >> 4) as u32) << 12)
                    | (((p.trigger_r >> 4) as u32) << 8)
                    | ((p.analog_a as u32) & 0xf0)
                    | ((p.analog_b as u32) >> 4)
            }
            1 => {
                (((p.c_stick_x >> 4) as u32) << 28)
                    | (((p.c_stick_y >> 4) as u32) << 24)
                    | ((p.trigger_l as u32) << 16)
                    | ((p.trigger_r as u32) << 8)
                    | ((p.analog_a as u32) & 0xf0)
                    | ((p.analog_b as u32) >> 4)
            }
            2 => {
                (((p.c_stick_x >> 4) as u32) << 28)
                    | (((p.c_stick_y >> 4) as u32) << 24)
                    | (((p.trigger_l >> 4) as u32) << 20)
                    | (((p.trigger_r >> 4) as u32) << 16)
                    | ((p.analog_a as u32) << 8)
                    | p.analog_b as u32
            }
            3 => {
                ((p.c_stick_x as u32) << 24)
                    | ((p.c_stick_y as u32) << 16)
                    | ((p.trigger_l as u32) << 8)
                    | p.trigger_r as u32
            }
            _ => {
                ((p.c_stick_x as u32) << 24)
                    | ((p.c_stick_y as u32) << 16)
                    | ((p.analog_a as u32) << 8)
                    | p.analog_b as u32
            }
        };
        let [b0, b1] = buttons.to_be_bytes();
        let [l0, l1, l2, l3] = low.to_be_bytes();
        [b0, b1, p.stick_x, p.stick_y, l0, l1, l2, l3]
    }

    fn poll_pad(&mut self) {
        self.apply_si_read_acks();
        for channel in 0..4 {
            if self.si[0x30 / 4] & (0x80 >> channel) == 0 {
                continue;
            }
            let base = channel * 3;
            let command = self.si[base];
            let (pad, mode) = self.port(channel);
            if pad.connected {
                if command >> 16 & 0xff == 0x40 {
                    *mode = ((command >> 8) & 7) as u8;
                }
                let bytes = Self::pad_data(pad, *mode);
                self.si[base + 1] = u32::from_be_bytes(bytes[..4].try_into().unwrap());
                self.si[base + 2] = u32::from_be_bytes(bytes[4..].try_into().unwrap());
                self.si[0x38 / 4] |= 0x2000_0000 >> (channel * 8);
                self.si[0x34 / 4] |= 1 << 28;
            } else {
                self.si[channel * 3 + 1] = 0x8000_0000;
                self.si[0x38 / 4] |= 0x0800_0000 >> (channel * 8);
            }
        }
    }

    fn start_si(&mut self) {
        let csr = self.si[0x34 / 4];
        let channel = ((csr >> 1) & 3) as usize;
        let mut response = [0; 10];
        let mut response_size = 0usize;
        let [command, parameter, ..] = self.si_buffer;
        let (pad, mode) = self.port(channel);
        if pad.connected {
            match command {
                0 | 0xff => {
                    response[..3].copy_from_slice(&[9, 0, 0]);
                    response_size = 3;
                }
                0x40 => {
                    *mode = parameter & 7;
                    response[..8].copy_from_slice(&Self::pad_data(pad, *mode));
                    response_size = 8;
                }
                0x41 | 0x42 => {
                    response.copy_from_slice(&[0, 0x80, 128, 128, 128, 128, 0, 0, 0, 0]);
                    response_size = 10;
                }
                _ => {}
            }
        }
        self.si[0x34 / 4] &= !(1 | (1 << 29));
        if response_size == 0 {
            self.si[0x34 / 4] |= 1 << 29;
            self.si[0x38 / 4] |= 0x0800_0000 >> (channel * 8);
        } else {
            let requested = ((csr >> 8) & 0x7f) as usize;
            let requested = if requested == 0 { 128 } else { requested };
            let copied = response_size.min(requested);
            self.si_buffer[..copied].copy_from_slice(&response[..copied]);
            if requested != response_size {
                self.si[0x38 / 4] |=
                    (if requested > response_size { 1 } else { 2 }) << (24 - channel * 8);
                self.si[0x34 / 4] |= 1 << 29;
            }
        }
        self.si[0x34 / 4] |= 1 << 31;
    }

    fn si_status(&self) -> u32 {
        let mut status = self.si[0x38 / 4];
        let acks = self.si_read_acks.0.get();
        for channel in 0..4 {
            if acks & (1 << channel) != 0 {
                status &= !(0x2000_0000 >> (channel * 8));
            }
        }
        status
    }

    fn si_csr(&self) -> u32 {
        let csr = self.si[0x34 / 4];
        if self.si_status() & 0x2020_2020 == 0 {
            csr & !(1 << 28)
        } else {
            csr
        }
    }

    fn apply_si_read_acks(&mut self) {
        if self.si_read_acks.0.get() == 0 {
            return;
        }
        self.si[0x38 / 4] = self.si_status();
        self.si_read_acks.0.set(0);
        if self.si[0x38 / 4] & 0x2020_2020 == 0 {
            self.si[0x34 / 4] &= !(1 << 28);
        }
    }

    /// MMIO offset within 0x0c000000/0xcc000000. Unknown registers fail.
    pub fn read(&self, offset: u32, size: usize) -> Result<u64, MemoryError> {
        if (0x5000..0x5040).contains(&offset) {
            return self.dsp.read(offset, size);
        }
        if !matches!(size, 1 | 2 | 4 | 8) || offset as usize & (size - 1) != 0 {
            return Err(error(
                0xcc00_0000 | offset,
                "invalid MMIO read width/alignment",
            ));
        }
        let mut value = 0;
        for i in 0..size {
            let address = offset + i as u32;
            let (register, width) = Self::register(address)
                .ok_or_else(|| error(0xcc00_0000 | address, "unimplemented MMIO register"))?;
            let raw = self.read_register(register)?;
            let shift = (width - 1 - (address - register) as usize) * 8;
            value = (value << 8) | ((raw as u64 >> shift) & 0xff);
        }
        Ok(value)
    }

    pub fn write(
        &mut self,
        offset: u32,
        size: usize,
        value: u64,
        ram: &mut [u8],
    ) -> Result<(), MemoryError> {
        if (0x8000..0x9000).contains(&offset) {
            if !matches!(size, 1 | 2 | 4 | 8) {
                return Err(error(0xcc00_0000 | offset, "invalid FIFO write width"));
            }
            return self
                .fifo_write(&value.to_be_bytes()[8 - size..], ram)
                .map_err(|e| error(0xcc00_0000 | offset, e.to_string()));
        }
        if (0x5000..0x5040).contains(&offset) {
            return self.dsp.write(offset, size, value, ram);
        }
        if !matches!(size, 1 | 2 | 4 | 8) || offset as usize & (size - 1) != 0 {
            return Err(error(
                0xcc00_0000 | offset,
                "invalid MMIO write width/alignment",
            ));
        }
        // Build register-sized writes before mutation. Partial writes carry a
        // byte-enable mask so W1C latches in untouched lanes remain intact.
        let mut writes: Vec<(u32, u32, u32)> = Vec::with_capacity(4);
        for i in 0..size {
            let address = offset + i as u32;
            let (register, width) = Self::register(address)
                .ok_or_else(|| error(0xcc00_0000 | address, "unimplemented MMIO register"))?;
            let shift = (width - 1 - (address - register) as usize) * 8;
            let byte = ((value >> ((size - 1 - i) * 8)) & 0xff) as u32;
            if let Some((_, bits, mask)) = writes.last_mut().filter(|entry| entry.0 == register) {
                *bits |= byte << shift;
                *mask |= 0xff << shift;
            } else {
                writes.push((register, byte << shift, 0xff << shift));
            }
        }
        for (register, bits, mask) in writes {
            self.write_register(register, bits, mask, ram)?;
        }
        Ok(())
    }

    fn register(offset: u32) -> Option<(u32, usize)> {
        let half = offset & !1;
        let word = offset & !3;
        match offset {
            0x0000..=0x003f if matches!(half, 0 | 2 | 4 | 6 | 0x20..=0x3e) => Some((half, 2)),
            // The CP's performance counters.
            0x0040..=0x007f => Some((half, 2)),
            0x1000..=0x100f => Some((half, 2)),
            // The PE's bounding box and performance counters.
            0x1010..=0x102f => Some((half, 2)),
            0x2000..=0x2075 => Some((half, 2)),
            0x3000..=0x3033 if word != 0x3008 => Some((word, 4)),
            0x4000..=0x405b if matches!(half - 0x4000, 0..=0x10 | 0x1c..=0x24 | 0x32..=0x5a) => {
                Some((half, 2))
            }
            0x6000..=0x6027 => Some((word, 4)),
            0x6400..=0x643f => Some((word, 4)),
            0x6480..=0x64ff => Some((word, 4)),
            0x6800..=0x683b => Some((word, 4)),
            0x6c00..=0x6c0f => Some((word, 4)),
            _ => None,
        }
    }

    fn read_register(&self, register: u32) -> Result<u32, MemoryError> {
        Ok(match register {
            0 => self.cp_status() as u32,
            0x0002..=0x003e => self.cp[register as usize / 2] as u32,
            // Performance counters, not counted: they read 0 (as in Dolphin).
            0x0040..=0x007e => 0,
            0x100e => self.gx.token as u32,
            0x1000..=0x100c => self.pe[(register as usize - 0x1000) / 2] as u32,
            // Not tracked yet: the bounding box and the counters read 0.
            0x1010..=0x102e => 0,
            0x202c => 1 + self.vi_halfline / 2,
            0x202e => {
                1 + (self.vi_halfline & 1) * (self.vi[3] as u32 & 0x3ff)
                    + (self.vi_phase / if self.vi[0x6c / 2] & 1 == 0 { 36 } else { 18 }) as u32
            }
            0x2000..=0x2074 => self.vi[(register as usize - 0x2000) / 2] as u32,
            0x3000 => self.interrupt_cause(),
            0x3004..=0x3030 => self.pi[(register as usize - 0x3000) / 4],
            0x4000..=0x405a => self.mi[(register as usize - 0x4000) / 2] as u32,
            0x6000..=0x6024 => self.di[(register as usize - 0x6000) / 4],
            0x6434 => self.si_csr(),
            0x6438 => self.si_status(),
            0x6400..=0x642c => {
                let index = (register as usize - 0x6400) / 4;
                if !index.is_multiple_of(3) {
                    self.si_read_acks
                        .0
                        .set(self.si_read_acks.0.get() | (1 << (index / 3)));
                }
                self.si[index]
            }
            0x6430 | 0x643c => self.si[(register as usize - 0x6400) / 4],
            0x6480..=0x64fc => u32::from_be_bytes(
                self.si_buffer[(register as usize - 0x6480)..][..4]
                    .try_into()
                    .unwrap(),
            ),
            0x6800..=0x6838 => {
                let offset = register as usize - 0x6800;
                self.exi[offset / 20].regs[offset % 20 / 4]
            }
            0x6c00..=0x6c0c => self.ai[(register as usize - 0x6c00) / 4],
            _ => return Err(error(0xcc00_0000 | register, "unimplemented MMIO register")),
        })
    }

    fn write_register(
        &mut self,
        register: u32,
        bits: u32,
        mask: u32,
        ram: &mut [u8],
    ) -> Result<(), MemoryError> {
        let old = self.read_register(register)?;
        let value = (old & !mask) | bits;
        match register {
            0 => return Err(error(0xcc00_0000, "CP status is read-only")),
            0x0002..=0x003e => {
                // FIFO pointers are 32-byte aligned, within 64 MiB.
                let value = match register {
                    0x20..=0x3e if register & 2 == 0 => value & 0xffe0,
                    0x20..=0x3e => value & 0x03ff,
                    _ => value,
                };
                self.cp[register as usize / 2] = value as u16;
                // A breakpoint no longer enabled stops counting at once; reads go on when
                // the graphics processor's next slot comes.
                if register == 0x02 && self.cp[1] & 0x20 == 0 {
                    self.cp_breakpoint = false;
                }
                if register == 0x02 && self.cp[1] & 3 != 3 {
                    self.cp_halted = false;
                }
                if matches!(register, 0x02 | 0x04) {
                    self.wake_gpu();
                }
            }
            0x0040..=0x007e => {}
            0x100a => {
                // PE interrupt acknowledgements are write-only W1C bits;
                // the two low bits retain the source interrupt enables.
                if bits & mask & 4 != 0 {
                    self.gx.token_interrupt = false;
                }
                if bits & mask & 8 != 0 {
                    self.gx.draw_done = false;
                }
                self.pe[5] = value as u16 & 3;
            }
            0x100e => return Err(error(0xcc00_100e, "PE token is read-only")),
            0x1000..=0x100c => self.pe[(register as usize - 0x1000) / 2] = value as u16,
            0x1010..=0x102e => {}
            0x2002 => {
                self.vi[1] = value as u16 & 0x03fd;
                if value & 2 != 0 {
                    for i in 0..4 {
                        self.vi[(0x30 + i * 4) / 2] = 0;
                    }
                    self.vi_halfline = 0;
                    self.vi_phase = 0;
                }
            }
            0x202c | 0x202e => {
                return Err(error(
                    0xcc00_0000 | register,
                    "VI beam position writes are not implemented",
                ));
            }
            0x2000..=0x2074 => self.vi[(register as usize - 0x2000) / 2] = value as u16,
            0x3000 => self.pi[0] &= !(bits & mask & 0xffff),
            0x300c | 0x3010 | 0x3014 => {
                self.pi[(register as usize - 0x3000) / 4] = value & 0x03ff_ffe0
            }
            0x302c => return Err(error(0xcc00_302c, "Flipper revision is read-only")),
            0x3004..=0x3030 => self.pi[(register as usize - 0x3000) / 4] = value,
            0x4000..=0x405a => self.mi[(register as usize - 0x4000) / 2] = value as u16,
            0x6000 => {
                self.di[0] = (old & !(bits & mask & 0x54)) & !0x2a | (value & 0x2a);
                if bits & mask & 1 != 0 {
                    self.di[0] |= 0x40;
                    self.di[7] &= !1;
                    self.disc_request = None;
                    self.disc_request_claimed = false;
                }
            }
            0x6004 => self.di[1] = ((old & !(bits & mask & 4)) & !2) | (value & 2),
            0x6014 => self.di[5] = value & 0x03ff_ffe0,
            0x6018 => self.di[6] = value & 0x03ff_ffe0,
            0x601c => {
                if old & 1 != 0 && value & 1 != 0 {
                    return Err(error(0xcc00_601c, "DVD command already active"));
                }
                self.di[7] = value & 7;
                if value & 1 != 0 {
                    self.start_di(ram);
                }
            }
            0x6024 => return Err(error(0xcc00_6024, "DI configuration is read-only")),
            0x6008..=0x6020 => self.di[(register as usize - 0x6000) / 4] = value,
            0x6434 => {
                let latches = old & !((bits & mask) & 0x9000_0000);
                self.si[13] = (latches & 0x9000_0000) | (value & 0x4fff_ffff);
                if value & 1 != 0 {
                    self.start_si();
                }
            }
            0x6438 => {
                self.si[14] &= !(bits & mask & 0x0f0f_0f0f);
                if bits & 0x8000_0000 != 0 {
                    self.poll_pad();
                }
            }
            0x6400..=0x643c => self.si[(register as usize - 0x6400) / 4] = value,
            0x6480..=0x64fc => self.si_buffer[(register as usize - 0x6480)..][..4]
                .copy_from_slice(&value.to_be_bytes()),
            0x6800..=0x6838 => {
                let offset = register as usize - 0x6800;
                let channel = offset / 20;
                let index = offset % 20 / 4;
                if index == 0 {
                    self.exi[channel].regs[0] =
                        ((old & !(bits & mask & 0x80a)) & !0x27f5) | (value & 0x27f5);
                    if channel < 2 && self.cards[channel].is_some() {
                        self.exi[channel].regs[0] |= 0x1000;
                    } else {
                        self.exi[channel].regs[0] &= !0x1000;
                    }
                    let (was, now) = (old & 0x80 != 0, value & 0x80 != 0);
                    if channel < 2 && was != now && let Some(card) = self.cards[channel].as_deref_mut() {
                        card.select(now);
                    }
                    if old & 0x380 != value & 0x380 {
                        self.exi[channel].command_bytes = 0;
                        self.exi[channel].command = 0;
                        self.exi[channel].cursor = 0;
                    }
                } else {
                    self.exi[channel].regs[index] = value;
                    if index == 3 && value & 1 != 0 {
                        self.start_exi(channel, ram)?;
                    }
                }
            }
            0x6c00 => {
                self.ai[0] = (old & !(bits & mask & 8) & !0x57) | (value & 0x57);
                if (old ^ value) & 3 != 0 {
                    self.ai_phase = 0;
                }
                if bits & mask & 32 != 0 {
                    self.ai[2] = 0;
                    self.ai_phase = 0;
                }
            }
            0x6c04 => self.ai[1] = value & 0xffff,
            0x6c08 => {
                self.ai[2] = value;
                self.ai_phase = 0;
            }
            0x6c0c => self.ai[3] = value,
            _ => {
                return Err(error(
                    0xcc00_0000 | register,
                    "unimplemented MMIO register write",
                ));
            }
        }
        Ok(())
    }

    fn start_exi(&mut self, channel: usize, ram: &mut [u8]) -> Result<(), MemoryError> {
        let control = self.exi[channel].regs[3];
        let mode = (control >> 2) & 3;
        if mode == 3 {
            return Err(error(
                0xcc00_680c + channel as u32 * 20,
                "invalid EXI transfer mode",
            ));
        }
        if control & 2 != 0 && self.selected_card(channel).is_some() {
            let start = self.exi[channel].regs[1] as usize & 0x01ff_ffe0;
            let size = self.exi[channel].regs[2] as usize & 0x01ff_ffe0;
            let Some(target) = ram.get_mut(start..start + size) else {
                return Err(error(0xcc00_6804 + channel as u32 * 20, "EXI DMA range outside RAM"));
            };
            if let Some(card) = self.cards[channel].as_deref_mut() {
                card.dma(target, mode == 1);
            }
        } else if control & 2 != 0 {
            let start = self.exi[channel].regs[1] as usize;
            let size = self.exi[channel].regs[2] as usize;
            let end = start
                .checked_add(size)
                .filter(|&end| end <= ram.len())
                .ok_or_else(|| {
                    error(
                        0xcc00_6804 + channel as u32 * 20,
                        "EXI DMA range outside RAM",
                    )
                })?;
            for byte in &mut ram[start..end] {
                let input = if mode == 0 { 0xff } else { *byte };
                let output = self.exi_byte(channel, input)?;
                if mode != 1 {
                    *byte = output;
                }
            }
        } else {
            let length = ((control >> 4) & 3) as usize + 1;
            let mut bytes = self.exi[channel].regs[4].to_be_bytes();
            for byte in &mut bytes[..length] {
                let input = if mode == 0 { 0xff } else { *byte };
                let output = self.exi_byte(channel, input)?;
                if mode != 1 {
                    *byte = output;
                }
            }
            self.exi[channel].regs[4] = u32::from_be_bytes(bytes);
        }
        self.exi[channel].regs[3] &= !1;
        self.exi[channel].regs[0] |= 8;
        Ok(())
    }

    fn exi_byte(&mut self, channel: usize, input: u8) -> Result<u8, MemoryError> {
        if let Some(card) = self.selected_card(channel) {
            return Ok(card.transfer(input));
        }
        // Only channel 0 CS1 has the motherboard IPL/RTC/SRAM. Empty card
        // slots and expansion sockets return an undriven bus, with EXT=0.
        if channel != 0 || (self.exi[channel].regs[0] >> 7) & 7 != 2 {
            return Ok(0xff);
        }
        let exi = &mut self.exi[channel];
        if exi.command_bytes < 4 {
            exi.command = (exi.command << 8) | input as u32;
            exi.command_bytes += 1;
            return Ok(0xff);
        }
        let address = (exi.command >> 6) & 0x01ff_ffff;
        let write = exi.command & (1 << 31) != 0;
        let cursor = exi.cursor;
        let output = if address < 0x20_0000 {
            if write {
                return Err(error(0xcc00_6810, "write to read-only IPL ROM"));
            }
            if self.ipl.is_empty() {
                return Err(error(
                    0xcc00_6810,
                    "IPL ROM read requested but no firmware has been supplied",
                ));
            }
            self.ipl[(address.wrapping_add(cursor) & 0x1f_ffff) as usize]
        } else if (0x80_0000..0x80_0044).contains(&address) {
            let index = ((address - 0x80_0000 + cursor) % 0x44) as usize;
            if index < 4 && !write {
                ((self.cycles / CPU_HZ) as u32).to_be_bytes()[index]
            } else {
                if write {
                    self.sram[index] = input;
                }
                self.sram[index]
            }
        } else if address == 0x80_0400 {
            if write {
                self.uart_output.push(input);
            }
            0 // Already transmitted to host output; hardware FIFO is empty.
        } else {
            return Err(error(
                0xcc00_6810,
                format!("unimplemented IPL device address {address:#x}"),
            ));
        };
        self.exi[channel].cursor = cursor.wrapping_add(1);
        Ok(output)
    }
}
