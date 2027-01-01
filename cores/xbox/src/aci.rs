//! The MCPX AC'97 controller (ACI) at 0xfec00000: an Intel ICH-compatible
//! AC'97 controller (xemu maps QEMU's ac97 at the same offsets).
//!
//! - 0x000..0x100, the codec's mixer registers (NAM), 16 bits each. The ones
//!   with a value the AC'97 2.3 specification defines at reset read it; any
//!   register written reads what was written; others stop. Register 0x26's
//!   low four bits are the codec's ready flags, set once it is out of reset.
//! - 0x100..0x180, the bus master registers (NABM): DMA boxes for PCM in
//!   (0x00), PCM out (0x10), microphone (0x20) and the MCPX's S/PDIF out
//!   (0x70), each with BDBAR, CIV, LVI, SR, PICB, PIV and CR; GLOB_CNT 0x2c,
//!   GLOB_STA 0x30, CAS 0x34, and the MCPX's S/PDIF control word at 0x7c.
//!
//! The codec is ready as soon as GLOB_CNT's cold reset is released. A
//! running box consumes its buffer descriptors at 48 kHz of virtual time
//! (two 16-bit samples per frame): PICB counts down, a descriptor ends with
//! BCIS when its IOC flag asks, the last valid one halts the box with LVBCI,
//! CELV and DCH, and the enabled status bits raise the controller's
//! interrupt. The output boxes' samples are kept for the host. Capture boxes
//! never start (the Xbox has no input).

use std::collections::BTreeMap;

pub const MMIO_BASE: u32 = 0xfec0_0000;
pub const MMIO_SIZE: u32 = 0x1000;

/// Box offsets in the bus master block.
pub const PCM_IN: u32 = 0x00;
pub const PCM_OUT: u32 = 0x10;
pub const MIC_IN: u32 = 0x20;
pub const SPDIF_OUT: u32 = 0x70;
const BOXES: [u32; 4] = [PCM_IN, PCM_OUT, MIC_IN, SPDIF_OUT];

const GLOB_CNT: u32 = 0x2c;
const GLOB_STA: u32 = 0x30;
const CAS: u32 = 0x34;
/// GLOB_CNT: cold reset released (active low reset), warm reset, shut down.
const COLD_RESET_OFF: u32 = 1 << 1;
/// GLOB_STA: primary codec ready (the boxes' interrupt summaries are bits
/// 4..7).
const PRIMARY_READY: u32 = 1 << 8;

const SR_DCH: u8 = 1 << 0;
const SR_CELV: u8 = 1 << 1;
const SR_LVBCI: u8 = 1 << 2;
const SR_BCIS: u8 = 1 << 3;
const SR_FIFOE: u8 = 1 << 4;
const CR_RPBM: u8 = 1 << 0;
const CR_RR: u8 = 1 << 1;
const CR_LVBIE: u8 = 1 << 2;
const CR_FEIE: u8 = 1 << 3;
const CR_IOCE: u8 = 1 << 4;
const BD_IOC: u32 = 1 << 31;

const SAMPLE_RATE: u64 = 48_000;
/// At most this many output samples are kept for the host.
const KEPT_SAMPLES: usize = 48_000 * 2 * 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Register { offset: u32, size: u32, write: bool },
    Ram { address: u32 },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Register {
                offset,
                size,
                write,
            } => write!(
                f,
                "AC'97 register {:#010x} {}-bit {} is not implemented",
                MMIO_BASE + offset,
                size * 8,
                if *write { "write" } else { "read" }
            ),
            Self::Ram { address } => write!(f, "AC'97 DMA at {address:#010x} outside physical RAM"),
        }
    }
}

impl std::error::Error for Error {}

/// Physical RAM as the controller's DMA reads it.
pub trait Ram {
    fn read32(&mut self, address: u32) -> Result<u32, Error>;
    fn read16(&mut self, address: u32) -> Result<u16, Error>;
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct DmaBox {
    pub bdbar: u32,
    pub civ: u8,
    pub lvi: u8,
    pub sr: u8,
    pub picb: u16,
    pub piv: u8,
    pub cr: u8,
    /// The current descriptor's buffer address and control/length word,
    /// once fetched.
    descriptor: Option<(u32, u32)>,
    /// Samples consumed from the current descriptor.
    consumed: u32,
    /// Virtual time (100 ns) up to which the box has run.
    run_until: u64,
    /// Fraction of a frame carried between advances, in frames * 1e7.
    carry: u64,
}

impl DmaBox {
    fn new() -> Self {
        Self {
            sr: SR_DCH,
            ..Self::default()
        }
    }

    fn interrupting(&self) -> bool {
        (self.sr & SR_BCIS != 0 && self.cr & CR_IOCE != 0)
            || (self.sr & SR_LVBCI != 0 && self.cr & CR_LVBIE != 0)
            || (self.sr & SR_FIFOE != 0 && self.cr & CR_FEIE != 0)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Aci {
    codec: BTreeMap<u32, u16>,
    glob_cnt: u32,
    /// Write-one-to-clear status bits (GPI and resume interrupts).
    glob_sta: u32,
    /// The MCPX's S/PDIF control word after the S/PDIF box (NABM 0x7c):
    /// kept as written, nothing encodes S/PDIF channel status yet.
    pub spdif_control: u32,
    boxes: [DmaBox; BOXES.len()],
    irq: bool,
    now_100ns: u64,
    /// PCM out and S/PDIF samples the boxes have played, interleaved
    /// left/right, for the host.
    pub played: BTreeMap<u32, Vec<i16>>,
    /// The first writes to a box's registers, for looking at what a driver programs:
    /// (virtual time in 100 ns, offset, size, value).
    pub box_writes: Vec<(u64, u32, u32, u32)>,
}

impl Default for Aci {
    fn default() -> Self {
        Self {
            codec: BTreeMap::new(),
            glob_cnt: 0,
            glob_sta: 0,
            spdif_control: 0,
            boxes: BOXES.map(|_| DmaBox::new()),
            irq: false,
            now_100ns: 0,
            played: BTreeMap::new(),
            box_writes: Vec::new(),
        }
    }
}

/// The AC'97 2.3 reset values of the mixer registers a driver reads.
fn codec_reset(register: u32) -> Option<u16> {
    Some(match register {
        // Master, headphone (aux out), mono out: muted, 0 dB.
        0x02 | 0x04 => 0x8000,
        0x06 => 0x8000,
        // PC beep, phone, mic; line in, CD, video, aux, PCM out.
        0x0a => 0x0000,
        0x0c | 0x0e => 0x8008,
        0x10 | 0x12 | 0x14 | 0x16 | 0x18 => 0x8808,
        // Record select, record gain.
        0x1a => 0x0000,
        0x1c => 0x8000,
        // General purpose, 3D control.
        0x20 | 0x22 => 0x0000,
        // Extended audio status/control; the DAC/ADC rates at 48 kHz.
        0x2a => 0x0000,
        0x2c | 0x2e | 0x30 | 0x32 => 0xbb80,
        _ => return None,
    })
}

impl Aci {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn contains_address(address: u32) -> bool {
        (MMIO_BASE..MMIO_BASE + MMIO_SIZE).contains(&address)
    }

    pub fn codec_ready(&self) -> bool {
        self.glob_cnt & COLD_RESET_OFF != 0
    }

    fn box_index(offset: u32) -> Option<usize> {
        BOXES.iter().position(|&at| at == offset)
    }

    pub fn dma_box(&self, offset: u32) -> Option<&DmaBox> {
        Self::box_index(offset).map(|i| &self.boxes[i])
    }

    /// Polled before every CPU step. Only bus writes and DMA progress can
    /// change the line, including partial progress before a DMA error.
    #[inline]
    pub fn irq(&self) -> bool {
        self.irq
    }

    fn update_irq(&mut self) {
        self.irq = self.boxes.iter().any(DmaBox::interrupting);
    }

    fn glob_status(&self) -> u32 {
        let mut status = self.glob_sta;
        if self.codec_ready() {
            status |= PRIMARY_READY;
        }
        // The MCPX reports its S/PDIF box in bit 4 (DirectSound's interrupt
        // routine looks for it there).
        for (at, bit) in [(SPDIF_OUT, 4), (PCM_IN, 5), (PCM_OUT, 6), (MIC_IN, 7)] {
            if self.dma_box(at).unwrap().interrupting() {
                status |= 1 << bit;
            }
        }
        status
    }

    fn codec_read(&self, register: u32) -> Option<u16> {
        match register {
            // Powerdown control/status: ready flags for the analog mixer,
            // DAC, ADC and reference once the codec runs.
            0x26 => {
                let control = self.codec.get(&0x26).copied().unwrap_or(0) & 0xff00;
                Some(control | if self.codec_ready() { 0x000f } else { 0 })
            }
            register => self
                .codec
                .get(&register)
                .copied()
                .or_else(|| codec_reset(register)),
        }
    }

    /// The box and the register offset within it.
    fn box_register(offset: u32) -> Option<(u32, u32)> {
        let nabm = offset.checked_sub(0x100)?;
        let base = nabm & !0xf;
        (BOXES.contains(&base) && nabm & 0xf <= 0xb).then_some((base, nabm & 0xf))
    }

    pub fn read(&self, address: u32, size: u32) -> Result<u32, Error> {
        let offset = address - MMIO_BASE;
        let error = Error::Register {
            offset,
            size,
            write: false,
        };
        if offset < 0x100 {
            if size != 2 || !offset.is_multiple_of(2) {
                return Err(error);
            }
            return self.codec_read(offset).map(u32::from).ok_or(error);
        }
        match (offset - 0x100, size) {
            (GLOB_CNT, 4) => return Ok(self.glob_cnt),
            (GLOB_STA, 4) => return Ok(self.glob_status()),
            (0x7c, 4) => return Ok(self.spdif_control),
            // No codec access is ever in flight: the semaphore is free.
            (CAS, 1 | 4) => return Ok(0),
            _ => {}
        }
        let (base, register) = Self::box_register(offset).ok_or(error.clone())?;
        let dma = self.dma_box(base).unwrap();
        Ok(match (register, size) {
            (0x0, 4) => dma.bdbar,
            (0x4, 1) => u32::from(dma.civ),
            (0x5, 1) => u32::from(dma.lvi),
            (0x6, 1 | 2) => u32::from(dma.sr),
            (0x8, 2) => u32::from(dma.picb),
            (0xa, 1) => u32::from(dma.piv),
            (0xb, 1) => u32::from(dma.cr),
            // CIV, LVI, SR as one DWORD; PICB, PIV, CR as another.
            (0x4, 4) => u32::from(dma.civ) | u32::from(dma.lvi) << 8 | u32::from(dma.sr) << 16,
            (0x8, 4) => u32::from(dma.picb) | u32::from(dma.piv) << 16 | u32::from(dma.cr) << 24,
            _ => return Err(error),
        })
    }

    pub fn write(
        &mut self,
        address: u32,
        size: u32,
        value: u32,
        ram: &mut dyn Ram,
    ) -> Result<(), Error> {
        let offset = address - MMIO_BASE;
        let error = Error::Register {
            offset,
            size,
            write: true,
        };
        if offset < 0x100 {
            if size != 2 || !offset.is_multiple_of(2) {
                return Err(error);
            }
            match offset {
                // A write to the reset register resets the mixer.
                0x00 => self.codec.clear(),
                0x26 => {
                    self.codec.insert(0x26, value as u16 & 0xff00);
                }
                register => {
                    self.codec.insert(register, value as u16);
                }
            }
            return Ok(());
        }
        match (offset - 0x100, size) {
            (GLOB_CNT, 4) => {
                if value & COLD_RESET_OFF == 0 {
                    // Cold reset: the codec's registers return to reset.
                    self.codec.clear();
                }
                self.glob_cnt = value & 0x3f;
                return Ok(());
            }
            (GLOB_STA, 4) => {
                self.glob_sta &= !value;
                return Ok(());
            }
            (0x7c, 4) => {
                self.spdif_control = value;
                return Ok(());
            }
            _ => {}
        }
        let (base, register) = Self::box_register(offset).ok_or(error.clone())?;
        let result = self.write_box(base, register, size, value, ram, error);
        self.update_irq();
        result
    }

    fn write_box(
        &mut self,
        base: u32,
        register: u32,
        size: u32,
        value: u32,
        ram: &mut dyn Ram,
        error: Error,
    ) -> Result<(), Error> {
        self.advance_box(base, ram)?;
        let offset = 0x100 + base + register;
        let now = self.now_100ns;
        if self.box_writes.len() < 256 {
            self.box_writes.push((now, offset, size, value));
        }
        let dma = &mut self.boxes[Self::box_index(base).expect("a box")];
        match (register, size) {
            (0x0, 4) => dma.bdbar = value & !7,
            // CIV, PICB and PIV are read-only: writes have no effect (ICH).
            (0x4, 1) | (0x8, 2) | (0xa, 1) => {}
            (0x5, 1) => {
                dma.lvi = value as u8 & 0x1f;
                // A halted, running box goes on once a new last valid
                // descriptor is given.
                if dma.cr & CR_RPBM != 0 && dma.sr & SR_DCH != 0 {
                    dma.sr &= !(SR_DCH | SR_CELV);
                    dma.civ = dma.piv;
                    dma.piv = (dma.piv + 1) % 32;
                    dma.descriptor = None;
                    dma.run_until = now;
                }
            }
            (0x6, 1 | 2) => dma.sr &= !(value as u8 & (SR_LVBCI | SR_BCIS | SR_FIFOE)),
            (0xb, 1) => {
                if value as u8 & CR_RR != 0 {
                    *dma = DmaBox::new();
                    return Ok(());
                }
                let starting = dma.cr & CR_RPBM == 0 && value as u8 & CR_RPBM != 0;
                dma.cr = value as u8 & (CR_RPBM | CR_LVBIE | CR_FEIE | CR_IOCE);
                if dma.cr & CR_RPBM == 0 {
                    dma.sr |= SR_DCH;
                } else if starting {
                    if matches!(base, PCM_IN | MIC_IN) {
                        // Nothing feeds the capture boxes.
                        return Err(error);
                    }
                    // The prefetched descriptor becomes the current one.
                    dma.civ = dma.piv;
                    dma.piv = (dma.piv + 1) % 32;
                    dma.descriptor = None;
                    dma.sr &= !SR_DCH;
                    dma.run_until = now;
                }
            }
            _ => return Err(error),
        }
        Ok(())
    }

    /// The virtual time at which a running output box next finishes a
    /// descriptor (or, before it has fetched one, plays its first sample):
    /// the next moment its status can change.
    pub fn next_event(&self) -> Option<u64> {
        [PCM_OUT, SPDIF_OUT]
            .iter()
            .filter_map(|base| {
                let dma = self.dma_box(*base).unwrap();
                if dma.cr & CR_RPBM == 0 || dma.sr & SR_DCH != 0 {
                    return None;
                }
                let frames = match dma.descriptor {
                    Some((_, control)) => {
                        u64::from((control & 0xffff).saturating_sub(dma.consumed).div_ceil(2))
                            .max(1)
                    }
                    None => 1,
                };
                // The first t with (t * 48000 + carry) / 1e7 >= frames.
                let needed = (frames * 10_000_000).saturating_sub(dma.carry);
                Some(dma.run_until + needed.div_ceil(SAMPLE_RATE))
            })
            .min()
    }

    /// Runs the boxes up to virtual time `now_100ns`.
    pub fn advance(&mut self, now_100ns: u64, ram: &mut dyn Ram) -> Result<(), Error> {
        self.now_100ns = self.now_100ns.max(now_100ns);
        let result = [PCM_OUT, SPDIF_OUT]
            .into_iter()
            .try_for_each(|base| self.advance_box(base, ram));
        self.update_irq();
        result
    }

    fn advance_box(&mut self, base: u32, ram: &mut dyn Ram) -> Result<(), Error> {
        let now = self.now_100ns;
        let dma = &mut self.boxes[Self::box_index(base).expect("a box")];
        if dma.cr & CR_RPBM == 0 || dma.sr & SR_DCH != 0 || now <= dma.run_until {
            if dma.sr & SR_DCH != 0 {
                dma.run_until = now;
            }
            return Ok(());
        }
        let total = (now - dma.run_until) * SAMPLE_RATE + dma.carry;
        // Two 16-bit samples (left, right) per frame.
        let mut samples = total / 10_000_000 * 2;
        dma.carry = total % 10_000_000;
        dma.run_until = now;
        let played = self.played.entry(base).or_default();
        while samples > 0 && dma.sr & SR_DCH == 0 {
            let (address, control) = match dma.descriptor {
                Some(descriptor) => descriptor,
                None => {
                    let at = dma.bdbar + u32::from(dma.civ) * 8;
                    let descriptor = (ram.read32(at)? & !1, ram.read32(at + 4)?);
                    dma.descriptor = Some(descriptor);
                    dma.consumed = 0;
                    descriptor
                }
            };
            let length = control & 0xffff;
            let take = u64::from(length.saturating_sub(dma.consumed)).min(samples) as u32;
            for sample in 0..take {
                let word = ram.read16(address + (dma.consumed + sample) * 2)?;
                if played.len() < KEPT_SAMPLES {
                    played.push(word as i16);
                }
            }
            dma.consumed += take;
            samples -= u64::from(take);
            dma.picb = length.saturating_sub(dma.consumed) as u16;
            if dma.consumed >= length {
                dma.sr &= !SR_CELV;
                if control & BD_IOC != 0 {
                    dma.sr |= SR_BCIS;
                }
                if dma.civ == dma.lvi {
                    dma.sr |= SR_LVBCI | SR_DCH | SR_CELV;
                } else {
                    dma.civ = dma.piv;
                    dma.piv = (dma.piv + 1) % 32;
                    dma.descriptor = None;
                }
            }
        }
        Ok(())
    }
}
