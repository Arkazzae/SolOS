//! SPU2: two 24-voice cores, shared 2 MiB sound RAM, PIO and clocked DMA.
//!
//! Register/ABI facts: PS2SDK libsd `spu2regs.h`, `freesd.c`, `voice.c`,
//! and PCSX2 SPU2 `regs.h`, `Dma.cpp`, `spu2sys.cpp`, `Mixer.cpp`.
//! <https://github.com/ps2dev/ps2sdk/tree/master/iop/sound/libsd>
//! <https://github.com/PCSX2/pcsx2/tree/master/pcsx2/SPU2>
//! Independent device implementation; DSP is adapted from our own PSX core.
//!
//! Explicit functional profile, not a capture-exact timing claim: a transfer
//! halfword costs 24 IOP clocks (192 EE clocks), PIO has a bounded 32-halfword
//! ingress FIFO, and IRQ addresses match the words actually touched by RAM
//! reads/writes, including wrapped accesses and synthesis capture buffers.
//! IRQINFO latches mask4/mask8 until the respective ATTR IRQ enable is cleared.
//! KON/KOFF take effect at the next 48 kHz sample boundary. ATTR bit15 enables
//! synthesis and bit14 unmutes its output. The dry mixer, SPU-ADPCM, Gaussian
//! interpolation, ADSR, volume sweeps, pitch modulation and the shared PSX
//! noise profile are functional; no silicon timing claim is made for these
//! latter reset/noise details.
//!
//! Reverb (ATTR bit 7) is psx-spx's PS1 formula on the SPU2's registers:
//! libsd's SetEffectData writes the PS1 register image (1F801DC0h on) in the
//! same order, the twenty addresses as halfword pairs from 0x2E0 (the PS1
//! value times four halfwords) and the volumes from the core's 0x760 block
//! (+0x14 on), with IN_COEF_L/R last. The work area runs from ESA to EEA's
//! (EEA_HI << 16 | 0xFFFF) and its position moves one halfword a step. A step
//! is 24 kHz: the wet input (MMIX's wet gates, each one bit right of its dry
//! gate) of two samples averaged, the output held for both, as our PSX core
//! does; the console's 39-tap resampling filter is not modelled. The output
//! joins the core's sum through EVOL, before the main volume. With bit 7
//! clear the reverb neither reads nor writes and gives nothing.
//!
//! AutoDMA writes (ADMAS bit `1 << core`, set by libsd's sceSdBlockTrans):
//! the core's DMA fills its input ring (0x2000, core 1 at 0x2400, 512
//! samples a side) block by block. A block is 0x200 halfwords, the first 0x100
//! for the left half-ring, the next for the right, and goes to the half that
//! is not playing: the first one at once, each next one when playback enters
//! the half just filled. Within a block words take the normal DMA rate; while
//! a block waits for its half, no credit accrues. The DMA ends, and raises its
//! interrupt, when its last word is in the ring. The mixer reads the ring
//! through BVOL and MMIX's input gates as before.
//!
//! AutoDMA reads, PIO reads and SPDIF bypass/high-resolution streaming are
//! explicit Unsupported errors when activated. SPDIF setup register writes
//! are preserved before execution errors.
//!
//! Software IOP reboot preserves this physical device. The owner must cancel
//! both DMA jobs when resetting DMAC; cancellation does not complete a job or
//! revert accepted RAM writes. Full console reset constructs a fresh Spu2.

#[path = "spu2/synth.rs"]
mod synth;

use std::collections::VecDeque;
use synth::{Voice, Volume, clamp16};

pub const RAM_BYTES: usize = 2 * 1024 * 1024;
pub const EE_CLOCKS_PER_SAMPLE: u64 = 6144;
pub const EE_CLOCKS_PER_HALFWORD: u64 = 192;
pub const EE_CLOCKS_PER_DMA_WORD: u64 = 384;
pub const AUDIO_CAPACITY: usize = 4096;
const WORD_MASK: u32 = 0xfffff;
const PIO_CAPACITY: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Direction {
    ToSpu,
    FromSpu,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
    AutoDma,
    PioRead,
    SpdifBypass,
    TransferMode,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Register { offset: u32 },
    Core { core: usize },
    Unsupported { core: usize, feature: Unsupported },
    FifoFull { core: usize },
    Busy { core: usize },
    NoDma { core: usize },
    Direction { core: usize },
    EmptyDma { core: usize },
}
impl Error {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Register { .. } => "unknown or unaligned SPU2 register",
            Self::Core { .. } => "invalid SPU2 core",
            Self::Unsupported { feature, .. } => match feature {
                Unsupported::AutoDma => "unsupported SPU2 operation: AutoDMA",
                Unsupported::PioRead => "unsupported SPU2 operation: PIO read",
                Unsupported::SpdifBypass => "unsupported SPU2 operation: S/PDIF bypass",
                Unsupported::TransferMode => "unsupported SPU2 operation: transfer mode",
            },
            Self::FifoFull { .. } => "SPU2 PIO FIFO full",
            Self::Busy { .. } => "SPU2 transfer already active",
            Self::NoDma { .. } => "SPU2 DMA job not configured",
            Self::Direction { .. } => "SPU2 DMA direction mismatch",
            Self::EmptyDma { .. } => "zero-length SPU2 DMA",
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {self:?}", self.reason())
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub attr: u16,
    pub statx: u16,
    /// Next transfer word address, not a byte address.
    pub tsa: u32,
    pub irqa: u32,
    pub endx: u32,
    pub pio_queued: usize,
    pub transfer_phase: u64,
    pub dma_remaining: u32,
    pub dma_accepted: u32,
    pub dma_credit: u64,
    pub dma_clock_enabled: bool,
    pub dma_complete: bool,
    pub active_voices: u32,
    pub samples: u64,
    pub sample_phase: u64,
    pub audio_dropped: u64,
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Dma {
    direction: Direction,
    remaining: u32,
    accepted: u32,
    credit: u64,
    clock_enabled: bool,
    /// An AutoDMA job's place in the input ring; None for a TSA transfer.
    auto: Option<AutoBlock>,
}
/// AutoDMA: the half-ring (0 or 1) the current block goes to, how many of
/// its 0x200 halfwords are in, and whether it is full and waits for playback
/// to enter that half.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct AutoBlock {
    half: u32,
    written: u32,
    waiting: bool,
}
/// Halfwords in an AutoDMA block: 0x100 a side.
const AUTO_BLOCK: u32 = 0x200;
/// One core's reverb: the work area's position (a halfword address in
/// ESA..=EEA), the wet input of the even sample, and the output of the last
/// 24 kHz step.
#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct Reverb {
    position: u32,
    even_input: [i32; 2],
    output: [i32; 2],
}
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Core {
    voices: [Voice; 24],
    main: [Volume; 2],
    pio: VecDeque<u16>,
    pio_phase: u64,
    tsa: u32,
    endx: u32,
    kon: u32,
    koff: u32,
    dma: Option<Dma>,
    noise_timer: i32,
    noise: u16,
    reverb: Reverb,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Spu2 {
    ram: Box<[u16]>,
    #[serde(with = "serde_big_array::BigArray")]
    regs: [u16; 0x600],
    cores: [Core; 2],
    irq_info: u16,
    sample_phase: u64,
    samples: u64,
    audio: VecDeque<[i16; 2]>,
    audio_dropped: u64,
}
impl Default for Spu2 {
    fn default() -> Self {
        Self::new()
    }
}
impl Spu2 {
    pub fn new() -> Self {
        Self {
            ram: vec![0; RAM_BYTES / 2].into_boxed_slice(),
            regs: [0; 0x600],
            cores: std::array::from_fn(|_| Core::default()),
            irq_info: 0,
            sample_phase: 0,
            samples: 0,
            audio: VecDeque::new(),
            audio_dropped: 0,
        }
    }

    /// Shared sound RAM as 16-bit words; immutable views do not cause bus IRQs.
    pub fn ram(&self) -> &[u16] {
        &self.ram
    }
    pub fn drain_audio(&mut self) -> Vec<[i16; 2]> {
        self.audio.drain(..).collect()
    }
    pub fn irq_pending(&self) -> bool {
        self.irq_info & 12 != 0
    }
    pub fn non_zero_regs(&self) -> Vec<(u32, u16)> {
        self.regs
            .iter()
            .enumerate()
            .filter_map(|(i, &val)| (val != 0).then_some(((i * 2) as u32, val)))
            .collect()
    }
    fn valid_core(core: usize) -> Result<(), Error> {
        if core < 2 {
            Ok(())
        } else {
            Err(Error::Core { core })
        }
    }
    fn reg(&self, offset: u32) -> u16 {
        self.regs[offset as usize / 2]
    }
    fn pair(&self, offset: u32) -> u32 {
        u32::from(self.reg(offset)) | u32::from(self.reg(offset + 2)) << 16
    }
    fn address(&self, offset: u32) -> u32 {
        (u32::from(self.reg(offset)) << 16 | u32::from(self.reg(offset + 2))) & WORD_MASK
    }
    fn attr(&self, core: usize) -> u16 {
        self.reg(0x19a + 0x400 * core as u32)
    }
    fn mode(&self, core: usize) -> u16 {
        self.attr(core) >> 4 & 3
    }
    fn status(&self, core: usize) -> u16 {
        let c = &self.cores[core];
        let dma_busy = c.dma.is_some_and(|d| d.remaining != 0);
        let pio_busy = self.mode(core) == 1 && !c.pio.is_empty();
        let ready = self.mode(core) != 0 && !dma_busy && !pio_busy;
        (u16::from(dma_busy || pio_busy) << 10) | (u16::from(ready) << 7)
    }
    pub fn snapshot(&self, core: usize) -> Result<Snapshot, Error> {
        Self::valid_core(core)?;
        let c = &self.cores[core];
        Ok(Snapshot {
            attr: self.attr(core),
            statx: self.status(core),
            tsa: c.tsa,
            irqa: self.address(0x19c + 0x400 * core as u32),
            endx: c.endx,
            pio_queued: c.pio.len(),
            transfer_phase: c.pio_phase,
            dma_remaining: c.dma.map_or(0, |d| d.remaining),
            dma_accepted: c.dma.map_or(0, |d| d.accepted),
            dma_credit: c.dma.map_or(0, |d| d.credit),
            dma_clock_enabled: c.dma.is_some_and(|d| d.clock_enabled),
            dma_complete: self.dma_complete(core),
            active_voices: c
                .voices
                .iter()
                .enumerate()
                .fold(0, |bits, (n, v)| bits | (u32::from(v.active()) << n)),
            samples: self.samples,
            sample_phase: self.sample_phase,
            audio_dropped: self.audio_dropped,
        })
    }

    fn known(offset: u32) -> bool {
        if offset & 1 != 0 {
            return false;
        }
        // libsd zeroes these at start-up, a core's 0x28-byte block of them at 0xB60 beside the
        // volume block at 0x760. They are kept and read back as written; nothing here acts on them.
        if (0xb60..=0xbae).contains(&offset) {
            return true;
        }
        if offset >= 0x800 {
            return false;
        }
        if (0x760..=0x7ae).contains(&offset) {
            return true;
        }
        if matches!(offset, 0x7c0 | 0x7c2 | 0x7c6 | 0x7c8 | 0x7ca | 0x7cc) {
            return true;
        }
        if offset >= 0x746 {
            return false;
        }
        let local = offset & 0x3ff;
        matches!(local, 0..=0x1ac | 0x1b0 | 0x1c0..=0x33c | 0x340 | 0x342 | 0x344)
    }
    /// Nonmutating validation for a host bus implementing wider atomic accesses.
    pub fn validate_register(offset: u32) -> Result<(), Error> {
        if Self::known(offset) {
            Ok(())
        } else {
            Err(Error::Register { offset })
        }
    }
    pub fn read16(&self, offset: u32) -> Result<u16, Error> {
        Self::validate_register(offset)?;
        if offset == 0x7c2 {
            return Ok(self.irq_info);
        }
        if offset < 0x746 {
            let core = (offset / 0x400) as usize;
            let local = offset & 0x3ff;
            let c = &self.cores[core];
            return Ok(match local {
                0x1a8 => (c.tsa >> 16) as u16,
                0x1aa => c.tsa as u16,
                0x1ac => {
                    return Err(Error::Unsupported {
                        core,
                        feature: Unsupported::PioRead,
                    });
                }
                0x340 => c.endx as u16,
                0x342 => (c.endx >> 16) as u16,
                0x344 => self.status(core),
                0..=0x17e if local & 15 == 10 => {
                    c.voices[(local / 16) as usize].envelope.level as u16
                }
                0..=0x17e if local & 15 >= 12 => c.voices[(local / 16) as usize].volume
                    [((local & 15) / 2 - 6) as usize]
                    .level() as u16,
                0x1c0..=0x2de if (local - 0x1c0) % 12 >= 4 => {
                    let v = &c.voices[((local - 0x1c0) / 12) as usize];
                    let part = (local - 0x1c0) % 12;
                    let a = if part < 8 { v.repeat } else { v.address };
                    if part & 2 == 0 {
                        (a >> 16) as u16
                    } else {
                        a as u16
                    }
                }
                _ => self.reg(offset),
            });
        }
        if (0x760..=0x7ae).contains(&offset) {
            let core = ((offset - 0x760) / 0x28) as usize;
            let local = (offset - 0x760) % 0x28;
            if matches!(local, 0x10 | 0x12) {
                return Ok(self.cores[core].main[((local - 0x10) / 2) as usize].level() as u16);
            }
        }
        Ok(self.reg(offset))
    }

    /// State-aware preflight for a bus that combines two halfword writes.
    /// Does not advance time, enqueue data or mutate any register.
    pub fn validate_write16(&self, offset: u32, value: u16, mask: u16) -> Result<(), Error> {
        Self::validate_register(offset)?;
        if mask == 0 || offset >= 0x746 {
            return Ok(());
        }
        let core = (offset / 0x400) as usize;
        let local = offset & 0x3ff;
        let merged = (self.reg(offset) & !mask) | (value & mask);
        let busy = self.cores[core].dma.is_some_and(|d| d.remaining != 0);
        if busy
            && (matches!(local, 0x1a8 | 0x1aa)
                || local == 0x19a && (merged ^ self.attr(core)) & 0x30 != 0
                || local == 0x1b0 && merged != self.reg(offset))
        {
            return Err(Error::Busy { core });
        }
        if local == 0x1ac {
            if busy {
                return Err(Error::Busy { core });
            }
            if self.mode(core) > 1 {
                return Err(Error::Unsupported {
                    core,
                    feature: Unsupported::TransferMode,
                });
            }
            if self.cores[core].pio.len() == PIO_CAPACITY {
                return Err(Error::FifoFull { core });
            }
        }
        Ok(())
    }

    /// Mask is a bit mask of enabled bus lanes, not a lane-number bitset.
    /// Unsupported execution modes may be stored here; advance/begin_dma fail
    /// before performing the unsupported operation.
    pub fn write16(&mut self, offset: u32, value: u16, mask: u16) -> Result<(), Error> {
        self.validate_write16(offset, value, mask)?;
        if mask == 0 {
            return Ok(());
        }
        if offset == 0x7c2 {
            return Ok(());
        } // IRQINFO is acknowledged via ATTR.
        let previous = self.read16(offset).unwrap_or_else(|_| self.reg(offset));
        let merged = (previous & !mask) | (value & mask);
        if offset < 0x746 {
            let core = (offset / 0x400) as usize;
            let local = offset & 0x3ff;
            if local == 0x1ac {
                // Partial bus writes supply zero on disabled FIFO lanes. They
                // never merge with the preceding queued FIFO element.
                self.cores[core].pio.push_back(value & mask);
                return Ok(());
            }
            if local == 0x344 {
                return Ok(());
            } // read-only status
            self.regs[offset as usize / 2] = merged;
            match local {
                0..=0x17e => {
                    let v = &mut self.cores[core].voices[(local / 16) as usize];
                    match local & 15 {
                        0 | 2 => v.volume[((local / 2) & 1) as usize].set(merged),
                        4 => v.pitch = merged,
                        6 => v.adsr = v.adsr & 0xffff0000 | u32::from(merged),
                        8 => v.adsr = v.adsr & 0xffff | u32::from(merged) << 16,
                        10 => v.envelope.level = (merged & 0x7fff) as i16,
                        12 | 14 => {} // current volume registers read-only
                        _ => unreachable!(),
                    }
                }
                0x19a => {
                    if merged & 0x40 == 0 {
                        self.irq_info &= !(4 << core);
                    }
                    if self.mode(core) != 1 {
                        self.cores[core].pio_phase = 0;
                    }
                }
                0x1a0 | 0x1a2 => {
                    self.cores[core].kon |= u32::from(value & mask) << ((local - 0x1a0) * 8)
                }
                0x1a4 | 0x1a6 => {
                    self.cores[core].koff |= u32::from(value & mask) << ((local - 0x1a4) * 8)
                }
                0x1a8 | 0x1aa => {
                    let c = &mut self.cores[core];
                    c.tsa = Self::replace_address_half(c.tsa, merged, local == 0x1a8);
                }
                0x1c0..=0x2de => {
                    let voice = ((local - 0x1c0) / 12) as usize;
                    let part = (local - 0x1c0) % 12;
                    let v = &mut self.cores[core].voices[voice];
                    let previous = match part {
                        0 | 2 => v.start,
                        4 | 6 => v.repeat,
                        _ => v.address,
                    };
                    let address = Self::replace_address_half(previous, merged, part & 2 == 0);
                    match part {
                        0 | 2 => v.start = address & 0xffff8,
                        4 | 6 => v.set_repeat(address),
                        8 | 10 => v.set_next(address),
                        _ => unreachable!(),
                    }
                }
                0x340 | 0x342 => {
                    self.cores[core].endx &= !(u32::from(mask) << ((local - 0x340) * 8))
                }
                _ => {}
            }
        } else {
            self.regs[offset as usize / 2] = merged;
            if (0x760..=0x7ae).contains(&offset) {
                let core = ((offset - 0x760) / 0x28) as usize;
                let local = (offset - 0x760) % 0x28;
                if local < 4 {
                    self.cores[core].main[(local / 2) as usize].set(merged);
                }
            }
        }
        Ok(())
    }

    fn replace_address_half(previous: u32, value: u16, high: bool) -> u32 {
        if high {
            (previous & 0xffff | u32::from(value) << 16) & WORD_MASK
        } else {
            previous & 0xf0000 | u32::from(value)
        }
    }

    pub fn begin_dma(
        &mut self,
        core: usize,
        direction: Direction,
        words32: u32,
    ) -> Result<(), Error> {
        Self::valid_core(core)?;
        if words32 == 0 {
            return Err(Error::EmptyDma { core });
        }
        let auto = self.reg(0x1b0 + 0x400 * core as u32) & (1 << core) != 0;
        if auto && direction == Direction::FromSpu {
            return Err(Error::Unsupported {
                core,
                feature: Unsupported::AutoDma,
            });
        }
        if auto {
            if self.cores[core].dma.is_some_and(|d| d.remaining != 0)
                || !self.cores[core].pio.is_empty()
            {
                return Err(Error::Busy { core });
            }
            // The first block goes to the half that is not playing.
            let playing = (self.samples as u32 & 511) / 256;
            self.cores[core].dma = Some(Dma {
                direction,
                remaining: words32,
                accepted: 0,
                credit: 0,
                clock_enabled: true,
                auto: Some(AutoBlock {
                    half: 1 - playing,
                    written: 0,
                    waiting: false,
                }),
            });
            return Ok(());
        }
        let expected = match direction {
            Direction::ToSpu => 2,
            Direction::FromSpu => 3,
        };
        if self.mode(core) != expected {
            return Err(Error::Unsupported {
                core,
                feature: Unsupported::TransferMode,
            });
        }
        if self.cores[core].dma.is_some_and(|d| d.remaining != 0)
            || !self.cores[core].pio.is_empty()
        {
            return Err(Error::Busy { core });
        }
        self.cores[core].dma = Some(Dma {
            direction,
            remaining: words32,
            accepted: 0,
            credit: 0,
            clock_enabled: true,
            auto: None,
        });
        Ok(())
    }
    pub fn dma_complete(&self, core: usize) -> bool {
        self.cores
            .get(core)
            .and_then(|c| c.dma)
            .is_some_and(|d| d.remaining == 0)
    }
    pub fn cancel_dma(&mut self, core: usize) {
        if let Some(c) = self.cores.get_mut(core) {
            c.dma = None;
        }
    }
    /// Gate an existing job with the owner's real DMAC/DPCR enable state.
    /// Earned credit is retained through a pause; paused clocks add no credit
    /// and paused jobs cannot accept words. A newly begun job defaults enabled.
    pub fn set_dma_clock_enabled(&mut self, core: usize, enabled: bool) {
        if let Some(job) = self.cores.get_mut(core).and_then(|c| c.dma.as_mut()) {
            job.clock_enabled = enabled;
        }
    }

    /// Deadline to the next enabled job's 32-bit transfer opportunity.
    /// A ready word yields one clock so a bus can make bounded forward progress;
    /// it must pump the accepted word before crossing the next sample boundary.
    pub fn next_dma_event_ee(&self) -> Option<u64> {
        self.cores
            .iter()
            .filter_map(|c| {
                let d = c.dma?;
                let blocked = d.auto.is_some_and(|a| a.waiting);
                (d.clock_enabled && d.remaining != 0 && !blocked)
                    .then(|| EE_CLOCKS_PER_DMA_WORD.saturating_sub(d.credit).max(1))
            })
            .min()
    }

    pub(crate) fn dma_ready(&self, core: usize, direction: Direction) -> Result<bool, Error> {
        Self::valid_core(core)?;
        let d = self.cores[core].dma.ok_or(Error::NoDma { core })?;
        if d.direction != direction {
            return Err(Error::Direction { core });
        }
        let blocked = d.auto.is_some_and(|a| a.waiting);
        Ok(d.clock_enabled && d.remaining > 0 && !blocked && d.credit >= EE_CLOCKS_PER_DMA_WORD)
    }
    fn retire_dma_word(&mut self, core: usize) {
        let d = self.cores[core].dma.as_mut().unwrap();
        d.remaining -= 1;
        d.accepted += 1;
        d.credit -= EE_CLOCKS_PER_DMA_WORD;
    }
    pub fn dma_write_word(&mut self, core: usize, value: u32) -> Result<bool, Error> {
        if !self.dma_ready(core, Direction::ToSpu)? {
            return Ok(false);
        }
        if let Some(block) = self.cores[core].dma.unwrap().auto {
            // Halfwords 0..0x100 of a block are the left side's, 0x100.. the right's.
            let ring = 0x2000 + core as u32 * 0x400;
            for (i, half) in [value as u16, (value >> 16) as u16].into_iter().enumerate() {
                let n = block.written + i as u32;
                let side = n / (AUTO_BLOCK / 2);
                let at = ring + side * 0x200 + block.half * 256 + n % (AUTO_BLOCK / 2);
                self.write_ram(at, half);
            }
            let auto = self.cores[core]
                .dma
                .as_mut()
                .unwrap()
                .auto
                .as_mut()
                .unwrap();
            auto.written += 2;
            if auto.written == AUTO_BLOCK {
                auto.waiting = true;
            }
            self.retire_dma_word(core);
            return Ok(true);
        }
        let at = self.cores[core].tsa;
        self.write_ram(at, value as u16);
        self.write_ram((at + 1) & WORD_MASK, (value >> 16) as u16);
        self.cores[core].tsa = (at + 2) & WORD_MASK;
        self.retire_dma_word(core);
        Ok(true)
    }
    pub fn dma_read_word(&mut self, core: usize) -> Result<Option<u32>, Error> {
        if !self.dma_ready(core, Direction::FromSpu)? {
            return Ok(None);
        }
        let at = self.cores[core].tsa;
        let value =
            u32::from(self.read_ram(at)) | u32::from(self.read_ram((at + 1) & WORD_MASK)) << 16;
        self.cores[core].tsa = (at + 2) & WORD_MASK;
        self.retire_dma_word(core);
        Ok(Some(value))
    }
    fn touch(&mut self, word: u32) {
        for core in 0..2 {
            if self.attr(core) & 0x40 != 0 && self.address(0x19c + core as u32 * 0x400) == word {
                self.irq_info |= 4 << core;
            }
        }
    }
    fn read_ram(&mut self, word: u32) -> u16 {
        self.touch(word);
        self.ram[word as usize]
    }
    fn write_ram(&mut self, word: u32, value: u16) {
        self.touch(word);
        self.ram[word as usize] = value;
    }

    fn execution_supported(&self) -> Result<(), Error> {
        if self.reg(0x7c0) & 0x104 != 0 {
            return Err(Error::Unsupported {
                core: 0,
                feature: Unsupported::SpdifBypass,
            });
        }
        Ok(())
    }

    /// The reverb's output for this sample, from this sample's wet INPUT:
    /// a step on odd samples, the held output on even ones.
    fn reverb(&mut self, core: usize, attr: u16, input: [i32; 2]) -> [i32; 2] {
        if attr & 0x80 == 0 {
            self.cores[core].reverb.output = [0; 2];
            return [0; 2];
        }
        let state = &mut self.cores[core].reverb;
        if self.samples & 1 == 0 {
            state.even_input = input;
            return state.output;
        }
        let averaged = [
            (state.even_input[0] + input[0]) >> 1,
            (state.even_input[1] + input[1]) >> 1,
        ];
        let output = self.reverb_step(core, averaged);
        self.cores[core].reverb.output = output;
        output
    }

    /// One 24 kHz reverb step, psx-spx's formula: both sides' same- and
    /// other-side reflections into the work area, four combs, two all-pass
    /// filters; the work area moves one halfword on.
    fn reverb_step(&mut self, core: usize, input: [i32; 2]) -> [i32; 2] {
        let area = 0x2e0 + core as u32 * 0x400;
        let volumes = 0x760 + core as u32 * 0x28;
        let start = self.address(area);
        let end = (u32::from(self.reg(area + 0x5c)) << 16 | 0xffff) & WORD_MASK;
        if end <= start {
            return [0; 2];
        }
        let size = i64::from(end - start + 1);
        let state = &mut self.cores[core].reverb;
        if !(start..=end).contains(&state.position) {
            state.position = start;
        }
        let position = i64::from(state.position - start);
        // A work-area address: the position plus OFFSET minus BACK, wrapped;
        // no division in the usual case.
        let at = move |offset: u32, back: u32| {
            let x = position + i64::from(offset) - i64::from(back);
            let x = if (0..size).contains(&x) {
                x
            } else if (size..2 * size).contains(&x) {
                x - size
            } else if (-size..0).contains(&x) {
                x + size
            } else {
                x.rem_euclid(size)
            };
            start + x as u32
        };
        let offset = |s: &Self, reg: u32| s.address(area + reg);
        let volume = |s: &Self, reg: u32| i32::from(s.reg(volumes + reg) as i16);
        let mul = |x: i32, v: i32| ((i64::from(x) * i64::from(v)) >> 15) as i32;
        let (v_iir, v_wall) = (volume(self, 0x14), volume(self, 0x1e));
        let (v_apf1, v_apf2) = (volume(self, 0x20), volume(self, 0x22));
        let combs = [0x16, 0x18, 0x1a, 0x1c].map(|reg| volume(self, reg));
        let (d_apf1, d_apf2) = (offset(self, 0x04), offset(self, 0x08));
        let mut output = [0; 2];
        for side in 0..2usize {
            let pick = |left: u32, right: u32| if side == 0 { left } else { right };
            let lin = mul(input[side], volume(self, pick(0x24, 0x26)));
            // Same side, then the other side's reflection (left reads B0).
            for (dest, source) in [
                (pick(0x0c, 0x10), pick(0x24, 0x28)),
                (pick(0x2c, 0x30), pick(0x48, 0x44)),
            ] {
                let (m, d) = (offset(self, dest), offset(self, source));
                let previous = i32::from(self.read_ram(at(m, 1)) as i16);
                let reflected = i32::from(self.read_ram(at(d, 0)) as i16);
                let value = mul(lin + mul(reflected, v_wall) - previous, v_iir) + previous;
                self.write_ram(at(m, 0), clamp16(value) as i16 as u16);
            }
            let sources = [
                pick(0x14, 0x18),
                pick(0x1c, 0x20),
                pick(0x34, 0x38),
                pick(0x3c, 0x40),
            ];
            let mut o = 0;
            for (source, v) in sources.into_iter().zip(combs) {
                let m = offset(self, source);
                o += mul(i32::from(self.read_ram(at(m, 0)) as i16), v);
            }
            for (dest, delay, v) in [
                (pick(0x4c, 0x50), d_apf1, v_apf1),
                (pick(0x54, 0x58), d_apf2, v_apf2),
            ] {
                let m = offset(self, dest);
                let back = i32::from(self.read_ram(at(m, delay)) as i16);
                o -= mul(v, back);
                self.write_ram(at(m, 0), clamp16(o) as i16 as u16);
                o = mul(clamp16(o), v) + back;
            }
            output[side] = clamp16(o);
        }
        let state = &mut self.cores[core].reverb;
        state.position = if state.position >= end {
            start
        } else {
            state.position + 1
        };
        output
    }
    /// Earliest sample, programmed transfer or DMA opportunity.
    pub(crate) fn next_audio_event_ee(&self) -> u64 {
        let mut next = EE_CLOCKS_PER_SAMPLE - self.sample_phase;
        for (index, core) in self.cores.iter().enumerate() {
            if !core.pio.is_empty() && self.mode(index) == 1 {
                next = next.min(EE_CLOCKS_PER_HALFWORD - core.pio_phase);
            }
        }
        self.next_dma_event_ee().map_or(next, |t| next.min(t))
    }

    pub fn advance_ee(&mut self, mut cycles: u64) -> Result<(), Error> {
        if cycles == 0 {
            return Ok(());
        }
        self.execution_supported()?;
        while cycles != 0 {
            let mut chunk = cycles.min(EE_CLOCKS_PER_SAMPLE - self.sample_phase);
            for core in 0..2 {
                let c = &self.cores[core];
                if self.mode(core) == 1 && !c.pio.is_empty() {
                    chunk = chunk.min(EE_CLOCKS_PER_HALFWORD - c.pio_phase);
                }
            }
            for core in 0..2 {
                let mode = self.mode(core);
                let c = &mut self.cores[core];
                if let Some(d) = &mut c.dma
                    && d.clock_enabled
                    && !d.auto.is_some_and(|a| a.waiting)
                {
                    let limit = u64::from(d.remaining) * EE_CLOCKS_PER_DMA_WORD;
                    d.credit = d.credit.saturating_add(chunk).min(limit);
                }
                if mode == 1 && !c.pio.is_empty() {
                    c.pio_phase += chunk;
                }
                if c.pio_phase == EE_CLOCKS_PER_HALFWORD {
                    c.pio_phase = 0;
                    let value = c.pio.pop_front().unwrap();
                    let at = c.tsa;
                    c.tsa = (at + 1) & WORD_MASK;
                    self.write_ram(at, value);
                }
            }
            self.sample_phase += chunk;
            cycles -= chunk;
            if self.sample_phase == EE_CLOCKS_PER_SAMPLE {
                self.sample_phase = 0;
                self.sample()?;
            }
        }
        Ok(())
    }

    fn sample(&mut self) -> Result<(), Error> {
        let pos = self.samples as u32 & 511;
        // Playback entering the half an AutoDMA block filled frees the other.
        for core in 0..2 {
            if let Some(auto) = self.cores[core].dma.as_mut().and_then(|d| d.auto.as_mut())
                && auto.waiting
                && pos / 256 == auto.half
            {
                *auto = AutoBlock {
                    half: 1 - auto.half,
                    written: 0,
                    waiting: false,
                };
            }
        }
        let mut external = [0i32; 2];
        for core in 0..2 {
            let base = core as u32 * 0x400;
            let attr = self.attr(core);
            if attr & 0x8000 == 0 {
                external = [0; 2];
                continue;
            }
            let pmon = self.pair(base + 0x180);
            let non = self.pair(base + 0x184);
            let dry = [self.pair(base + 0x188), self.pair(base + 0x190)];
            let wet = [self.pair(base + 0x18c), self.pair(base + 0x194)];
            let mmix = self.reg(base + 0x198);
            let global = 0x760 + core as u32 * 0x28;
            let c = &mut self.cores[core];
            c.noise_timer -= 4 + i32::from(attr >> 8 & 3);
            if c.noise_timer < 0 {
                let parity =
                    (c.noise >> 15 ^ c.noise >> 12 ^ c.noise >> 11 ^ c.noise >> 10 ^ 1) & 1;
                c.noise = c.noise.wrapping_mul(2) | parity;
                let period = 0x20000 >> (attr >> 10 & 15);
                c.noise_timer += period;
                if c.noise_timer < 0 {
                    c.noise_timer += period;
                }
            }
            let noise = c.noise as i16;
            let kon = std::mem::take(&mut c.kon);
            let koff = std::mem::take(&mut c.koff);
            for (n, v) in c.voices.iter_mut().enumerate() {
                if kon >> n & 1 != 0 {
                    v.key_on();
                    c.endx &= !(1 << n);
                }
                if koff >> n & 1 != 0 {
                    v.key_off();
                }
            }
            let mut mixed = [[0i32; 2]; 2];
            for n in 0..24 {
                if let Some(at) = self.cores[core].voices[n].fetch() {
                    let words = std::array::from_fn(|i| self.read_ram((at + i as u32) & WORD_MASK));
                    self.cores[core].voices[n].decode(words);
                }
                let modulator =
                    (n != 0 && pmon >> n & 1 != 0).then(|| self.cores[core].voices[n - 1].out);
                let v = &mut self.cores[core].voices[n];
                let (out, ended) = v.sample((non >> n & 1 != 0).then_some(noise), modulator);
                for side in 0..2 {
                    let scaled = (out * v.volume[side].level()) >> 15;
                    if dry[side] >> n & 1 != 0 {
                        mixed[0][side] += scaled;
                    }
                    if wet[side] >> n & 1 != 0 {
                        mixed[1][side] += scaled;
                    }
                    v.volume[side].tick();
                }
                if ended {
                    self.cores[core].endx |= 1 << n;
                }
                if n == 1 || n == 3 {
                    let at = (if n == 1 { 0x400 } else { 0x600 }) + core as u32 * 0x800 + pos;
                    self.write_ram(at, out as i16 as u16);
                }
            }
            let capture = 0x1000 + core as u32 * 0x800;
            for (route, stereo) in mixed.iter_mut().enumerate() {
                for (side, channel) in stereo.iter_mut().enumerate() {
                    *channel = clamp16(*channel);
                    self.write_ram(
                        capture + route as u32 * 0x400 + side as u32 * 0x200 + pos,
                        *channel as i16 as u16,
                    );
                }
            }
            let mut dry = [0; 2];
            let mut wet = [0; 2];
            for side in 0..2 {
                let voice_gate = if side == 0 { 0x800 } else { 0x400 };
                let input_gate = if side == 0 { 0x80 } else { 0x40 };
                let external_gate = if side == 0 { 8 } else { 4 };
                // The input ring is real RAM, even before an AutoDMA engine
                // exists. Enabling an AutoDMA transfer itself is rejected.
                let input = i32::from(
                    self.read_ram(0x2000 + core as u32 * 0x400 + side as u32 * 0x200 + pos) as i16,
                );
                let input =
                    (input * i32::from(self.reg(global + 12 + side as u32 * 2) as i16)) >> 15;
                let ext = (external[side]
                    * i32::from(self.reg(global + 8 + side as u32 * 2) as i16))
                    >> 15;
                // Each wet gate is its dry gate's bit shifted right by two.
                for (sum, shift) in [(&mut dry[side], 0), (&mut wet[side], 2)] {
                    if mmix & voice_gate >> shift != 0 {
                        *sum += mixed[if shift == 0 { 0 } else { 1 }][side];
                    }
                    if mmix & input_gate >> shift != 0 {
                        *sum += input;
                    }
                    if core == 1 && mmix & external_gate >> shift != 0 {
                        *sum += ext;
                    }
                }
            }
            let reverb = self.reverb(core, attr, wet.map(clamp16));
            let mut output = [0; 2];
            for side in 0..2 {
                let evol = i32::from(self.reg(global + 4 + side as u32 * 2) as i16);
                let total = dry[side] + ((reverb[side] * evol) >> 15);
                let main = &mut self.cores[core].main[side];
                main.tick();
                output[side] = if attr & 0x4000 != 0 {
                    clamp16((clamp16(total) * main.level()) >> 15)
                } else {
                    0
                };
            }
            external = output;
            if core == 0 {
                self.write_ram(0x800 + pos, output[0] as i16 as u16);
                self.write_ram(0xa00 + pos, output[1] as i16 as u16);
            }
        }
        self.samples = self.samples.wrapping_add(1);
        if self.audio.len() == AUDIO_CAPACITY {
            self.audio.pop_front();
            self.audio_dropped = self.audio_dropped.saturating_add(1);
        }
        self.audio.push_back(external.map(|s| s as i16));
        Ok(())
    }
}
