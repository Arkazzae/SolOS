//! EE bus, shared IOP/VU storage, scratchpad and host-supplied read-only ROM.
//!
//! RAM aliases share bytes. System-mode CPU translation is implemented in COP0;
//! host accesses use these explicit bus views. Unknown devices fail explicitly.
//! Map reference: https://github.com/PCSX2/pcsx2/blob/master/pcsx2/Memory.cpp

use crate::hardware::Hardware;
use std::fmt;
#[path = "sif_ee.rs"]
mod sif_ee;

pub const RAM_SIZE: usize = 32 * 1024 * 1024;
pub const SCRATCHPAD_BASE: u32 = 0x7000_0000;
pub const SCRATCHPAD_SIZE: usize = 16 * 1024;
pub const BIOS_SIZE: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryError {
    Unmapped {
        address: u32,
        len: usize,
    },
    Unaligned {
        address: u32,
        alignment: u8,
    },
    ReadOnly {
        address: u32,
    },
    BiosSize {
        len: usize,
    },
    Device {
        address: u32,
        reason: &'static str,
    },
    Graphics {
        address: u32,
        error: crate::gs::GsError,
    },
    Vector {
        unit: u8,
        error: crate::vu::VuError,
    },
    Vif {
        unit: u8,
        error: crate::vif::VifError,
    },
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unmapped { address, len } => {
                write!(f, "unmapped EE memory at {address:#010x} ({len} bytes)")
            }
            Self::Unaligned { address, alignment } => {
                write!(
                    f,
                    "EE address {address:#010x} is not aligned to {alignment} bytes"
                )
            }
            Self::ReadOnly { address } => write!(f, "read-only EE ROM at {address:#010x}"),
            Self::BiosSize { len } => write!(f, "EE BIOS must be exactly 4 MiB, got {len} bytes"),
            Self::Device { address, reason } => write!(f, "EE device at {address:#010x}: {reason}"),
            Self::Graphics { address, error } => {
                write!(f, "EE graphics at {address:#010x}: {error}")
            }
            Self::Vector { unit, error } => write!(f, "VU{unit}: {error}"),
            Self::Vif { unit, error } => write!(f, "VIF{unit}: {error}"),
        }
    }
}

impl std::error::Error for MemoryError {}

#[derive(Clone, Copy)]
enum Region {
    Ram,
    Scratchpad,
    Bios,
    Iop,
    Vu0Code,
    Vu0Data,
    Vu1Code,
    Vu1Data,
    IopScratch,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Memory {
    #[serde(with = "savestate::snapshot::bytes")]
    ram: Box<[u8]>,
    #[serde(with = "savestate::snapshot::bytes")]
    scratchpad: Box<[u8]>,
    #[serde(skip)]
    bios: Option<Box<[u8]>>,
    #[serde(with = "savestate::snapshot::bytes")]
    iop: Box<[u8]>,
    #[serde(with = "savestate::snapshot::bytes")]
    vu0_code: Box<[u8]>,
    #[serde(with = "savestate::snapshot::bytes")]
    vu0_data: Box<[u8]>,
    #[serde(with = "savestate::snapshot::bytes")]
    vu1_code: Box<[u8]>,
    #[serde(with = "savestate::snapshot::bytes")]
    vu1_data: Box<[u8]>,
    #[serde(skip)]
    vu1_cache: Box<[crate::vu::Pair]>,
    pub hardware: Hardware,
    pub vu: [crate::vu::Vu; 2],
    pub gs: crate::gs::Gs,
    #[serde(with = "savestate::snapshot::bytes")]
    iop_scratch: Box<[u8]>,
    pub iop_hardware: crate::iop_bus::IopHardware,
    /// USB bus master is independent of the replaceable native IOP kernel.
    pub ohci: crate::ohci::Ohci,
    // Own cold-boot profile: software explicitly enables the PS2 USB block.
    // No undocumented readback value for the SoC control port is fabricated.
    usb_enabled: bool,
    /// Sound RAM, voices and the audio clock survive an IOP software reboot.
    pub spu2: crate::spu2::Spu2,
    iop_device_phase: u8,
    // Physical video wires survive replacement of the IOP's device state.
    iop_horizontal_blank: bool,
    iop_vertical_blank: bool,
    vu_credit: [i64; 2],
    vu_pending: [Option<crate::vu::Effects>; 2],
    #[serde(skip)]
    pub device_error: Option<MemoryError>,
    pub vif: [crate::vif::Vif; 2],
    pub sif: crate::sif::Sif,
    pub ipu: crate::ipu::Ipu,
    dma_end: [bool; 10],
    /// The latest chain tags the DMA channels read, for a report: (channel, TADR, the tag's low
    /// 64 bits).
    dma_tags: std::collections::VecDeque<(u8, u32, u64)>,
}

/// How many tags [`Memory::dma_tags`] keeps.
pub const DMA_TAG_HISTORY: usize = 24;

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

/// Resolve only the explicitly supported direct RAM views. In particular,
/// masking every address would incorrectly turn MMIO/TLB space into RAM.
pub(crate) fn ram_offset(address: u32, len: usize) -> Option<usize> {
    let base = match address {
        0x0000_0000..=0x01ff_ffff => 0,
        0x2000_0000..=0x21ff_ffff => 0x2000_0000,
        0x3000_0000..=0x31ff_ffff => 0x3000_0000,
        0x8000_0000..=0x81ff_ffff => 0x8000_0000,
        0xa000_0000..=0xa1ff_ffff => 0xa000_0000,
        _ => return None,
    };
    let offset = (address - base) as usize;
    (len <= RAM_SIZE - offset).then_some(offset)
}

impl Memory {
    /// Decode into temporary storage. Check fixed-size buffers before indexed
    /// guest access and rebuild the VU1 instruction cache from microcode.
    pub(crate) fn restore_buffers(&mut self, current: &Self) -> Result<(), String> {
        if self.ram.len() != RAM_SIZE
            || self.scratchpad.len() != SCRATCHPAD_SIZE
            || self.iop.len() != 2 * 1024 * 1024
            || self.iop_scratch.len() != 1024
            || self.vu0_code.len() != 4096 || self.vu0_data.len() != 4096
            || self.vu1_code.len() != 16384 || self.vu1_data.len() != 16384
            || self.gs.vram().len() != crate::gs::VRAM_SIZE
            || self.spu2.ram().len() != crate::spu2::RAM_BYTES / 2
            || (0..2).any(|port| self.iop_hardware.sio2.card(port)
                .and_then(crate::mc::MemoryCard::image)
                .is_some_and(|rows| rows.len() != crate::mc::CARD_BYTES))
        {
            return Err("invalid PS2 memory or card size".into());
        }
        self.vu1_cache = vec![crate::vu::Pair::default(); 2048].into_boxed_slice();
        self.bios = current.bios.clone();
        Ok(())
    }

    /// Fetch from the direct low RAM view without probing the device bus.
    /// A read per instruction keeps writes to executable RAM immediately visible.
    #[inline]
    pub(crate) fn ram_word(&self, address: u32) -> Option<u32> {
        let word = self.ram.get(address as usize..)?.first_chunk()?;
        Some(u32::from_le_bytes(*word))
    }

    /// Both ranges have already been checked against the direct RAM view.
    pub(crate) fn copy_ram(&mut self, src: usize, dst: usize, len: usize) -> u8 {
        self.ram.copy_within(src..src + len, dst);
        self.ram[dst + len - 1]
    }

    /// A naturally aligned access fits in RAM once the starting byte has
    /// been resolved by ram_offset: its size divides the size of RAM.
    #[inline]
    pub(crate) fn ram_at<const N: usize>(&mut self, offset: usize) -> &mut [u8; N] {
        debug_assert!(offset.is_multiple_of(N));
        self.ram[offset..].first_chunk_mut().unwrap()
    }

    pub fn new() -> Self {
        Self {
            ram: vec![0; RAM_SIZE].into_boxed_slice(),
            scratchpad: vec![0; SCRATCHPAD_SIZE].into_boxed_slice(),
            bios: None,
            iop: vec![0; 2 * 1024 * 1024].into_boxed_slice(),
            vu0_code: vec![0; 4096].into_boxed_slice(),
            vu0_data: vec![0; 4096].into_boxed_slice(),
            vu1_cache: vec![crate::vu::Pair::default(); 2048].into_boxed_slice(),
            vu1_code: vec![0; 16384].into_boxed_slice(),
            vu1_data: vec![0; 16384].into_boxed_slice(),
            hardware: Hardware::default(),
            vu: std::array::from_fn(crate::vu::Vu::new),
            gs: crate::gs::Gs::new(),
            iop_scratch: vec![0; 1024].into_boxed_slice(),
            iop_hardware: crate::iop_bus::IopHardware::default(),
            ohci: crate::ohci::Ohci::new(),
            usb_enabled: false,
            spu2: crate::spu2::Spu2::new(),
            iop_device_phase: 0,
            iop_horizontal_blank: false,
            iop_vertical_blank: false,
            vu_credit: [0; 2],
            vu_pending: [None; 2],
            device_error: None,
            vif: std::array::from_fn(|unit| crate::vif::Vif::new(unit as u8)),
            sif: crate::sif::Sif::new(),
            ipu: crate::ipu::Ipu::new(),
            dma_end: [false; 10],
            dma_tags: Default::default(),
        }
    }

    fn locate(address: u32, len: usize) -> Result<(Region, usize), MemoryError> {
        if let Some(offset) = ram_offset(address, len) {
            return Ok((Region::Ram, offset));
        }
        let bios_address = match address {
            0x1fc0_0000..=0x1fff_ffff => Some(address - 0x1fc0_0000),
            0x9fc0_0000..=0x9fff_ffff => Some(address - 0x9fc0_0000),
            0xbfc0_0000..=0xbfff_ffff => Some(address - 0xbfc0_0000),
            _ => None,
        };
        if let Some(offset) = bios_address
            && len <= BIOS_SIZE - offset as usize
        {
            return Ok((Region::Bios, offset as usize));
        }
        let physical = if (0x8000_0000..0xc000_0000).contains(&address) {
            address & 0x1fff_ffff
        } else {
            address
        };
        let extra = match physical {
            0x1f80_0000..=0x1f80_03ff => {
                Some((Region::IopScratch, (physical - 0x1f80_0000) as usize, 1024))
            }
            0x1c00_0000..=0x1c7f_ffff => Some((
                Region::Iop,
                (physical - 0x1c00_0000) as usize % (2 * 1024 * 1024),
                2 * 1024 * 1024,
            )),
            0x1100_0000..=0x1100_3fff => {
                Some((Region::Vu0Code, (physical as usize & 0x3fff) % 4096, 4096))
            }
            0x1100_4000..=0x1100_7fff => {
                Some((Region::Vu0Data, (physical as usize & 0x3fff) % 4096, 4096))
            }
            0x1100_8000..=0x1100_bfff => Some((Region::Vu1Code, physical as usize & 0x3fff, 16384)),
            0x1100_c000..=0x1100_ffff => Some((Region::Vu1Data, physical as usize & 0x3fff, 16384)),
            _ => None,
        };
        if let Some((region, offset, size)) = extra
            && len <= size - offset
        {
            return Ok((region, offset));
        }
        if (SCRATCHPAD_BASE..SCRATCHPAD_BASE + SCRATCHPAD_SIZE as u32).contains(&address) {
            let offset = (address - SCRATCHPAD_BASE) as usize;
            if len <= SCRATCHPAD_SIZE - offset {
                return Ok((Region::Scratchpad, offset));
            }
        }
        Err(MemoryError::Unmapped { address, len })
    }

    pub fn check_range(&self, address: u32, len: usize) -> Result<(), MemoryError> {
        self.read(address, len).map(|_| ())
    }

    /// Host supplies its own firmware bytes. The core never reads a path.
    pub fn load_bios(&mut self, bytes: &[u8]) -> Result<(), MemoryError> {
        if bytes.len() != BIOS_SIZE {
            return Err(MemoryError::BiosSize { len: bytes.len() });
        }
        self.bios = Some(bytes.to_vec().into_boxed_slice());
        Ok(())
    }

    pub fn read(&self, address: u32, len: usize) -> Result<&[u8], MemoryError> {
        let (region, offset) = Self::locate(address, len)?;
        let bytes = match region {
            Region::Ram => &self.ram,
            Region::Scratchpad => &self.scratchpad,
            Region::Bios => self
                .bios
                .as_ref()
                .ok_or(MemoryError::Unmapped { address, len })?,
            Region::Iop => &self.iop,
            Region::Vu0Code => &self.vu0_code,
            Region::Vu0Data => &self.vu0_data,
            Region::Vu1Code => &self.vu1_code,
            Region::Vu1Data => &self.vu1_data,
            Region::IopScratch => &self.iop_scratch,
        };
        Ok(&bytes[offset..offset + len])
    }

    fn range_mut(&mut self, address: u32, len: usize) -> Result<&mut [u8], MemoryError> {
        let (region, offset) = Self::locate(address, len)?;
        let bytes = match region {
            Region::Ram => &mut self.ram,
            Region::Scratchpad => &mut self.scratchpad,
            Region::Bios => {
                return Err(if self.bios.is_some() {
                    MemoryError::ReadOnly { address }
                } else {
                    MemoryError::Unmapped { address, len }
                });
            }
            Region::Iop => &mut self.iop,
            Region::Vu0Code => &mut self.vu0_code,
            Region::Vu0Data => &mut self.vu0_data,
            Region::Vu1Code => &mut self.vu1_code,
            Region::Vu1Data => &mut self.vu1_data,
            Region::IopScratch => &mut self.iop_scratch,
        };
        Ok(&mut bytes[offset..offset + len])
    }

    /// Validate the complete range before writing; a fault changes no bytes.
    pub fn load(&mut self, address: u32, bytes: &[u8]) -> Result<(), MemoryError> {
        self.range_mut(address, bytes.len())?.copy_from_slice(bytes);
        Ok(())
    }

    pub fn fill(&mut self, address: u32, len: usize, value: u8) -> Result<(), MemoryError> {
        self.range_mut(address, len)?.fill(value);
        Ok(())
    }

    fn aligned(address: u32, alignment: u8) -> Result<(), MemoryError> {
        if address & (u32::from(alignment) - 1) != 0 {
            return Err(MemoryError::Unaligned { address, alignment });
        }
        Ok(())
    }

    pub fn read_u8(&self, address: u32) -> Result<u8, MemoryError> {
        if let Some(at) = ram_offset(address, 1) {
            return Ok(self.ram[at]);
        }
        if let Some(value) = self.device_read(address, 1)? {
            return Ok(value as u8);
        }
        Ok(self.read(address, 1)?[0])
    }

    pub fn write_u8(&mut self, address: u32, value: u8) -> Result<(), MemoryError> {
        if let Some(at) = ram_offset(address, 1) {
            self.ram[at] = value;
            return Ok(());
        }
        if self.device_write(address, 1, u128::from(value))? {
            return Ok(());
        }
        self.load(address, &[value])
    }

    /// The latest chain tags the DMA channels read, oldest first.
    pub fn dma_tags(&self) -> impl Iterator<Item = (u8, u32, u64)> + '_ {
        self.dma_tags.iter().copied()
    }

    pub fn advance(&mut self, ticks: u64) {
        for (core, channel) in [(0, 4), (1, 7)] {
            self.spu2
                .set_dma_clock_enabled(core, self.iop_hardware.dma.enabled(channel));
        }
        if let Err(error) = self.prepare_iop_spu2_requests() {
            self.device_error = Some(error);
            return;
        }
        if ticks <= 1 {
            self.advance_slice(ticks);
            return;
        }
        let mut left = ticks;
        while left != 0 {
            // Retire each elapsed audio-DMA word before charging more sound
            // samples. Large host advances keep the same ordering as single
            // ticks; a globally/DPCR-paused request gains no clock credit.
            let audio_deadline = self.spu2.next_dma_event_ee();
            let competing_work = audio_deadline.is_some()
                && ((0..13).any(|channel| {
                    !matches!(channel, 4 | 7) && self.iop_hardware.dma.enabled(channel)
                }) || self.iop_hardware.sio2.snapshot().active
                    || self.hardware.dma_enabled()
                        && self
                            .hardware
                            .dma
                            .iter()
                            .any(|channel| channel.chcr & 0x100 != 0)
                    || (0..2).any(|unit| self.vu_busy(unit) || self.vif[unit].queued_bytes() != 0));
            let slice = left.min(if competing_work {
                // The existing bus pump has a bounded quantum per EE tick.
                // Preserve those arbitration opportunities when another
                // stream would otherwise consume the audio deadline's turn.
                1
            } else {
                audio_deadline.unwrap_or(left)
            });
            self.advance_slice(slice);
            left -= slice;
            if self.device_error.is_some() {
                break;
            }
        }
    }

    pub fn usb_enabled(&self) -> bool {
        self.usb_enabled
    }

    /// After a synchronized tick, empty SIF receivers and audio channels
    /// waiting for word credit can remain armed. The caller must bound the
    /// interval by the next SPU2 event and synchronize again after IOP work.
    pub(crate) fn bus_idle(&self, clocks: u64, overlap_vu1: bool) -> bool {
        self.sif.fifo.iter().all(|fifo| fifo.is_empty())
            && !self.gs.interrupt
            && !self.ipu.interrupt
            && (!self.usb_enabled || u64::from(self.iop_device_phase) == clocks & 7)
            && !self.iop_hardware.sio2.snapshot().active
            && !self.vu_busy(0)
            && self.vif[0].idle()
            && if overlap_vu1 {
                (self.vif[1].idle() || self.vif[1].waiting_for_vu())
                    && (self.hardware.dma[1].chcr & 0x100 == 0
                        || self.vif[1].queued_bytes() + 16 > crate::vif::QUEUE_CAPACITY)
            } else {
                !self.vu_busy(1) && self.vif[1].idle()
            }
            && (0..13).all(|i| matches!(i, 4 | 7 | 10) || !self.iop_hardware.dma.enabled(i))
            && (0..7).all(|i| {
                i == 5 || (overlap_vu1 && i == 1) || self.hardware.dma[i].chcr & 0x100 == 0
            })
            && (self.hardware.dma[5].chcr & 0x100 == 0
                || self.hardware.dma[5].qwc != 0
                || self.hardware.dma[5].chcr & 0xc == 4 && !self.dma_end[5])
    }

    #[inline]
    pub(crate) fn vu1_event_due(&mut self, elapsed: u64) -> bool {
        if self.vu_credit[1].unsigned_abs() < elapsed && self.run_independent_vu1(elapsed) < elapsed
        {
            return true;
        }
        self.vu_credit[1].unsigned_abs() == elapsed
            && self.vu_pending[1].is_some_and(|e| e.interrupt || e.stopped || e.xgkick.is_some())
    }

    /// Local EE instructions cannot observe VU1. Execute
    /// independent pairs up to the next bus-visible effect, debiting credit
    /// exactly as for single ticks. The normal device slice repays that
    /// credit and applies the last effect before VIF or DMA can resume.
    pub(crate) fn run_independent_vu1(&mut self, limit: u64) -> u64 {
        debug_assert!(self.vu_busy(1));
        let mut elapsed = self.vu_credit[1].unsigned_abs();
        if self.vu_pending[1].is_some_and(|e| e.interrupt || e.stopped || e.xgkick.is_some()) {
            return elapsed.min(limit);
        }
        let mut pending = self.vu_pending[1];
        while elapsed < limit && self.vu[1].running() {
            let Ok(effect) =
                self.vu[1].step_cached(&self.vu1_code, &mut self.vu1_data, &mut self.vu1_cache)
            else {
                // Retry the fault on its own synchronized tick.
                break;
            };
            elapsed += u64::from(effect.cycles.max(1));
            pending = Some(effect);
            if effect.stopped || effect.interrupt || effect.xgkick.is_some() {
                break;
            }
        }
        self.vu_credit[1] = -(elapsed as i64);
        self.vu_pending[1] = pending;
        elapsed.min(limit)
    }

    pub(crate) fn set_usb_enabled(&mut self, enabled: bool) {
        self.usb_enabled = enabled;
    }

    fn advance_slice(&mut self, ticks: u64) {
        self.advance_inner(ticks, false);
    }

    /// The EE scheduler has checked bus_idle and bounded this interval by
    /// the first audio transfer, device edge or non-idle IOP instruction.
    pub(crate) fn advance_local(&mut self, ticks: u64) {
        // A preissued VU1 pair may complete exactly on this endpoint.
        self.advance_inner(ticks, !self.vu_busy(1));
    }

    fn advance_inner(&mut self, ticks: u64, local: bool) {
        self.hardware.advance(ticks);
        self.iop_hardware
            .timers
            .synchronize_blank_levels(self.iop_horizontal_blank, self.iop_vertical_blank);
        self.iop_hardware.interrupt_status |= self.iop_hardware.timers.advance_ee(ticks);
        let iop_ticks = ticks / 8 + (u64::from(self.iop_device_phase) + (ticks & 7)) / 8;
        self.iop_device_phase = ((u64::from(self.iop_device_phase) + (ticks & 7)) & 7) as u8;
        let usb_dma_enabled = self.iop_hardware.dma.read(0x1f80_1570).unwrap_or(0) & (1 << 27) != 0;
        if self.usb_enabled
            && let Err(error) =
                self.ohci
                    .advance_with_dma(iop_ticks, &mut self.iop, usb_dma_enabled)
        {
            self.device_error = Some(MemoryError::Device {
                address: crate::ohci::BASE,
                reason: error.reason(),
            });
        }
        self.refresh_iop_ohci_irq();
        if let Err(error) = self.spu2.advance_ee(ticks) {
            self.device_error = Some(MemoryError::Device {
                address: 0x1f90_0000,
                reason: error.reason(),
            });
        }
        self.refresh_iop_spu2_irq();
        if local {
            for unit in &mut self.vu {
                unit.advance(ticks as u32);
            }
            // Only the two audio channels may have gained DMA credit.
            if (self.iop_hardware.dma.enabled(4) || self.iop_hardware.dma.enabled(7))
                && let Err(error) = self.advance_iop_dma(16)
            {
                self.device_error = Some(error);
            }
            return;
        }
        for index in 0..2 {
            self.vu_credit[index] =
                self.vu_credit[index].saturating_add(ticks.min(i64::MAX as u64) as i64);
            if self.vu_credit[index] >= 0
                && let Some(effect) = self.vu_pending[index].take()
                && let Err(error) = self.vu_effect(index, effect)
            {
                self.device_error = Some(error);
            }
            while self.vu_credit[index] > 0 && self.vu[index].running() {
                let step = if index == 0 {
                    let (vu0, vu1) = self.vu.split_at_mut(1);
                    vu0[0].step_micro_with_peer(
                        &self.vu0_code,
                        &mut self.vu0_data,
                        Some(&mut vu1[0]),
                    )
                } else {
                    self.vu[1].step_cached(&self.vu1_code, &mut self.vu1_data, &mut self.vu1_cache)
                };
                match step {
                    Ok(effect) => {
                        self.vu_credit[index] -= i64::from(effect.cycles.max(1));
                        if self.vu_credit[index] < 0 {
                            self.vu_pending[index] = Some(effect);
                            break;
                        }
                        if let Err(error) = self.vu_effect(index, effect) {
                            self.device_error = Some(error);
                            break;
                        }
                    }
                    Err(error) => {
                        self.device_error = Some(MemoryError::Vector {
                            unit: index as u8,
                            error,
                        });
                        break;
                    }
                }
            }
            if !self.vu[index].running() && self.vu_credit[index] > 0 {
                self.vu[index].advance(self.vu_credit[index].min(u32::MAX as i64) as u32);
                self.vu_credit[index] = 0;
            }
        }
        for index in 0..2 {
            if self.vif[index].idle() {
                continue;
            }
            if let Err(error) = self.process_vif(index) {
                self.device_error = Some(error);
            }
        }
        if let Err(error) = self.advance_iop_dma(16) {
            self.device_error = Some(error);
        }
        if self.hardware.dma_enabled() {
            for index in 0..5 {
                if self.hardware.dma[index].chcr & 0x100 != 0
                    && let Err(error) = self.stream_dma(index, 16)
                {
                    self.device_error = Some(error);
                }
            }
            for index in [5, 6] {
                if self.hardware.dma[index].chcr & 0x100 != 0
                    && let Err(error) = self.dma_transfer(index)
                {
                    self.device_error = Some(error);
                }
            }
        }
        if self.ipu.interrupt {
            self.ipu.interrupt = false;
            self.hardware.intc_stat |= 1 << 8;
        }
        if self.gs.interrupt {
            self.gs.interrupt = false;
            self.hardware.intc_stat |= 1;
        }
    }

    /// Bus-visible busy includes the time charged by an atomically interpreted
    /// micro pair. Its internal result can be ahead of the shared EE clock.
    pub fn vu_busy(&self, unit: usize) -> bool {
        self.vu[unit].running() || self.vu_credit[unit] < 0
    }

    pub fn read_vu_control(&self, index: usize) -> u32 {
        if index == 29 {
            let status =
                |unit: usize| (self.vu[unit].control(29) & 254) | u32::from(self.vu_busy(unit));
            status(0) | (status(1) << 8)
        } else if index == 28 {
            self.vu[0].control(28) | self.vu[1].control(28)
        } else {
            self.vu[0].control(index)
        }
    }

    pub fn vu0_macro(&mut self, instruction: u32) -> Result<(), MemoryError> {
        let (vu0, vu1) = self.vu.split_at_mut(1);
        let effect = vu0[0]
            .execute_macro_with_peer(instruction, &mut self.vu0_data, Some(&mut vu1[0]))
            .map_err(|error| MemoryError::Vector { unit: 0, error })?;
        self.vu_credit[0] -= i64::from(effect.cycles);
        if self.vu_credit[0] < 0 {
            self.vu_pending[0] = Some(effect);
            Ok(())
        } else {
            self.vu_effect(0, effect)
        }
    }

    fn vu_effect(&mut self, unit: usize, effect: crate::vu::Effects) -> Result<(), MemoryError> {
        if effect.interrupt {
            self.hardware.intc_stat |= 1 << (6 + unit);
        }
        if let Some(address) = effect.xgkick {
            let mut cursor = address;
            let mut budget = 65536;
            while budget != 0 {
                budget -= 1;
                let tag = self.vu_data_quad(unit, cursor);
                cursor = cursor.wrapping_add(16);
                self.gs
                    .push_gif_path(1, tag)
                    .map_err(|error| MemoryError::Graphics {
                        address: 0x1000_6000,
                        error,
                    })?;
                let loops = (tag as u32) & 0x7fff;
                let format = (tag >> 58) as u32 & 3;
                let nreg = match (tag >> 60) as u32 & 15 {
                    0 => 16,
                    n => n,
                };
                let quads = match format {
                    0 => loops * nreg,
                    1 => (loops * nreg).div_ceil(2),
                    _ => loops,
                };
                if quads > budget {
                    return Err(MemoryError::Device {
                        address,
                        reason: "VU XGKICK payload exceeded diagnostic work budget",
                    });
                }
                budget -= quads;
                for _ in 0..quads {
                    let data = self.vu_data_quad(unit, cursor);
                    cursor = cursor.wrapping_add(16);
                    self.gs
                        .push_gif_path(1, data)
                        .map_err(|error| MemoryError::Graphics {
                            address: 0x1000_6000,
                            error,
                        })?;
                }
                if tag & (1 << 15) != 0 {
                    return Ok(());
                }
            }
            return Err(MemoryError::Device {
                address,
                reason: "VU XGKICK packet exceeded diagnostic work budget without EOP",
            });
        }
        Ok(())
    }

    fn vu_data_quad(&self, unit: usize, address: u32) -> u128 {
        let data = if unit == 0 {
            &self.vu0_data
        } else {
            &self.vu1_data
        };
        let offset = address as usize & (data.len() - 1) & !15;
        u128::from_le_bytes(data[offset..offset + 16].try_into().unwrap())
    }

    pub fn blank(&mut self, vertical: bool, high: bool) {
        self.hardware.blank(vertical, high);
        self.iop_blank(vertical, high);
        if vertical && high {
            self.gs.vblank();
        }
    }

    /// Shared physical video edge, without the GS CSR event delay. The input
    /// level survives IOP reboot so the next real VBLANK end cannot be lost.
    pub fn iop_blank(&mut self, vertical: bool, high: bool) {
        self.iop_hardware
            .timers
            .synchronize_blank_levels(self.iop_horizontal_blank, self.iop_vertical_blank);
        self.iop_hardware.interrupt_status |= self.iop_hardware.timers.blank(vertical, high);
        if vertical {
            self.iop_vertical_blank = high;
        } else {
            self.iop_horizontal_blank = high;
        }
    }

    fn bus_read_value(&mut self, address: u32, width: usize) -> Result<Option<u128>, MemoryError> {
        let physical = Hardware::physical(address);
        if physical == Some(0x1000_5000)
            && self.vif[1].read_register(0).unwrap_or(0) & (1 << 23) == 0
        {
            return Err(MemoryError::Device {
                address,
                reason: "VIF1 FIFO read requires reverse transfer direction",
            });
        }
        if physical == Some(0x1000_7000) {
            return Ok(Some(self.ipu.pop_out_fifo(width)));
        }
        if !matches!(physical, Some(0x1000_6000 | 0x1000_5000)) {
            return Ok(None);
        }
        if !matches!(width, 8 | 16) {
            return Err(MemoryError::Device {
                address,
                reason: "GS FIFO readback requires a 64/128-bit access",
            });
        }
        let mut value = u128::from(
            self.gs
                .read_hwreg()
                .map_err(|error| MemoryError::Graphics { address, error })?,
        );
        if width == 16 {
            value |= u128::from(
                self.gs
                    .read_hwreg()
                    .map_err(|error| MemoryError::Graphics { address, error })?,
            ) << 64;
        }
        Ok(Some(value))
    }

    pub fn bus_read_u8(&mut self, address: u32) -> Result<u8, MemoryError> {
        self.read_u8(address)
    }

    pub fn write_vu_control(&mut self, index: usize, value: u32) -> Result<(), MemoryError> {
        if index == 31 {
            if self.vu_busy(1) {
                return Err(MemoryError::Vector {
                    unit: 1,
                    error: crate::vu::VuError::Busy,
                });
            }
            return self.vu[1]
                .start_micro((value & 0xffff) * 8)
                .map_err(|error| MemoryError::Vector { unit: 1, error });
        }
        self.vu[0]
            .set_control(index, value)
            .map_err(|reason| MemoryError::Device {
                address: 0x1100_0000,
                reason,
            })?;
        if index == 28 {
            let _ = self.vu[1].set_control(28, value);
            if value & 3 != 0 {
                self.vu[0].reset_execution();
                self.vu_credit[0] = 0;
                self.vu_pending[0] = None;
            }
            if value & 0x300 != 0 {
                self.vu[1].reset_execution();
                self.vu_credit[1] = 0;
                self.vu_pending[1] = None;
            }
        }
        Ok(())
    }

    fn device_read(&self, address: u32, width: usize) -> Result<Option<u128>, MemoryError> {
        let Some(physical) = Hardware::physical(address) else {
            return Ok(None);
        };
        if width < 4 {
            return self.narrow_device_read(address, physical, width).map(Some);
        }
        if physical & 15 != 0 {
            return Err(MemoryError::Device {
                address,
                reason: "unsupported EE register access width or offset",
            });
        }
        if physical >= 0x1200_0000 {
            return self
                .gs
                .read_hw(physical - 0x1200_0000)
                .map(|value| Some(u128::from(value)))
                .map_err(|error| MemoryError::Graphics { address, error });
        }
        if let Some((unit, offset)) = Self::vif_register(physical) {
            return self.vif[unit]
                .read_register(offset)
                .map(|value| Some(u128::from(value)))
                .map_err(|error| MemoryError::Vif {
                    unit: unit as u8,
                    error,
                });
        }
        if physical == 0x1000_7000 {
            return Ok(Some(self.ipu.out_fifo.peek().unwrap_or(0)));
        }
        if let Some(value) = self.ipu.read_register(physical, width) {
            return Ok(Some(value));
        }
        self.hardware
            .read(physical)
            .map(|v| Some(u128::from(v)))
            .map_err(|reason| MemoryError::Device { address, reason })
    }

    /// The registers a byte or halfword access can reach: the timers, the GIF's three, the DMAC
    /// channels and the DMAC/INTC/SIF block. Each sits at the start of its 16 bytes, and a narrow
    /// access to one of its bytes is an access to that part of the register. Everything else (the
    /// FIFOs, the VIF and IPU registers, the GS) takes whole words or more.
    fn narrow_register(physical: u32, width: usize) -> Option<u32> {
        let word = physical & !3;
        let register = word & !15 == word
            && (word < 0x1000_2000
                || (0x1000_3000..0x1000_3030).contains(&word)
                || (0x1000_8000..0x1001_0000).contains(&word));
        (register && physical & 15 < 4 && physical & (width as u32 - 1) == 0).then_some(word)
    }

    fn narrow_device_read(
        &self,
        address: u32,
        physical: u32,
        width: usize,
    ) -> Result<u128, MemoryError> {
        let Some(word) = Self::narrow_register(physical, width) else {
            return Err(MemoryError::Device {
                address,
                reason: "unsupported EE register access width or offset",
            });
        };
        let value = self
            .hardware
            .read(word)
            .map_err(|reason| MemoryError::Device { address, reason })?;
        let mask = (1u32 << (width * 8)) - 1;
        Ok(u128::from((value >> ((physical & 3) * 8)) & mask))
    }

    /// A narrow write replaces its bytes of the register and leaves the others as they are, except
    /// in the registers where a written 1 acts on a bit instead of storing it (the DMAC's and
    /// INTC's status, the INTC mask, the SIF flags and a counter's reached flags), which see zeros
    /// in the bytes the access does not reach.
    fn narrow_device_write(
        &mut self,
        address: u32,
        physical: u32,
        width: usize,
        value: u32,
    ) -> Result<bool, MemoryError> {
        let Some(word) = Self::narrow_register(physical, width) else {
            return Err(MemoryError::Device {
                address,
                reason: "unsupported EE register access width or offset",
            });
        };
        let shift = (physical & 3) * 8;
        let mask = ((1u32 << (width * 8)) - 1) << shift;
        let mut kept = self
            .hardware
            .read(word)
            .map_err(|reason| MemoryError::Device { address, reason })?;
        if matches!(
            word,
            0x1000_e010 | 0x1000_f000 | 0x1000_f010 | 0x1000_f220 | 0x1000_f230
        ) {
            kept = 0;
        } else if word < 0x1000_2000 && word & 0x7ff == 0x10 {
            kept &= !0xc00;
        }
        let merged = (kept & !mask) | ((value << shift) & mask);
        self.device_write(address & !3, 4, u128::from(merged))
    }

    fn device_write(
        &mut self,
        address: u32,
        width: usize,
        value: u128,
    ) -> Result<bool, MemoryError> {
        let Some(physical) = Hardware::physical(address) else {
            return Ok(false);
        };
        if width < 4 {
            return self.narrow_device_write(address, physical, width, value as u32);
        }
        if physical & 15 != 0 {
            return Err(MemoryError::Device {
                address,
                reason: "unsupported EE register access width or offset",
            });
        }
        if physical >= 0x1200_0000 {
            self.gs
                .write_hw(physical - 0x1200_0000, value as u64)
                .map_err(|error| MemoryError::Graphics { address, error })?;
            return Ok(true);
        }
        if let Some((unit, offset)) = Self::vif_register(physical) {
            self.vif[unit]
                .write_register(offset, value as u32)
                .map_err(|error| MemoryError::Vif {
                    unit: unit as u8,
                    error,
                })?;
            if unit == 1 && offset == 0x10 && value & 1 != 0 {
                self.hardware.vif_mask_path3 = false;
            }
            self.process_vif(unit)?;
            return Ok(true);
        }
        if matches!(physical, 0x1000_4000 | 0x1000_5000) {
            let unit = usize::from(physical == 0x1000_5000);
            if self.vif[unit].queued_bytes() + width > crate::vif::QUEUE_CAPACITY {
                return Err(MemoryError::Vif {
                    unit: unit as u8,
                    error: crate::vif::VifError::QueueFull {
                        queued: self.vif[unit].queued_bytes(),
                        incoming: width,
                    },
                });
            }
            for i in 0..width / 4 {
                self.vif[unit]
                    .push_word((value >> (i * 32)) as u32)
                    .map_err(|error| MemoryError::Vif {
                        unit: unit as u8,
                        error,
                    })?;
            }
            self.process_vif(unit)?;
            return Ok(true);
        }
        if physical == 0x1000_6000 && width == 16 {
            self.gs
                .push_gif(value)
                .map_err(|error| MemoryError::Graphics { address, error })?;
            return Ok(true);
        }
        if physical == 0x1000_7010 {
            self.ipu.push_in_fifo(width, value);
            return Ok(true);
        }
        if self.ipu.write_register(physical, width, value).is_some() {
            if self.ipu.interrupt {
                self.ipu.interrupt = false;
                self.hardware.intc_stat |= 1 << 8;
            }
            return Ok(true);
        }
        let start = self
            .hardware
            .write(physical, value as u32)
            .map_err(|reason| MemoryError::Device { address, reason })?;
        if let Some(index) = start {
            let channel = self.hardware.dma[index];
            let mode = (channel.chcr >> 2) & 3;
            let tag_id = (channel.chcr >> 28) & 7;
            // A stopped chain can be restarted with a partially sent terminal
            // payload. CHCR.TAG describes that outstanding packet.
            self.dma_end[index] = mode == 0
                || mode == 1
                    && channel.qwc != 0
                    && (tag_id == 7
                        || index != 5 && tag_id == 0
                        || channel.chcr & 0x8000_0080 == 0x8000_0080);
        }
        if self.hardware.dma_enabled() {
            let channels: Vec<_> = if let Some(channel) = start {
                vec![channel]
            } else if matches!(physical, 0x1000_e000 | 0x1000_f590) {
                (0..10)
                    .filter(|&i| self.hardware.dma[i].chcr & 0x100 != 0)
                    .collect()
            } else {
                Vec::new()
            };
            for channel in channels {
                // DMA commits per accepted qword. Rolling back registers here
                // would disagree with earlier FIFO/RAM effects on a later fault.
                self.dma_transfer(channel)?;
            }
        }
        Ok(true)
    }

    fn dma_transfer(&mut self, index: usize) -> Result<(), MemoryError> {
        let error = |reason| MemoryError::Device {
            address: 0x1000_0000,
            reason,
        };
        if index == 2 {
            return self.stream_dma(index, 64);
        }
        if index < 2 {
            return self.stream_dma(index, 64);
        }
        if index == 3 || index == 4 {
            return self.stream_dma(index, 64);
        }
        if index == 5 {
            return self.receive_sif_dma(64);
        }
        if index == 6 {
            return self.stream_dma(index, 64);
        }
        if !matches!(index, 8 | 9) {
            return Err(error("DMA channel transfer is not implemented yet"));
        }
        self.spr_dma(index)
    }

    /// The DMAC's reading of an address register: bit 31 selects the scratchpad.
    fn dma_address(address: u32) -> u32 {
        if address & 0x8000_0000 != 0 {
            SCRATCHPAD_BASE | (address & 0x3ff0)
        } else {
            address & 0x0fff_fff0
        }
    }

    /// Moves `qwc` quadwords between main memory at MADR and the scratchpad at SADR, fromSPR (8)
    /// out of the scratchpad and toSPR (9) into it, advancing both; SADR wraps at 16 KiB.
    fn spr_move(&mut self, index: usize, qwc: u32) -> Result<(), MemoryError> {
        for _ in 0..qwc {
            let channel = self.hardware.dma[index];
            let scratch = SCRATCHPAD_BASE | (channel.sadr & 0x3ff0);
            let main = Self::dma_address(channel.madr);
            if index == 8 {
                let data = self.read_u128(scratch)?;
                self.write_u128(main, data)?;
            } else {
                let data = self.read_u128(main)?;
                self.write_u128(scratch, data)?;
            }
            self.hardware.dma[index].madr = channel.madr.wrapping_add(16);
            self.hardware.dma[index].sadr = channel.sadr.wrapping_add(16) & 0x3fff;
        }
        Ok(())
    }

    /// The scratchpad channels, fromSPR (8) and toSPR (9), after ps2tek and PCSX2's SPR.cpp. They
    /// have no flow control, so a transfer finishes in one go: the whole chain, with its stall
    /// control and the MFIFO ring left out (STS and MFD are not looked at).
    /// - Normal: QWC quadwords between MADR and SADR.
    /// - Source chain (toSPR): the tag is read from TADR (bit 31 = scratchpad), the data it names is
    ///   written at SADR, with the tag itself first when TTE is set; the tag IDs are the same as
    ///   the GIF's.
    /// - Destination chain (fromSPR): the tag sits in the scratchpad at SADR, ahead of the data;
    ///   MADR and QWC come from it, and only CNTS (0), CNT (1) and END (7) exist.
    /// - Interleave: runs of TQWC quadwords, SQWC quadwords of main memory skipped between them
    ///   (SQWC register at 0x1000e020, SQWC in bits 0-7, TQWC in bits 16-23; zero TQWC is all).
    fn spr_dma(&mut self, index: usize) -> Result<(), MemoryError> {
        let error = |reason| MemoryError::Device {
            address: 0x1000_0000 | crate::hardware::DMA_BASES[index],
            reason,
        };
        let channel = self.hardware.dma[index];
        match (channel.chcr >> 2) & 3 {
            0 => {
                let main = channel.madr & 0x0fff_fff0;
                let len = channel.qwc as usize * 16;
                if channel.madr & 0x8000_0000 == 0 && len != 0 && ram_offset(main, len).is_none() {
                    return Err(MemoryError::Unmapped { address: main, len });
                }
                self.spr_move(index, channel.qwc)?;
            }
            1 => self.spr_chain(index)?,
            2 => {
                let sqwc = self.hardware.read(0x1000_e020).map_err(error)?;
                let (skip, run) = (sqwc & 0xff, (sqwc >> 16) & 0xff);
                let mut left = channel.qwc;
                let run = if run == 0 { left } else { run };
                while left != 0 {
                    let now = run.min(left);
                    self.spr_move(index, now)?;
                    left -= now;
                    let dma = &mut self.hardware.dma[index];
                    dma.madr = dma.madr.wrapping_add(skip * 16);
                }
            }
            _ => return Err(error("DMA transfer mode 3 is reserved")),
        }
        self.hardware.dma_complete(index);
        Ok(())
    }

    fn spr_chain(&mut self, index: usize) -> Result<(), MemoryError> {
        let error = |reason| MemoryError::Device {
            address: 0x1000_0000 | crate::hardware::DMA_BASES[index],
            reason,
        };
        let from = index == 8;
        // Tags a chain may run through before it is taken for a loop (the scratchpad holds 1024).
        let mut budget = 0x10000;
        // A chain started again with data left over from its last tag finishes that data first, and
        // stops after it if that tag said so.
        let channel = self.hardware.dma[index];
        if channel.qwc != 0 {
            let id = (channel.chcr >> 28) & 7;
            let last = id == 7 || !from && id == 0 || channel.chcr & 0x8000_0080 == 0x8000_0080;
            self.spr_move(index, channel.qwc)?;
            if last {
                return Ok(());
            }
        }
        loop {
            budget -= 1;
            if budget == 0 {
                return Err(error("scratchpad DMA chain does not end"));
            }
            let channel = self.hardware.dma[index];
            let quad = if from {
                self.read_u128(SCRATCHPAD_BASE | (channel.sadr & 0x3ff0))?
            } else {
                self.dma_read_quad(channel.tadr)?
            };
            let tag = quad as u64;
            let count = tag as u32 & 0xffff;
            let id = (tag >> 28) as u32 & 7;
            let target = (tag >> 32) as u32 & 0x8fff_fff0;
            let mut done = tag & (1 << 31) != 0 && channel.chcr & 0x80 != 0;
            let mut stack = (channel.chcr >> 4) & 3;
            if from {
                match id {
                    0 | 1 => {}
                    7 => done = true,
                    _ => return Err(error("fromSPR chain has no such tag ID")),
                }
                let dma = &mut self.hardware.dma[index];
                dma.sadr = (channel.sadr + 16) & 0x3fff;
                dma.madr = target;
            } else {
                let inline = channel.tadr.wrapping_add(16);
                let after = inline.wrapping_add(count * 16);
                let (data, next) = match id {
                    0 => {
                        done = true;
                        (target, inline)
                    }
                    3 | 4 => (target, inline),
                    1 => (inline, after),
                    7 => {
                        done = true;
                        (inline, after)
                    }
                    2 => (inline, target),
                    5 if stack < 2 => {
                        self.hardware.dma[index].asr[stack as usize] = after;
                        stack += 1;
                        (inline, target)
                    }
                    6 if stack > 0 => {
                        stack -= 1;
                        (inline, channel.asr[stack as usize])
                    }
                    6 => {
                        done = true;
                        (inline, after)
                    }
                    _ => return Err(error("scratchpad DMA call stack overflow")),
                };
                if channel.chcr & 0x40 != 0 {
                    let scratch = SCRATCHPAD_BASE | (self.hardware.dma[index].sadr & 0x3ff0);
                    self.write_u128(scratch, quad)?;
                    let dma = &mut self.hardware.dma[index];
                    dma.sadr = (dma.sadr + 16) & 0x3fff;
                }
                let dma = &mut self.hardware.dma[index];
                dma.madr = data;
                dma.tadr = next;
            }
            let dma = &mut self.hardware.dma[index];
            dma.chcr = (dma.chcr & !0xffff_0030) | (tag as u32 & 0xffff_0000) | (stack << 4);
            dma.qwc = count;
            self.spr_move(index, count)?;
            if done {
                return Ok(());
            }
        }
    }

    fn dma_read_quad(&self, address: u32) -> Result<u128, MemoryError> {
        self.read_u128(Self::dma_address(address))
    }

    fn vif_register(address: u32) -> Option<(usize, u32)> {
        if (0x1000_3800..0x1000_3a00).contains(&address) {
            Some((0, address - 0x1000_3800))
        } else if (0x1000_3c00..0x1000_3e00).contains(&address) {
            Some((1, address - 0x1000_3c00))
        } else {
            None
        }
    }

    fn process_vif(&mut self, index: usize) -> Result<(), MemoryError> {
        if index == 1 && self.vif[1].read_register(0).unwrap_or(0) & (1 << 23) != 0 {
            return Ok(());
        }
        for _ in 0..4096 {
            self.vif[index].set_gif_busy(
                self.gs.gif_busy(1),
                self.gs.gif_busy(2),
                self.gs.gif_busy(3),
                self.gs.gif_image(3),
            );
            let running = self.vu_busy(index);
            let effect = if index == 0 {
                self.vif[0].next(&mut self.vu0_data, &mut self.vu0_code, running)
            } else {
                self.vif[1].next(&mut self.vu1_data, &mut self.vu1_code, running)
            }
            .map_err(|error| MemoryError::Vif {
                unit: index as u8,
                error,
            })?;
            let Some(effect) = effect else { break };
            match effect {
                crate::vif::Effect::Gif(data) => {
                    self.gs
                        .push_gif_path(2, data)
                        .map_err(|error| MemoryError::Graphics {
                            address: 0x1000_5000,
                            error,
                        })?
                }
                crate::vif::Effect::Irq => self.hardware.intc_stat |= 1 << (4 + index),
                crate::vif::Effect::MaskPath3(mask) => {
                    self.hardware.vif_mask_path3 = mask;
                }
                crate::vif::Effect::StartMicro { address } => {
                    let top =
                        self.vif[index]
                            .read_register(0xe0)
                            .map_err(|error| MemoryError::Vif {
                                unit: index as u8,
                                error,
                            })?;
                    let itop =
                        self.vif[index]
                            .read_register(0xd0)
                            .map_err(|error| MemoryError::Vif {
                                unit: index as u8,
                                error,
                            })?;
                    self.vu[index].set_vif_pointers(top as u16, itop as u16);
                    let entry = address.unwrap_or(self.vu[index].pc());
                    self.vu[index]
                        .start_micro(entry)
                        .map_err(|error| MemoryError::Vector {
                            unit: index as u8,
                            error,
                        })?;
                }
            }
        }
        Ok(())
    }

    /// Bounded DMA quantum. A paused VIF/GIF or full input queue retains STR,
    /// MADR/QWC and chain state for the next scheduler tick.
    fn stream_dma(&mut self, index: usize, budget: u32) -> Result<(), MemoryError> {
        let error = |reason| MemoryError::Device {
            address: 0x1000_0000 | crate::hardware::DMA_BASES[index],
            reason,
        };
        if index == 2
            && (self.hardware.read(0x1000_3010).unwrap_or(0) & 1 != 0
                || self.hardware.vif_mask_path3
                || self.hardware.read(0x1000_3000).unwrap_or(0) & 8 != 0)
        {
            return Ok(());
        }
        let mode = (self.hardware.dma[index].chcr >> 2) & 3;
        if mode > 1 {
            return Err(error("stream interleave DMA is not implemented"));
        }
        let reverse = (index == 1 && self.hardware.dma[index].chcr & 1 == 0) || index == 3;
        // CHCR.DIR matters only to VIF1 and SIF2 (ps2tek); VIF0, GIF, IPU_TO and SIF1 go from
        // memory whatever it says, and games start them with it clear (Jak and Daxter's GIF DMA).
        if self.hardware.dma[index].chcr & 1 == 0 && !reverse && !matches!(index, 0 | 2 | 4 | 6) {
            return Err(error("reverse DMA is not implemented for this channel"));
        }
        if reverse && mode != 0 && index == 1 {
            return Err(error("reverse VIF1 DMA supports normal mode only"));
        }
        for _ in 0..budget {
            if index < 2 {
                self.process_vif(index)?;
                if self.vif[index].queued_bytes() + 16 > crate::vif::QUEUE_CAPACITY {
                    return Ok(());
                }
            }
            let channel = self.hardware.dma[index];
            if channel.qwc != 0 {
                if index == 6 && !self.sif.fifo[1].can_write(4) {
                    return Ok(());
                }
                if index == 6
                    && (self.hardware.dma_control >> 6) & 3 == 3
                    && (mode == 0 || (channel.chcr >> 28) & 7 == 4)
                    && u64::from(channel.madr) + 16
                        > u64::from(self.hardware.read(0x1000_e060).map_err(error)?)
                {
                    self.hardware.dma_stat |= 1 << 13;
                    return Ok(());
                }
                if reverse {
                    let target = if channel.madr & 0x8000_0000 != 0 {
                        SCRATCHPAD_BASE | (channel.madr & 0x3ff0)
                    } else {
                        channel.madr & 0x0fff_fff0
                    };
                    self.check_range(target, 16)?;
                    let data = if index == 3 {
                        if !self.ipu.can_pop_out_fifo() {
                            return Ok(());
                        }
                        self.ipu.pop_out_fifo(16)
                    } else {
                        self.bus_read_value(0x1000_5000, 16)?.unwrap()
                    };
                    self.write_u128(target, data)?;
                } else {
                    let data = self.dma_read_quad(channel.madr)?;
                    if index == 2 {
                        self.gs
                            .push_gif(data)
                            .map_err(|error| MemoryError::Graphics {
                                address: 0x1000_6000,
                                error,
                            })?;
                    } else if index == 6 {
                        self.sif.fifo[1]
                            .push_quad(data)
                            .map_err(|_| error("SIF1 FIFO full"))?;
                    } else if index == 4 {
                        if !self.ipu.can_push_in_fifo() {
                            return Ok(());
                        }
                        self.ipu.push_in_fifo(16, data);
                    } else {
                        self.vif[index]
                            .push_quad(data)
                            .map_err(|error| MemoryError::Vif {
                                unit: index as u8,
                                error,
                            })?;
                        self.process_vif(index)?;
                    }
                }
                self.hardware.dma[index].madr = channel.madr.wrapping_add(16);
                self.hardware.dma[index].qwc -= 1;
                if self.hardware.dma[index].qwc == 0 && (mode == 0 || self.dma_end[index]) {
                    self.hardware.dma_complete(index);
                    return Ok(());
                }
                continue;
            }
            if mode == 0 || self.dma_end[index] {
                self.hardware.dma_complete(index);
                return Ok(());
            }
            let quad = self.dma_read_quad(channel.tadr)?;
            // SIF1 forwards two tag-data words before its first payload QW.
            // The stream remains word-oriented; the IOP consumes its own tags.
            if index == 6 && channel.chcr & 0x40 != 0 && !self.sif.fifo[1].can_write(2) {
                return Ok(());
            }
            if index == 6 && (quad as u32 >> 26) & 3 != 0 {
                return Err(error(
                    "SIF1 tag priority-control effects are not implemented",
                ));
            }
            let tag = quad as u64;
            if self.dma_tags.len() == DMA_TAG_HISTORY {
                self.dma_tags.pop_front();
            }
            self.dma_tags.push_back((index as u8, channel.tadr, tag));
            let count = tag as u32 & 0xffff;
            let id = (tag >> 28) as u32 & 7;
            let target = (tag >> 32) as u32 & 0x8fff_fff0;
            let inline = channel.tadr.wrapping_add(16);
            let after = inline.wrapping_add(count * 16);
            let mut stack = (channel.chcr >> 4) & 3;
            let mut done = id == 0 || id == 7 || tag & (1 << 31) != 0 && channel.chcr & 0x80 != 0;
            let (data, next) = match id {
                0 | 3 => (target, inline),
                1 | 7 => (inline, after),
                2 => (inline, target),
                4 if index == 6 || self.hardware.dma_control & 0xc0 == 0 => (target, inline),
                5 if stack < 2 => {
                    self.hardware.dma[index].asr[stack as usize] = after;
                    stack += 1;
                    (inline, target)
                }
                6 => {
                    if stack == 0 {
                        done = true;
                        (inline, after)
                    } else {
                        stack -= 1;
                        (inline, channel.asr[stack as usize])
                    }
                }
                _ => return Err(error("unsupported DMA stall or chain stack state")),
            };
            if index < 2 && channel.chcr & 0x40 != 0 {
                self.vif[index]
                    .push_word((quad >> 64) as u32)
                    .map_err(|error| MemoryError::Vif {
                        unit: index as u8,
                        error,
                    })?;
                self.vif[index]
                    .push_word((quad >> 96) as u32)
                    .map_err(|error| MemoryError::Vif {
                        unit: index as u8,
                        error,
                    })?;
                self.process_vif(index)?;
            } else if index == 6 && channel.chcr & 0x40 != 0 {
                self.sif.fifo[1]
                    .write(&[(quad >> 64) as u32, (quad >> 96) as u32])
                    .map_err(|_| error("SIF1 tag-data FIFO full"))?;
            }
            // GIF/PATH3 receives payload QWs only, even with TTE. Keep the
            // decoded DMAtag outside the ordinary GIF packet parser. This is
            // the functional data contract used independently by PCSX2
            // Gif.cpp and DobieStation process_GIF; precise tag-marked FIFO
            // timing/bookkeeping still needs a physical-console capture.
            let active = &mut self.hardware.dma[index];
            active.chcr = (active.chcr & !0xffff_0030) | (tag as u32 & 0xffff_0000) | (stack << 4);
            active.madr = data;
            active.tadr = next;
            active.qwc = count;
            self.dma_end[index] = done;
        }
        Ok(())
    }
}

macro_rules! accessors {
    ($(($ty:ty, $read:ident, $write:ident, $bus:ident)),* $(,)?) => {$(
        impl Memory {
            pub fn $read(&self, address: u32) -> Result<$ty, MemoryError> {
                Self::aligned(address, size_of::<$ty>() as u8)?;
                if let Some(at) = ram_offset(address, size_of::<$ty>()) {
                    return Ok(<$ty>::from_le_bytes(*self.ram[at..].first_chunk().unwrap()));
                }
                if let Some(value) = self.device_read(address, size_of::<$ty>())? { return Ok(value as $ty); }
                Ok(<$ty>::from_le_bytes(self.read(address, size_of::<$ty>())?.try_into().unwrap()))
            }

            pub fn $write(&mut self, address: u32, value: $ty) -> Result<(), MemoryError> {
                Self::aligned(address, size_of::<$ty>() as u8)?;
                if let Some(at) = ram_offset(address, size_of::<$ty>()) {
                    *self.ram_at(at) = value.to_le_bytes();
                    return Ok(());
                }
                if self.device_write(address, size_of::<$ty>(), value as u128)? { return Ok(()); }
                self.load(address, &value.to_le_bytes())
            }

            pub fn $bus(&mut self, address: u32) -> Result<$ty, MemoryError> {
                Self::aligned(address, size_of::<$ty>() as u8)?;
                if Hardware::physical(address).is_some()
                    && let Some(value) = self.bus_read_value(address, size_of::<$ty>())? {
                    return Ok(value as $ty);
                }
                self.$read(address)
            }
        }
    )*};
}

accessors! {
    (u16, read_u16, write_u16, bus_read_u16),
    (u32, read_u32, write_u32, bus_read_u32),
    (u64, read_u64, write_u64, bus_read_u64),
    (u128, read_u128, write_u128, bus_read_u128),
}
