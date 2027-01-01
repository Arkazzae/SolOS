//! The MCPX-specific peripherals of the APU's DSP56300s, at the top of their
//! X space: the frame interrupt flags, the halt request that ends a frame,
//! and the DMA controller that moves data between DSP memory and system RAM
//! (scratch memory and the output FIFOs). Behaviour as xemu documents it
//! (hw/xbox/mcpx/apu/dsp: dsp.c, dsp_dma.c, gp_ep.c); this is an original
//! implementation.
//!
//! - X:$FFFFCA: no document names it. The EP microcode writes 0 to it right
//!   after asking for the halt that ends a frame (`P:$2F3`, in the routine
//!   that also clears every interrupt flag and resets the DMA pointers); xemu
//!   ignores the write. The write of 0 is taken and recorded, any other value
//!   and any read stops the run.
//! - X:$FFFFC4: writing bit 0 asks the APU to halt the DSP: its frame is done.
//! - X:$FFFFC5: the interrupt flags (bit 0 abort frame, bit 1 start frame)
//!   with bit 7 showing the DMA controller reached the end of its list;
//!   writing ones clears them.
//! - X:$FFFFD4..D7: the DMA controller's next block, start block, control
//!   and configuration. A START action runs the node list from the next
//!   block [`DMA_START_INSTRUCTIONS`] instructions after the one that wrote
//!   it, to the end of the list; the controller then stops (STOPPED,
//!   end-of-list flag). Until then RUNNING shows: the microcode's START
//!   routine polls it with BRCLR #4 right after writing START.
//! - X:$FFFFB0..B3: a block no hardware document describes. The GP's
//!   microcode (Ninja Gaiden Black's DirectSound) writes `$FFFFFF` to B2,
//!   then 1 to B0 and 1 to B1, and from then on reads B3 at the start and end
//!   of a frame, subtracts one reading from the other and compares the
//!   difference with `$19E10`, which reads as a counter used to time a frame.
//!   xemu returns 0 from B3 and ignores the writes; so does this model, but
//!   only for the values the microcode writes: B0..B2 take exactly those and
//!   stop the run on any other value, and reading B0..B2 stops it too. B3
//!   stays 0, so a frame always measures as taking no time and the budget
//!   check never fires. This is the microcode's use plus xemu's behaviour,
//!   not a measurement of the chip.
//!
//! A DMA node is seven words in DSP memory (X at 0x0000, Y at 0x1800, P at
//! 0x2800 in the controller's address map): next node (bit 14 ends the
//! list), control, count, DSP address, buffer offset, buffer base, buffer
//! size − 1. Control: bit 0 interleave, bit 1 direction (set: DSP memory to
//! the buffer), bit 4 write the final offset back to the node, bits 5..8 the
//! buffer (0..3 the output FIFOs, 0xE circular scratch, 0xF linear scratch),
//! bits 10..12 the word format (0 bytes, 1 16-bit samples in the DSP word's
//! top bits, 2 and 6 24-bit words in the upper/lower bits of 32 bits).
//! Non-interleaved counts are full word counts; only interleaved counts
//! split into channels and blocks. Anything else stops the run.

use crate::apu::{Error, Ram};

pub const HALT: u32 = 0xff_ffc4;
pub const INTERRUPTS: u32 = 0xff_ffc5;
pub const DMA_NEXT_BLOCK: u32 = 0xff_ffd4;
pub const DMA_START_BLOCK: u32 = 0xff_ffd5;
pub const DMA_CONTROL: u32 = 0xff_ffd6;
pub const DMA_CONFIGURATION: u32 = 0xff_ffd7;

pub const B0: u32 = 0xff_ffb0;
pub const B1: u32 = 0xff_ffb1;
pub const B2: u32 = 0xff_ffb2;
pub const B3: u32 = 0xff_ffb3;
pub const CA: u32 = 0xff_ffca;

/// The values the GP microcode writes to B0, B1 and B2.
const B0_VALUE: u32 = 1;
const B1_VALUE: u32 = 1;
const B2_VALUE: u32 = 0xff_ffff;

pub const INTERRUPT_ABORT_FRAME: u32 = 1 << 0;
pub const INTERRUPT_START_FRAME: u32 = 1 << 1;
pub const INTERRUPT_DMA_EOL: u32 = 1 << 7;

/// DSP instructions between a START and the controller's first transfer. The
/// GP microcode writes START and then waits for RUNNING (BRCLR #4,X:$FFFFD6),
/// so the controller cannot finish inside the instruction that starts it.
/// xemu lets the controller work every ten cycles; this core counts
/// instructions, each at least a cycle, so ten of them is no sooner.
pub const DMA_START_INSTRUCTIONS: u32 = 10;

const CONTROL_ACTION: u32 = 7;
const CONTROL_FROZEN: u32 = 1 << 3;
const CONTROL_RUNNING: u32 = 1 << 4;
const CONTROL_STOPPED: u32 = 1 << 5;
const NODE_EOL: u32 = 1 << 14;
const NODE_ADDRESS: u32 = 0x3fff;

/// A peripheral access the DSP made that these registers do not answer.
pub fn unknown(address: u32, write: bool) -> Error {
    Error::Register {
        address: address | 0xff00_0000,
        write,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DspIo {
    pub interrupts: u32,
    pub halt_requested: bool,
    pub configuration: u32,
    pub control: u32,
    pub start_block: u32,
    pub next_block: u32,
    pub eol: bool,
    /// What the microcode wrote to B0, B1 and B2 (see the module comment).
    pub b: [u32; 3],
    /// Writes of 0 to CA (see the module comment).
    pub ca_writes: u64,
    /// A START action waits to run after the current instruction.
    pub dma_pending: bool,
    /// Instructions still to pass before a started controller transfers.
    pub dma_wait: u32,
    /// Nodes the controller has processed.
    pub nodes: u64,
    /// Host monitor of EP output FIFO 0. Signed stereo, 48 kHz, interleaved.
    /// Drain this once per video frame. Headless runs retain at most a second.
    pub pcm: Vec<i16>,
    pub pcm_samples: u64,
    pub pcm_nonzero_samples: u64,
}

impl DspIo {
    pub fn new() -> Self {
        Self {
            control: CONTROL_STOPPED,
            ..Self::default()
        }
    }

    /// A read of the DSP's X space at or above $FFFF80.
    pub fn read(&mut self, address: u32) -> Result<u32, Error> {
        Ok(match address {
            B3 => 0,
            INTERRUPTS => self.interrupts | if self.eol { INTERRUPT_DMA_EOL } else { 0 },
            DMA_NEXT_BLOCK => self.next_block,
            DMA_START_BLOCK => self.start_block,
            DMA_CONTROL => self.control,
            DMA_CONFIGURATION => self.configuration,
            _ => return Err(unknown(address, false)),
        })
    }

    pub fn write(&mut self, address: u32, value: u32) -> Result<(), Error> {
        match address {
            CA => {
                if value != 0 {
                    return Err(unknown(address, true));
                }
                self.ca_writes += 1;
            }
            B0 | B1 | B2 => {
                let (slot, expected) = match address {
                    B0 => (0, B0_VALUE),
                    B1 => (1, B1_VALUE),
                    _ => (2, B2_VALUE),
                };
                if value != expected {
                    return Err(unknown(address, true));
                }
                self.b[slot] = value;
            }
            HALT => {
                if value & 1 != 0 {
                    self.halt_requested = true;
                }
            }
            INTERRUPTS => {
                self.interrupts &= !value;
                if value & INTERRUPT_DMA_EOL != 0 {
                    self.eol = false;
                }
            }
            DMA_NEXT_BLOCK => self.next_block = value,
            DMA_START_BLOCK => self.start_block = value,
            DMA_CONFIGURATION => self.configuration = value,
            DMA_CONTROL => match value & CONTROL_ACTION {
                0 => {}
                // START, STOP, FREEZE, UNFREEZE.
                1 => {
                    self.control = (self.control | CONTROL_RUNNING) & !CONTROL_STOPPED;
                    self.dma_pending = true;
                    self.dma_wait = DMA_START_INSTRUCTIONS;
                }
                2 => self.control = (self.control | CONTROL_STOPPED) & !CONTROL_RUNNING,
                3 => self.control |= CONTROL_FROZEN,
                4 => {
                    self.control &= !CONTROL_FROZEN;
                    self.dma_pending = self.control & CONTROL_RUNNING != 0;
                }
                _ => return Err(unknown(address, true)),
            },
            _ => return Err(unknown(address, true)),
        }
        Ok(())
    }
}

/// A DSP's memories as its DMA controller addresses them.
pub struct Memories<'a> {
    pub x: &'a mut [u32],
    pub y: &'a mut [u32],
    pub p: &'a mut [u32],
    pub mapping: crate::dsp56300::Mapping,
}

impl Memories<'_> {
    fn word(&mut self, address: u32) -> Result<&mut u32, Error> {
        let address = address as usize;
        let slot = match address {
            0x0000..=0x17ff => self
                .mapping
                .index(crate::dsp56300::Space::X, address as u32)
                .and_then(|index| self.x.get_mut(index)),
            0x1800..=0x1fff => self.y.get_mut(address - 0x1800),
            0x2800..=0x37ff => self.p.get_mut(address - 0x2800),
            _ => None,
        };
        slot.ok_or(Error::Register {
            address: address as u32,
            write: false,
        })
    }
}

/// The system memory a DSP's DMA reaches: its scratch and FIFO
/// scatter-gather tables and its output FIFOs' base, end and current
/// offsets (in bytes).
pub struct Windows<'a> {
    pub scratch_table: u32,
    pub scratch_entries: u32,
    pub fifo_table: u32,
    pub fifo_entries: u32,
    pub output_fifos: &'a mut [[u32; 3]],
    /// The EP wraps a FIFO's current offset that is past its end; the GP
    /// treats it as an error.
    pub wrap_past_end: bool,
}

/// A byte offset in a scatter-gather window to its physical address.
fn physical(ram: &mut dyn Ram, table: u32, entries: u32, offset: u32) -> Result<u32, Error> {
    let entry = offset / 4096;
    if entry > entries {
        return Err(Error::Ram {
            address: table + entry * 8,
        });
    }
    Ok(ram.read32(table + entry * 8)? + offset % 4096)
}

fn window_write(
    ram: &mut dyn Ram,
    table: u32,
    entries: u32,
    offset: u32,
    bytes: &[u8],
) -> Result<(), Error> {
    if !offset.is_multiple_of(4) {
        return Err(Error::Unaligned { address: offset });
    }
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let address = physical(ram, table, entries, offset + index as u32 * 4)?;
        let mut word = ram.read32(address)?.to_le_bytes();
        word[..chunk.len()].copy_from_slice(chunk);
        ram.write32(address, u32::from_le_bytes(word))?;
    }
    Ok(())
}

fn window_read(
    ram: &mut dyn Ram,
    table: u32,
    entries: u32,
    offset: u32,
    length: usize,
) -> Result<Vec<u8>, Error> {
    if !offset.is_multiple_of(4) {
        return Err(Error::Unaligned { address: offset });
    }
    let mut bytes = Vec::with_capacity(length);
    while bytes.len() < length {
        let address = physical(ram, table, entries, offset + bytes.len() as u32)?;
        let word = ram.read32(address)?.to_le_bytes();
        let take = (length - bytes.len()).min(4);
        bytes.extend_from_slice(&word[..take]);
    }
    Ok(bytes)
}

/// Called after each DSP instruction: once a START has waited its
/// [`DMA_START_INSTRUCTIONS`], runs the node list to its end.
pub fn run(
    io: &mut DspIo,
    memories: &mut Memories,
    windows: &mut Windows,
    ram: &mut dyn Ram,
) -> Result<(), Error> {
    io.dma_pending = false;
    if io.control & CONTROL_RUNNING == 0 || io.control & CONTROL_FROZEN != 0 {
        return Ok(());
    }
    if io.dma_wait > 0 {
        io.dma_wait -= 1;
        return Ok(());
    }
    let mut guard = 0u32;
    while io.next_block & NODE_EOL == 0 {
        guard += 1;
        if guard > 0x4000 {
            return Err(Error::Register {
                address: io.next_block,
                write: false,
            });
        }
        let node = io.next_block & NODE_ADDRESS;
        let mut words = [0u32; 7];
        for (index, word) in words.iter_mut().enumerate() {
            *word = *memories.word(node + index as u32)?;
        }
        io.next_block = words[0];
        let offset = transfer(&words, memories, windows, ram, io)?;
        if words[1] & 0x10 != 0 {
            *memories.word(node + 4)? = offset & 0x00ff_ffff;
        }
        io.nodes += 1;
    }
    io.eol = true;
    io.control = (io.control | CONTROL_STOPPED) & !CONTROL_RUNNING;
    Ok(())
}

/// One node's transfer; returns the buffer offset after it.
fn transfer(
    words: &[u32; 7],
    memories: &mut Memories,
    windows: &mut Windows,
    ram: &mut dyn Ram,
    io: &mut DspIo,
) -> Result<u32, Error> {
    let [_, control, count, dsp, offset, base, size] = *words;
    let bad = Error::Register {
        address: control,
        write: true,
    };
    if control & 0x200c != 0 {
        return Err(bad);
    }
    let interleave = control & 1 != 0;
    let to_buffer = control & 2 != 0;
    let buffer = control >> 5 & 0xf;
    let format = control >> 10 & 7;
    let item = match format {
        0 => 1,
        1 => 2,
        2 | 6 => 4,
        _ => return Err(bad),
    };
    let channels = (count & 0xf) + 1;
    let blocks = count >> 4;
    let samples = if interleave { blocks * channels } else { count };
    if interleave && (!to_buffer || item == 1) {
        return Err(bad);
    }
    let length = samples as usize * item;
    if to_buffer {
        let mut bytes = Vec::with_capacity(length);
        for index in 0..samples {
            let at = if interleave {
                // Sample-major, channel-minor from per-channel blocks.
                dsp + (index % channels) * blocks + index / channels
            } else {
                dsp + index
            };
            let value = *memories.word(at)?;
            match item {
                1 => bytes.push(value as u8),
                2 => bytes.extend_from_slice(&((value >> 8) as u16).to_le_bytes()),
                _ => {
                    let value = value & 0x00ff_ffff;
                    let value = if format == 2 { value << 8 } else { value };
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
        match buffer {
            0..=3 => {
                fifo_write(windows, buffer as usize, &bytes, ram)?;
                // Monitor the EP's 256-frame stereo packet, as in xemu's
                // gp_ep.c. Leave DMA and the AC'97 descriptor engine intact.
                if buffer == 0
                    && bytes.len() == 256 * 4
                    && memories.mapping == crate::dsp56300::Mapping::Linear
                {
                    for pair in bytes.chunks_exact(2) {
                        let sample = i16::from_le_bytes([pair[0], pair[1]]);
                        io.pcm_samples += 1;
                        io.pcm_nonzero_samples += u64::from(sample != 0);
                        if io.pcm.len() < 48_000 * 2 {
                            io.pcm.push(sample);
                        }
                    }
                }
                Ok(offset)
            }
            0xe => circular(windows, base, offset, size, Ok(&bytes), ram).map(|(next, _)| next),
            0xf => {
                window_write(
                    ram,
                    windows.scratch_table,
                    windows.scratch_entries,
                    base + offset,
                    &bytes,
                )?;
                Ok(offset + length as u32)
            }
            _ => Err(bad),
        }
    } else {
        let (next, bytes) = match buffer {
            0xe => circular(windows, base, offset, size, Err(length), ram)?,
            0xf => (
                offset + length as u32,
                window_read(
                    ram,
                    windows.scratch_table,
                    windows.scratch_entries,
                    base + offset,
                    length,
                )?,
            ),
            _ => return Err(bad),
        };
        for (index, chunk) in bytes.chunks(item).enumerate() {
            let value = match item {
                1 => u32::from(chunk[0]),
                2 => u32::from(u16::from_le_bytes([chunk[0], chunk[1]])) << 8,
                _ => {
                    let value = u32::from_le_bytes(chunk.try_into().unwrap());
                    if format == 2 {
                        value >> 8
                    } else {
                        value & 0x00ff_ffff
                    }
                }
            };
            *memories.word(dsp + index as u32)? = value;
        }
        Ok(next)
    }
}

/// A circular scratch buffer of `size + 1` bytes at `base`: the transfer
/// starts at `offset` (0 when past the end) and wraps. Writes `data`, or
/// reads `length` bytes; returns the offset after it and what was read.
fn circular(
    windows: &Windows,
    base: u32,
    offset: u32,
    size: u32,
    data: Result<&[u8], usize>,
    ram: &mut dyn Ram,
) -> Result<(u32, Vec<u8>), Error> {
    let size = size + 1;
    let mut offset = if offset >= size { 0 } else { offset };
    let total = match data {
        Ok(bytes) => bytes.len(),
        Err(length) => length,
    };
    let mut read = Vec::new();
    let mut done = 0usize;
    while done < total {
        let chunk = ((size - offset) as usize).min(total - done);
        let at = base + offset;
        match data {
            Ok(bytes) => window_write(
                ram,
                windows.scratch_table,
                windows.scratch_entries,
                at,
                &bytes[done..done + chunk],
            )?,
            Err(_) => read.extend(window_read(
                ram,
                windows.scratch_table,
                windows.scratch_entries,
                at,
                chunk,
            )?),
        }
        done += chunk;
        offset = (offset + chunk as u32) % size;
    }
    Ok((offset, read))
}

/// Appends to output FIFO `index`: a ring of bytes between its base and end
/// offsets in the FIFO window, from its current offset.
fn fifo_write(
    windows: &mut Windows,
    index: usize,
    bytes: &[u8],
    ram: &mut dyn Ram,
) -> Result<(), Error> {
    let [base, end, cur] = *windows.output_fifos.get(index).ok_or(Error::Register {
        address: index as u32,
        write: true,
    })?;
    let (base, end) = (base & 0x00ff_ffff, end & 0x00ff_ffff);
    let mut cur = cur & 0x00ff_ffff;
    if end <= base {
        return Err(Error::Register {
            address: end,
            write: true,
        });
    }
    if cur >= end {
        if !windows.wrap_past_end {
            return Err(Error::Register {
                address: cur,
                write: true,
            });
        }
        cur %= end - base;
    }
    if cur < base {
        cur = base;
    }
    let mut done = 0usize;
    while done < bytes.len() {
        let chunk = ((end - cur) as usize).min(bytes.len() - done);
        window_write(
            ram,
            windows.fifo_table,
            windows.fifo_entries,
            cur,
            &bytes[done..done + chunk],
        )?;
        done += chunk;
        cur += chunk as u32;
        if cur >= end {
            cur = base;
        }
    }
    windows.output_fifos[index][2] = cur;
    Ok(())
}
