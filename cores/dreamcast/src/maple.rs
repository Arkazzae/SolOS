//! The Maple bus: the DMA that runs a list of commands to the four controller ports and writes their replies.
//! One standard controller on a port is modelled; a port with nothing answers 0xFFFFFFFF.
//!
//! The list is in RAM: for each command a descriptor word (bit 31 last, bits 17:16 the port, bits 10:8 the
//! pattern, bits 7:0 the frame's length in words after its header), the address the reply goes to, and the
//! frame itself: a header word (command, recipient, sender, length) and its parameters.

use crate::machine::Machine;

pub const SB_MDSTAR: u32 = 0x005F_6C04;
pub const SB_MDTSEL: u32 = 0x005F_6C10;
pub const SB_MDEN: u32 = 0x005F_6C14;
pub const SB_MDST: u32 = 0x005F_6C18;
/// ISTNRM bit: the Maple DMA is over.
pub const NRM_MAPLE_DMA: u32 = 1 << 12;

/// Buttons of the standard controller, in the order the console reports them (a set bit is a pressed button).
pub const C: u16 = 1 << 0;
pub const B: u16 = 1 << 1;
pub const A: u16 = 1 << 2;
pub const START: u16 = 1 << 3;
pub const UP: u16 = 1 << 4;
pub const DOWN: u16 = 1 << 5;
pub const LEFT: u16 = 1 << 6;
pub const RIGHT: u16 = 1 << 7;
pub const Z: u16 = 1 << 8;
pub const Y: u16 = 1 << 9;
pub const X: u16 = 1 << 10;
pub const D: u16 = 1 << 11;

/// What the host says one controller is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pad {
    pub connected: bool,
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    /// The sticks, 0-255 with 128 in the middle.
    pub stick: [u8; 2],
    pub stick2: [u8; 2],
}

impl Default for Pad {
    fn default() -> Pad {
        Pad { connected: false, buttons: 0, left_trigger: 0, right_trigger: 0, stick: [128; 2], stick2: [128; 2] }
    }
}

const FN_CONTROLLER: u32 = 1 << 24;
const FN_STORAGE: u32 = 2 << 24;
const FN_LCD: u32 = 4 << 24;
const FN_CLOCK: u32 = 8 << 24;

/// A Visual Memory Unit: 256 blocks of 512 bytes (200 for saves) and a 48x32 one-bit screen.
#[derive(Clone, Debug)]
pub struct Vmu {
    pub data: Vec<u8>,
    pub lcd: [u8; 192],
    /// The card was written to since the host last looked.
    pub dirty: bool,
}

const BLOCK: usize = 512;

impl Vmu {
    /// A card as the BIOS formats it: the marker, the root block, a FAT with every save block free and the
    /// directory blocks chained, an empty directory.
    pub fn formatted() -> Vmu {
        let mut data = vec![0u8; 256 * BLOCK];
        let root = &mut data[255 * BLOCK..];
        root[..16].fill(0x55);
        // The standard colour, a timestamp of 2000-01-01 in BCD, and where the structures are.
        root[0x30..0x38].copy_from_slice(&[0x20, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x06]);
        // The sizes and places of the file system as GET_MEDIA_INFO reports them: the card's last block, its
        // partition, the root, the FAT and its size, the directory and its size, the icon, the save area.
        for (at, v) in [(0x40, 255u16), (0x42, 0), (0x44, 255), (0x46, 254), (0x48, 1), (0x4A, 253), (0x4C, 13), (0x4E, 0), (0x50, 200), (0x52, 31)] {
            root[at..at + 2].copy_from_slice(&v.to_le_bytes());
        }
        let fat = &mut data[254 * BLOCK..255 * BLOCK];
        for i in 0..256usize {
            // Save blocks and the hidden ones are free; the directory runs 253, 252 ... 241; the FAT and the
            // root end their own chains.
            let v: u16 = match i {
                241 => 0xFFFA,
                242..=253 => (i - 1) as u16,
                254 | 255 => 0xFFFA,
                _ => 0xFFFC,
            };
            fat[2 * i..2 * i + 2].copy_from_slice(&v.to_le_bytes());
        }
        Vmu { data, lcd: [0; 192], dirty: false }
    }

    /// Free save blocks according to the FAT.
    pub fn free_blocks(&self) -> usize {
        let fat = &self.data[254 * BLOCK..255 * BLOCK];
        (0..200).filter(|&i| u16::from_le_bytes([fat[2 * i], fat[2 * i + 1]]) == 0xFFFC).count()
    }
}
const NAME: &[u8; 30] = b"Dreamcast Controller          ";
const LICENSE: &[u8; 60] = b"Produced By or Under License From SEGA ENTERPRISES,LTD.     ";

/// The device-information frame of a controller (28 words).
fn device_info() -> Vec<u32> {
    let mut words = vec![FN_CONTROLLER, 0xFE06_0F00, 0, 0];
    // Area code (all), connector direction, then the name and licence text.
    let mut tail = vec![0xFFu8, 0];
    tail.extend_from_slice(NAME);
    tail.extend_from_slice(LICENSE);
    tail.extend_from_slice(&0x01AEu16.to_le_bytes()); // standby power
    tail.extend_from_slice(&0x01F4u16.to_le_bytes()); // maximum power
    words.extend(tail.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
    words
}

/// The device-information frame of a VMU (28 words): storage, screen and clock.
fn vmu_info() -> Vec<u32> {
    let mut words = vec![FN_STORAGE | FN_LCD | FN_CLOCK, 0x403F_7E7E, 0x0010_0500, 0x0041_0F00];
    let mut tail = vec![0xFFu8, 0];
    tail.extend_from_slice(b"Visual Memory                 ");
    tail.extend_from_slice(LICENSE);
    tail.extend_from_slice(&0x007Cu16.to_le_bytes());
    tail.extend_from_slice(&0x0082u16.to_le_bytes());
    words.extend(tail.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
    words
}

fn frame(command: u8, to: u8, from: u8, payload: &[u32]) -> Vec<u32> {
    let mut words = vec![command as u32 | (to as u32) << 8 | (from as u32) << 16 | (payload.len() as u32) << 24];
    words.extend_from_slice(payload);
    words
}

impl Pad {
    /// The controller's reply to a GET_CONDITION: its function code and its state; a pressed button is a clear bit.
    fn condition(&self) -> [u32; 3] {
        let buttons = !self.buttons as u32 & 0xFFFF;
        [
            FN_CONTROLLER,
            buttons | (self.right_trigger as u32) << 16 | (self.left_trigger as u32) << 24,
            self.stick[0] as u32 | (self.stick[1] as u32) << 8 | (self.stick2[0] as u32) << 16 | (self.stick2[1] as u32) << 24,
        ]
    }
}

impl Machine {
    /// Runs the command list at SB_MDSTAR and leaves the replies where the list says.
    pub fn maple_dma(&mut self) {
        let mut addr = self.holly.reg(SB_MDSTAR) & 0x1FFF_FFFF | 0x8000_0000;
        if self.maple_lists.len() < 6 {
            let words = (0..40).map(|i| self.peek32(addr + 4 * i)).collect();
            self.maple_lists.push(words);
        }
        for _ in 0..256 {
            let descriptor = self.peek32(addr);
            let last = descriptor >> 31 != 0;
            let (port, pattern, length) = ((descriptor >> 16) as usize & 3, (descriptor >> 8) & 7, descriptor as usize & 0xFF);
            // A no-op descriptor stands alone: no reply address, no frame.
            if pattern == 7 {
                addr += 4;
                if last {
                    break;
                }
                continue;
            }
            let reply_to = self.peek32(addr + 4) & 0x1FFF_FFFF | 0x8000_0000;
            if pattern == 0 {
                let header = self.peek32(addr + 8);
                let (command, recipient) = (header as u8, (header >> 8) as u8);
                *self.maple_commands.entry((port, command, recipient)).or_default() += 1;
                let payload: Vec<u32> = (0..length as u32).map(|i| self.peek32(addr + 12 + 4 * i)).collect();
                let reply = self.maple_reply(port, command, recipient, &payload);
                if recipient & 0x3F == 1 {
                    if self.maple_card_log.len() >= 36 {
                        self.maple_card_log.remove(24);
                    }
                    self.maple_card_log.push((command, payload.clone(), reply.iter().take(4).copied().collect(), addr + 12));
                }
                if command == 9 && port == 0 {
                    self.maple_last = reply.clone();
                }
                for (i, word) in reply.iter().enumerate() {
                    self.poke32(reply_to + 4 * i as u32, *word);
                }
            }
            addr += 8 + 4 * (length as u32 + 1);
            if last {
                break;
            }
        }
        self.holly.set_reg(SB_MDST, 0);
        self.holly.istnrm |= NRM_MAPLE_DMA;
    }

    fn maple_reply(&mut self, port: usize, command: u8, recipient: u8, payload: &[u32]) -> Vec<u32> {
        let sub = recipient & 0x3F;
        let has_vmu = self.vmus[port].is_some();
        // Only a connected controller, as the main device of its port, answers; so does a card in its slot 1.
        if !self.pads[port].connected {
            return vec![0xFFFF_FFFF];
        }
        let host = 0;
        match sub {
            0x20 => {
                let me = (port as u8) << 6 | 0x20 | has_vmu as u8;
                let pad = self.pads[port];
                match command {
                    1 => frame(5, host, me, &device_info()),
                    2 => {
                        let mut info = device_info();
                        info.resize(48, 0);
                        frame(6, host, me, &info)
                    }
                    9 => frame(8, host, me, &pad.condition()),
                    3 | 4 => frame(7, host, me, &[]),
                    _ => frame(0xFC, host, me, &[]),
                }
            }
            0x01 if has_vmu => {
                let me = (port as u8) << 6 | 0x01;
                self.vmu_reply(port, command, me, payload)
            }
            _ => vec![0xFFFF_FFFF],
        }
    }

    fn vmu_reply(&mut self, port: usize, command: u8, me: u8, payload: &[u32]) -> Vec<u32> {
        let host = 0;
        let function = payload.first().copied().unwrap_or(0);
        let vmu = self.vmus[port].as_mut().expect("checked by the caller");
        // The location word: partition, phase (which 128 bytes of the block), and the block number big-endian.
        let location = payload.get(1).copied().unwrap_or(0);
        let (phase, block) = (((location >> 8) & 0xFF) as usize, ((location >> 16 & 0xFF) << 8 | location >> 24) as usize);
        match command {
            1 => frame(5, host, me, &vmu_info()),
            2 => {
                let mut info = vmu_info();
                info.resize(48, 0);
                frame(6, host, me, &info)
            }
            3 | 4 => frame(7, host, me, &[]),
            // GET_MEDIA_INFO: where the file system's structures are, as the root block says.
            10 => {
                let root = &vmu.data[255 * BLOCK + 0x40..255 * BLOCK + 0x58];
                let mut words = vec![FN_STORAGE];
                words.extend(root.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
                frame(8, host, me, &words)
            }
            // BLOCK_READ: the whole block of 512 bytes in one reply (the phase belongs to writes).
            11 if function == FN_STORAGE && block < 256 => {
                let at = block * BLOCK;
                let mut words = vec![FN_STORAGE, location];
                words.extend(vmu.data[at..at + BLOCK].chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
                frame(8, host, me, &words)
            }
            // BLOCK_WRITE: to the card, or to the screen.
            12 if function == FN_STORAGE && block < 256 && phase < 4 => {
                let at = block * BLOCK + phase * 128;
                for (i, w) in payload.iter().skip(2).take(32).enumerate() {
                    vmu.data[at + 4 * i..at + 4 * i + 4].copy_from_slice(&w.to_le_bytes());
                }
                vmu.dirty = true;
                frame(7, host, me, &[])
            }
            12 if function == FN_LCD => {
                for (i, w) in payload.iter().skip(2).take(48).enumerate() {
                    if 4 * i + 4 <= 192 {
                        vmu.lcd[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
                    }
                }
                frame(7, host, me, &[])
            }
            // The write is complete.
            13 => frame(7, host, me, &[]),
            _ => frame(0xFC, host, me, &[]),
        }
    }
}

savestate::state!(Pad { connected, buttons, left_trigger, right_trigger, stick, stick2 });

savestate::state!(Vmu { data, lcd, dirty });

impl Default for Vmu {
    fn default() -> Self {
        Self::formatted()
    }
}
