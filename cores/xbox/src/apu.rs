//! The MCPX audio processing unit (APU) at 0xfe800000, as DirectSound programs
//! it. Register names and layout: xemu's hw/xbox/mcpx/apu (apu_regs.h, apu.c,
//! vp/vp.c, dsp/gp_ep.c).
//!
//! - 0x00000..0x20000: the front end (FE), setup engine (SE) and the DSPs'
//!   FIFO registers. The registers listed here store what is written (reset
//!   0, as on the hardware); ISTS is write-one-to-clear and XGSCNT, the global
//!   sample counter, counts 48 kHz samples of virtual time while SECTL's
//!   XCNTMODE runs it, from the value last written. FEMEMDATA writes its value to RAM at FEMEMADDR.
//! - 0x20000..0x30000: the voice processor's PIO (class NV1BA0). Methods run
//!   as they are written, so the FIFO is always empty and PIO_FREE reads its
//!   whole capacity (0x80, as xemu). The voice state methods write the voice
//!   structures in RAM at VPVADDR (0x80 bytes each), the scatter-gather and
//!   SSL methods their tables; VOICE_ON links a voice into its list and
//!   starts its envelopes. The voice processor feeds the GP mix buffers every
//!   32 samples and signals buffer and stream completions.
//! - 0x30000..0x40000 and 0x50000..0x60000: the global (GP) and encode (EP)
//!   DSP56300s: their X, Y and P memories (24-bit words, one per 32-bit
//!   access), GP's mix buffers, their peripheral words and reset registers.
//!   Leaving reset, a DSP's boot ROM copies the first 0x800 words of its
//!   scratch memory into P memory. A partial DSP56300 interpreter executes
//!   32-sample GP frames and 256-sample EP frames, with DMA after each
//!   instruction, stopping on unsupported operations or peripheral accesses.
//!
//! Anything else stops the run with its address.

use crate::{apu_dsp, dsp56300};
use std::collections::BTreeMap;

pub const MMIO_BASE: u32 = 0xfe80_0000;
pub const MMIO_SIZE: u32 = 0x8_0000;

mod voice;

pub mod reg {
    pub const ISTS: u32 = 0x1000;
    pub const IEN: u32 = 0x1004;
    pub const FECTL: u32 = 0x1100;
    pub const FECV: u32 = 0x1110;
    pub const FEAV: u32 = 0x1118;
    pub const FENADDR: u32 = 0x115c;
    pub const FEDECMETH: u32 = 0x1300;
    pub const FEDECPARAM: u32 = 0x1304;
    pub const FEMEMADDR: u32 = 0x1324;
    pub const FEMEMDATA: u32 = 0x1334;
    pub const SECTL: u32 = 0x2000;
    pub const XGSCNT: u32 = 0x200c;
    pub const VPVADDR: u32 = 0x202c;
    pub const VPSGEADDR: u32 = 0x2030;
    pub const VPSSLADDR: u32 = 0x2034;
}

/// ISTS: the global interrupt status, set while an enabled source is.
const GINTSTS: u32 = 1;
const XCNTMODE: u32 = 0x18;
const VP: u32 = 0x2_0000;
const GP: u32 = 0x3_0000;
const EP: u32 = 0x5_0000;
/// The PIO FIFO's capacity, which PIO_FREE reports while it is empty.
const PIO_CAPACITY: u32 = 0x80;
const VOICE_SIZE: u32 = 0x80;
const SAMPLE_RATE: u64 = 48_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Register {
        address: u32,
        write: bool,
    },
    Method {
        method: u32,
        parameter: u32,
    },
    Ram {
        address: u32,
    },
    Unaligned {
        address: u32,
    },
    Voice {
        handle: u32,
        reason: &'static str,
    },
    Dsp {
        encode: bool,
        error: dsp56300::Error,
    },
    DspBudget {
        encode: bool,
        pc: u32,
    },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Register { address, write } => write!(
                f,
                "APU register {address:#010x} {} is not implemented",
                if *write { "write" } else { "read" }
            ),
            Self::Method { method, parameter } => {
                write!(
                    f,
                    "APU voice processor method {method:#06x} ({parameter:#010x}) is not implemented"
                )
            }
            Self::Ram { address } => {
                write!(f, "APU RAM access at {address:#010x} outside physical RAM")
            }
            Self::Unaligned { address } => {
                write!(f, "APU access at {address:#010x} is not an aligned DWORD")
            }
            Self::Voice { handle, reason } => write!(f, "APU voice {handle:#x}: {reason}"),
            Self::Dsp { encode, error } => {
                write!(f, "APU {}: {error}", if *encode { "EP" } else { "GP" })
            }
            Self::DspBudget { encode, pc } => write!(
                f,
                "APU {} did not yield in 100000 instructions at P:${pc:06x}",
                if *encode { "EP" } else { "GP" }
            ),
        }
    }
}

impl std::error::Error for Error {}

/// Physical RAM as the APU's bus master sees it.
pub trait Ram {
    fn read32(&mut self, address: u32) -> Result<u32, Error>;
    fn write32(&mut self, address: u32, value: u32) -> Result<(), Error>;
}

/// One DSP56300's memories and control words.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Dsp {
    pub x: Vec<u32>,
    pub y: Vec<u32>,
    pub p: Vec<u32>,
    /// Peripheral words 0xff00..0xfff8 and the reset register at 0xfffc.
    regs: BTreeMap<u32, u32>,
    /// Both reset bits (RST, DSPRST) have been set: the DSP would run.
    pub started: bool,
    /// The boot ROM has loaded the program from scratch memory.
    pub booted: bool,
    pub cpu: dsp56300::Cpu,
    pub io: apu_dsp::DspIo,
}

impl Dsp {
    fn new(x: usize, y: usize) -> Self {
        Self {
            x: vec![0; x],
            y: vec![0; y],
            p: vec![0; 0x1000],
            regs: BTreeMap::new(),
            started: false,
            booted: false,
            cpu: dsp56300::Cpu::mcpx(),
            io: apu_dsp::DspIo::new(),
        }
    }

    pub fn reset_register(&self) -> u32 {
        self.regs.get(&0xfffc).copied().unwrap_or(0)
    }

    fn run_frame(
        &mut self,
        windows: &mut apu_dsp::Windows<'_>,
        ram: &mut dyn Ram,
        encode: bool,
    ) -> Result<(), Error> {
        self.io.interrupts |= apu_dsp::INTERRUPT_START_FRAME;
        self.io.halt_requested = false;
        for _ in 0..100_000 {
            let mut memories = dsp56300::Memories {
                x: &mut self.x,
                y: &mut self.y,
                p: &mut self.p,
                mapping: if encode {
                    dsp56300::Mapping::Linear
                } else {
                    dsp56300::Mapping::McpxGp
                },
            };
            let step = self
                .cpu
                .step(&mut memories, &mut DspBus(&mut self.io))
                .map_err(|error| Error::Dsp { encode, error })?;
            apu_dsp::run(
                &mut self.io,
                &mut apu_dsp::Memories {
                    x: &mut self.x,
                    y: &mut self.y,
                    p: &mut self.p,
                    mapping: if encode {
                        dsp56300::Mapping::Linear
                    } else {
                        dsp56300::Mapping::McpxGp
                    },
                },
                windows,
                ram,
            )?;
            if self.io.halt_requested {
                return Ok(());
            }
            if step != dsp56300::Step::Running {
                return Err(Error::Dsp {
                    encode,
                    error: dsp56300::Error::Unimplemented {
                        pc: self.cpu.pc,
                        opcode: 0,
                        what: "DSP WAIT, STOP or DEBUG wake-up",
                    },
                });
            }
        }
        Err(Error::DspBudget {
            encode,
            pc: self.cpu.pc,
        })
    }
}

struct DspBus<'a>(&'a mut apu_dsp::DspIo);

impl dsp56300::Peripherals for DspBus<'_> {
    fn read(
        &mut self,
        space: dsp56300::Space,
        address: u32,
    ) -> Result<u32, dsp56300::PeripheralError> {
        if space != dsp56300::Space::X {
            return Err(dsp56300::PeripheralError::Unmapped);
        }
        self.0
            .read(address)
            .map_err(|e| dsp56300::PeripheralError::Failed(e.to_string()))
    }
    fn write(
        &mut self,
        space: dsp56300::Space,
        address: u32,
        value: u32,
    ) -> Result<(), dsp56300::PeripheralError> {
        if space != dsp56300::Space::X {
            return Err(dsp56300::PeripheralError::Unmapped);
        }
        self.0
            .write(address, value)
            .map_err(|e| dsp56300::PeripheralError::Failed(e.to_string()))
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Apu {
    // INTA is sampled every x86 instruction. Keep its two registers out
    // of the sparse MMIO map. The global status bit is derived on read.
    interrupt_status: u32,
    interrupt_enable: u32,
    regs: BTreeMap<u32, u32>,
    now_100ns: u64,
    /// Samples XGSCNT had when it was last stopped, and since when it runs.
    counted: u32,
    counting_since: Option<u64>,
    pub gp: Dsp,
    pub ep: Dsp,
    inbuf_sge: u32,
    outbuf_sge: u32,
    /// The four output buffers' address and length (SET_OUTBUF_BA/LEN).
    pub outbufs: [(u32, u32); 4],
    ssl_base_page: u32,
    hrtf_entry: u32,
    hrir: BTreeMap<(u32, u32), u32>,
    /// SET_SUBMIX_HEADROOM: one per mix bin.
    headroom: [u32; 32],
    hrtf_headroom: u32,
    hrtf_submixes: u32,
    /// Global configuration methods whose meaning no source documents
    /// (xemu ignores them), kept as written.
    pub latched: BTreeMap<u32, u32>,
    voices: BTreeMap<u32, voice::Voice>,
    /// Voice handles between VOICE_ON and completion or VOICE_OFF.
    pub active_voices: std::collections::BTreeSet<u32>,
    /// Methods the voice processor has run.
    pub methods: u64,
    /// The last 32-sample frame reached by virtual time. This is independent
    /// of writes to the software-visible sample counter.
    frames_seen: u64,
    pub dsp_frames: [u64; 2],
}

impl Default for Apu {
    fn default() -> Self {
        Self {
            interrupt_status: 0,
            interrupt_enable: 0,
            regs: BTreeMap::new(),
            now_100ns: 0,
            counted: 0,
            counting_since: None,
            // GP: 0x1000 X words plus the mix buffers at X 0x1400..0x1800;
            // 0x800 Y words. EP: 0xc00 X words, 0x100 Y words.
            gp: Dsp::new(0x1800, 0x800),
            ep: Dsp::new(0xc00, 0x100),
            inbuf_sge: 0,
            outbuf_sge: 0,
            outbufs: [(0, 0); 4],
            ssl_base_page: 0,
            hrtf_entry: 0,
            hrir: BTreeMap::new(),
            headroom: [0; 32],
            hrtf_headroom: 0,
            hrtf_submixes: 0,
            latched: BTreeMap::new(),
            voices: BTreeMap::new(),
            active_voices: std::collections::BTreeSet::new(),
            methods: 0,
            frames_seen: 0,
            dsp_frames: [0; 2],
        }
    }
}

/// The registers below 0x20000 that store what is written.
fn stored(offset: u32) -> bool {
    matches!(offset,
        // FE: control, current/antecedent voice, limits, the notifier
        // address and the rest of its block; the decoded method.
        0x1100..=0x115c | 0x1300 | 0x1304 | 0x1324 |
        // FE trap forcing.
        0x1500..=0x1510 |
        // SE: control, voice, SGE and SSL addresses, the voice lists, the
        // DSPs' scratch and FIFO tables and their limits.
        0x2000..=0x20e0 |
        // The GP's and EP's FIFO base, end and current registers.
        0x3000..=0x307c | 0x4000..=0x407c)
        && offset.is_multiple_of(4)
        && offset != reg::XGSCNT
}

impl Apu {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn contains_address(address: u32) -> bool {
        (MMIO_BASE..MMIO_BASE + MMIO_SIZE).contains(&address)
    }

    fn get(&self, offset: u32) -> u32 {
        self.regs.get(&offset).copied().unwrap_or(0)
    }

    pub fn set_time(&mut self, now_100ns: u64) {
        self.now_100ns = now_100ns;
    }

    fn running(&self) -> bool {
        self.counting_since.is_some()
            && self.get(reg::FECTL) & 0xe0 == 0
            && (self.gp.started || self.ep.started || !self.voices.is_empty())
    }

    /// The next audio frame, including while every x86 thread is waiting.
    pub fn next_event(&self) -> Option<u64> {
        self.running()
            .then(|| ((self.frames_seen + 1) * 32 * 10_000_000).div_ceil(SAMPLE_RATE))
    }

    /// Runs the DSPs in frames of 32 samples at 48 kHz (the EP every eight
    /// frames). The voice processor populates the mix buffers before GP.
    pub fn advance(&mut self, now_100ns: u64, ram: &mut dyn Ram) -> Result<(), Error> {
        self.set_time(now_100ns);
        let reached = now_100ns / 10_000_000 * (SAMPLE_RATE / 32)
            + now_100ns % 10_000_000 * SAMPLE_RATE / (32 * 10_000_000);
        if !self.running() {
            self.frames_seen = reached;
            return Ok(());
        }
        while self.frames_seen < reached {
            let frame = self.frames_seen;
            self.frames_seen += 1;
            if !self.voices.is_empty() {
                self.voice_frame(ram)?;
                if self.get(reg::FECTL) & 0xe0 != 0 {
                    self.frames_seen = reached;
                    break;
                }
            }
            for encode in [false, true] {
                if encode && !frame.is_multiple_of(8) {
                    continue;
                }
                let dsp = if encode { &self.ep } else { &self.gp };
                if !dsp.started {
                    continue;
                }
                // The four output FIFOs' base, end and current registers are
                // 0x10 apart from 0x24 into each DSP's block (xemu's apu_regs.h:
                // NV_PAPU_GPOFBASE0 is 0x3024, EPOFBASE0 0x4024); the input
                // FIFOs follow at 0x64. DirectSound's driver programs them there.
                let (scratch, fifo, max_scratch, max_fifo, fifo_base, count) = if encode {
                    (0x2048, 0x204c, 0x20dc, 0x20e0, 0x4024, 4)
                } else {
                    (0x2040, 0x2044, 0x20d4, 0x20d8, 0x3024, 4)
                };
                let mut fifos = [[0u32; 3]; 4];
                for (i, fifo) in fifos.iter_mut().enumerate().take(count) {
                    for (field, value) in fifo.iter_mut().enumerate() {
                        *value =
                            self.get(fifo_base + i as u32 * 0x10 + field as u32 * 4) & 0xff_ffff;
                    }
                }
                let mut windows = apu_dsp::Windows {
                    scratch_table: self.get(scratch),
                    scratch_entries: self.get(max_scratch),
                    fifo_table: self.get(fifo),
                    fifo_entries: self.get(max_fifo),
                    output_fifos: &mut fifos,
                    wrap_past_end: encode,
                };
                let dsp = if encode { &mut self.ep } else { &mut self.gp };
                let result = dsp.run_frame(&mut windows, ram, encode);
                // DMA progress remains visible even if a later DSP
                // instruction faults; the device itself is kept, too.
                for (i, fifo) in fifos.iter().enumerate().take(count) {
                    self.regs.insert(fifo_base + i as u32 * 0x10 + 8, fifo[2]);
                }
                result?;
                self.dsp_frames[usize::from(encode)] += 1;
            }
        }
        Ok(())
    }

    fn samples(&self) -> u32 {
        match self.counting_since {
            Some(since) => {
                let elapsed = self.now_100ns.saturating_sub(since) * SAMPLE_RATE / 10_000_000;
                self.counted.wrapping_add(elapsed as u32)
            }
            None => self.counted,
        }
    }

    /// The APU's interrupt line (PCI INTA).
    pub fn irq(&self) -> bool {
        self.interrupt_enable & GINTSTS != 0 && self.interrupt_status & self.interrupt_enable != 0
    }

    pub fn read32(&self, address: u32) -> Result<u32, Error> {
        let offset = Self::offset(address)?;
        match offset {
            reg::ISTS => Ok(self.interrupt_status | if self.irq() { GINTSTS } else { 0 }),
            reg::IEN => Ok(self.interrupt_enable),
            reg::XGSCNT => Ok(self.samples()),
            offset if stored(offset) => Ok(self.get(offset)),
            0x2_0010 => Ok(PIO_CAPACITY),
            offset if (GP..GP + 0x1_0000).contains(&offset) => {
                Self::dsp_read(&self.gp, offset - GP, true).ok_or(Error::Register {
                    address,
                    write: false,
                })
            }
            offset if (EP..EP + 0x1_0000).contains(&offset) => {
                Self::dsp_read(&self.ep, offset - EP, false).ok_or(Error::Register {
                    address,
                    write: false,
                })
            }
            _ => Err(Error::Register {
                address,
                write: false,
            }),
        }
    }

    pub fn write32(&mut self, address: u32, value: u32, ram: &mut dyn Ram) -> Result<(), Error> {
        let offset = Self::offset(address)?;
        match offset {
            reg::ISTS => self.interrupt_status &= !value,
            reg::IEN => self.interrupt_enable = value,
            reg::FEMEMDATA => {
                ram.write32(self.get(reg::FEMEMADDR), value)?;
                self.regs.insert(reg::FEMEMDATA, value);
            }
            // Writing the sample counter sets it; it goes on counting from
            // there if it runs.
            reg::XGSCNT => {
                self.counted = value;
                if self.counting_since.is_some() {
                    self.counting_since = Some(self.now_100ns);
                }
            }
            reg::SECTL => {
                // The sample counter runs while XCNTMODE is not OFF.
                let running = value & XCNTMODE != 0;
                match (self.counting_since, running) {
                    (None, true) => self.counting_since = Some(self.now_100ns),
                    (Some(_), false) => {
                        self.counted = self.samples();
                        self.counting_since = None;
                    }
                    _ => {}
                }
                self.regs.insert(offset, value);
            }
            offset if stored(offset) => {
                self.regs.insert(offset, value);
            }
            offset if (VP..VP + 0x1_0000).contains(&offset) => {
                self.method(offset - VP, value, ram)?
            }
            offset if (GP..GP + 0x1_0000).contains(&offset) => {
                let booting = Self::dsp_write(&mut self.gp, offset - GP, value, true).ok_or(
                    Error::Register {
                        address,
                        write: true,
                    },
                )?;
                if booting {
                    let (table, entries) = (self.get(0x2040), self.get(0x20d4));
                    Self::bootstrap(&mut self.gp, table, entries, ram)?;
                }
            }
            offset if (EP..EP + 0x1_0000).contains(&offset) => {
                let booting = Self::dsp_write(&mut self.ep, offset - EP, value, false).ok_or(
                    Error::Register {
                        address,
                        write: true,
                    },
                )?;
                if booting {
                    let (table, entries) = (self.get(0x2048), self.get(0x20dc));
                    Self::bootstrap(&mut self.ep, table, entries, ram)?;
                }
            }
            _ => {
                return Err(Error::Register {
                    address,
                    write: true,
                });
            }
        }
        Ok(())
    }

    fn offset(address: u32) -> Result<u32, Error> {
        if !Self::contains_address(address) || !address.is_multiple_of(4) {
            return Err(Error::Unaligned { address });
        }
        Ok(address - MMIO_BASE)
    }

    /// A DSP memory word or control register by its offset in the DSP's
    /// window; None outside its memories.
    fn locate(offset: u32, gp: bool) -> Option<(char, usize)> {
        let word = |base: u32| ((offset - base) / 4) as usize;
        Some(match offset {
            0x0000..=0x3ffc if gp => (
                'x',
                dsp56300::Mapping::McpxGp.index(dsp56300::Space::X, word(0) as u32)?,
            ),
            0x0000..=0x2ffc => ('x', word(0)),
            0x5000..=0x5ffc if gp => ('x', 0x1400 + word(0x5000)),
            0x6000..=0x7ffc if gp => ('y', word(0x6000)),
            0x6000..=0x63fc => ('y', word(0x6000)),
            0xa000..=0xdffc => ('p', word(0xa000)),
            0xff00..=0xfffc => ('r', offset as usize),
            _ => return None,
        })
    }

    fn dsp_read(dsp: &Dsp, offset: u32, gp: bool) -> Option<u32> {
        Some(match Self::locate(offset, gp)? {
            ('x', at) => dsp.x[at],
            ('y', at) => dsp.y[at],
            ('p', at) => dsp.p[at],
            (_, at) => dsp.regs.get(&(at as u32)).copied().unwrap_or(0),
        })
    }

    /// A DSP memory or register write; true when it takes the DSP out of
    /// reset (RST and DSPRST both set where they were not).
    fn dsp_write(dsp: &mut Dsp, offset: u32, value: u32, gp: bool) -> Option<bool> {
        let word = value & 0x00ff_ffff;
        match Self::locate(offset, gp)? {
            ('x', at) => dsp.x[at] = word,
            ('y', at) => dsp.y[at] = word,
            ('p', at) => dsp.p[at] = word,
            (_, at) => {
                let mut booting = false;
                if at == 0xfffc {
                    booting = !dsp.started && value & 3 == 3;
                    dsp.started = value & 3 == 3;
                    if !dsp.started {
                        dsp.cpu.reset_mcpx();
                        dsp.io = apu_dsp::DspIo::new();
                        dsp.booted = false;
                    }
                }
                dsp.regs.insert(at as u32, value);
                return Some(booting);
            }
        }
        Some(false)
    }

    /// The DSP's boot ROM: the first 0x800 words of its scratch memory, the
    /// RAM pages the scratch scatter-gather table lists (8 bytes an entry,
    /// the page address first), become its program (xemu's dsp_bootstrap).
    fn bootstrap(dsp: &mut Dsp, table: u32, entries: u32, ram: &mut dyn Ram) -> Result<(), Error> {
        for word in 0..0x800u32 {
            let offset = word * 4;
            let entry = offset / 4096;
            if entry > entries {
                return Err(Error::Ram {
                    address: table + entry * 8,
                });
            }
            let page = ram.read32(table + entry * 8)?;
            dsp.p[word as usize] = ram.read32(page + offset % 4096)? & 0x00ff_ffff;
        }
        dsp.booted = true;
        Ok(())
    }

    /// The voice structure word of the current voice (FECV).
    fn voice_word(&self, offset: u32) -> u32 {
        self.voice_address(self.get(reg::FECV) & 0xffff, offset)
    }

    fn voice_address(&self, voice: u32, offset: u32) -> u32 {
        self.get(reg::VPVADDR)
            .wrapping_add(voice * VOICE_SIZE + offset)
    }

    fn set_voice_field(
        &self,
        ram: &mut dyn Ram,
        offset: u32,
        mask: u32,
        value: u32,
    ) -> Result<(), Error> {
        let at = self.voice_word(offset);
        let old = ram.read32(at)?;
        ram.write32(at, (old & !mask) | (value & mask))
    }

    fn voice_get(
        &self,
        ram: &mut dyn Ram,
        voice: u32,
        offset: u32,
        mask: u32,
    ) -> Result<u32, Error> {
        Ok((ram.read32(self.voice_address(voice, offset))? & mask) >> mask.trailing_zeros())
    }

    fn voice_set(
        &self,
        ram: &mut dyn Ram,
        voice: u32,
        offset: u32,
        mask: u32,
        value: u32,
    ) -> Result<(), Error> {
        let at = self.voice_address(voice, offset);
        let old = ram.read32(at)?;
        ram.write32(
            at,
            (old & !mask) | ((value << mask.trailing_zeros()) & mask),
        )
    }

    /// VOICE_ON: links the voice into its list and starts its envelopes
    /// (xemu's vp.c): at the top of the 2D, 3D or multipass list FEAV names,
    /// or after FEAV's antecedent voice; the buffer offset returns to 0 and
    /// each envelope begins in the state the parameter gives (delay and hold
    /// counts from the voice's configuration, 16 frames a unit).
    fn voice_on(&mut self, parameter: u32, ram: &mut dyn Ram) -> Result<(), Error> {
        let voice = parameter & 0xffff;
        self.voice_state(voice)?.restart();
        let antecedent = self.get(reg::FEAV);
        match antecedent >> 16 & 3 {
            0 => {
                let before = antecedent & 0xffff;
                if before == 0xffff {
                    return Err(Error::Method {
                        method: 0x124,
                        parameter,
                    });
                }
                let next = self.voice_get(ram, before, 0x7c, 0xffff)?;
                self.voice_set(ram, voice, 0x7c, 0xffff, next)?;
                self.voice_set(ram, before, 0x7c, 0xffff, voice)?;
            }
            list => {
                // TVL2D, TVL3D, TVLMP: the lists' top voices.
                let top = 0x2054 + (list - 1) * 0xc;
                self.voice_set(ram, voice, 0x7c, 0xffff, self.get(top))?;
                self.regs.insert(top, voice);
            }
        }
        // PAR_OFFSET.CBO.
        self.voice_set(ram, voice, 0x58, 0x00ff_ffff, 0)?;
        let amplitude = parameter >> 28;
        let filter = parameter >> 24 & 0xf;
        // PAR_STATE.EACUR; CUR_ECNT.EACOUNT from CFG_ENV0's delay or
        // CFG_ENVA's hold time.
        self.voice_set(ram, voice, 0x54, 0xf000_0000, amplitude)?;
        let count = match amplitude {
            1 => Some(self.voice_get(ram, voice, 0x08, 0x00ff_f000)? * 16),
            2 => Some(0),
            3 => Some(self.voice_get(ram, voice, 0x0c, 0x00ff_f000)? * 16),
            _ => None,
        };
        if let Some(count) = count {
            self.voice_set(ram, voice, 0x34, 0x0000_ffff, count)?;
        }
        // PAR_STATE.EFCUR; CUR_ECNT.EFCOUNT from CFG_ENV1's delay or
        // CFG_ENVF's hold time.
        self.voice_set(ram, voice, 0x54, 0x0f00_0000, filter)?;
        let count = match filter {
            1 => Some(self.voice_get(ram, voice, 0x10, 0x00ff_f000)? * 16),
            2 => Some(0),
            3 => Some(self.voice_get(ram, voice, 0x14, 0x00ff_f000)? * 16),
            _ => None,
        };
        if let Some(count) = count {
            self.voice_set(ram, voice, 0x34, 0xffff_0000, count)?;
        }
        // PAR_STATE.ACTIVE_VOICE.
        self.voice_set(ram, voice, 0x54, 1 << 21, 1)?;
        self.active_voices.insert(voice);
        Ok(())
    }

    /// A voice processor method, run as it is written.
    fn method(&mut self, method: u32, parameter: u32, ram: &mut dyn Ram) -> Result<(), Error> {
        let unsupported = Error::Method { method, parameter };
        self.regs.insert(reg::FEDECMETH, method);
        self.regs.insert(reg::FEDECPARAM, parameter);
        match method {
            // SET_ANTECEDENT_VOICE, SET_CURRENT_VOICE.
            0x120 => {
                self.regs.insert(reg::FEAV, parameter);
            }
            0x2f8 => {
                self.regs.insert(reg::FECV, parameter);
            }
            0x124 => self.voice_on(parameter, ram)?,
            0x128 => self.voice_off(parameter & 0xffff, ram)?,
            0x12c => self.voice_release(parameter & 0xffff, ram)?,
            // VOICE_PAUSE: PAR_STATE.PAUSED from the action bit.
            0x140 => self.voice_set(ram, parameter & 0xffff, 0x54, 1 << 18, parameter >> 18 & 1)?,
            // SET_CURRENT_HRTF_ENTRY.
            0x160 => self.hrtf_entry = parameter & 0xffff,
            // VOICE_LOCK keeps the setup engine off a voice being changed.
            0x2fc => self.voice_state(self.get(reg::FECV) & 0xffff)?.locked = parameter & 1 != 0,
            0x320 | 0x35c => {
                let slot = usize::from(method == 0x35c);
                self.voice_state(self.get(reg::FECV) & 0xffff)?.ssl[slot] = parameter;
            }
            // The voice's configuration and targets, whole words: each method
            // writes the voice structure word at its own offset from 0x300
            // (VBIN at 0x00 ... MISC at 0x18, the volumes at 0x60..0x68, the
            // LFO envelope at 0x6c, the filter at 0x74/0x78). 0x350 and 0x370,
            // which DirectSound sends between the envelopes and the filter,
            // follow the same rule; xemu's header names neither.
            0x300..=0x318 | 0x350 | 0x360..=0x36c | 0x370..=0x378 => {
                self.set_voice_field(ram, method - 0x300, u32::MAX, parameter)?;
            }
            // SET_VOICE_TAR_HRTF: the HRTF target handle (3D voices).
            0x31c => self.set_voice_field(ram, 0x1c, 0xffff, parameter)?,
            // SET_VOICE_TAR_PITCH: the pitch step in the pitch/link word.
            0x37c => self.set_voice_field(ram, 0x7c, 0xffff_0000, parameter)?,
            // Buffer base, loop, current and end offsets.
            0x3a0 => self.set_voice_field(ram, 0x20, 0x00ff_ffff, parameter)?,
            0x3a4 => self.set_voice_field(ram, 0x24, 0x00ff_ffff, parameter)?,
            0x3d8 => self.set_voice_field(ram, 0x58, 0x00ff_ffff, parameter)?,
            0x3dc => self.set_voice_field(ram, 0x5c, 0x00ff_ffff, parameter)?,
            // SET_HRIR / SET_HRIR_X: the current HRTF entry's coefficients.
            0x400..=0x43c => {
                self.hrir
                    .insert((self.hrtf_entry, method - 0x400), parameter);
            }
            // SET_SUBMIX_HEADROOM (32 mix bins), SET_HRTF_HEADROOM,
            // SET_HRTF_SUBMIXES.
            0x200..=0x27c => self.headroom[((method - 0x200) / 4) as usize] = parameter & 7,
            0x280 => self.hrtf_headroom = parameter & 7,
            // Five 12-bit words DirectSound sets to 0xfff once at start, by
            // their place among the global settings likely the rates at
            // which voices track their targets; nothing uses them yet.
            0x2a0..=0x2b0 => {
                self.latched.insert(method, parameter);
            }
            0x2c0 => self.hrtf_submixes = parameter & 0x1f1f_1f1f,
            // SET_CURRENT_SSL and the 64 segment offset/length pairs.
            0x190 => {
                if parameter & 0x3f != 0 {
                    return Err(unsupported);
                }
                self.ssl_base_page = parameter;
            }
            0x600..=0x7fc => {
                let at = self.get(reg::VPSSLADDR) + self.ssl_base_page * 8 + method - 0x600;
                ram.write32(at, parameter)?;
            }
            // The input and output scatter-gather entries' page addresses.
            0x804 => self.inbuf_sge = parameter,
            0x808 => ram.write32(
                self.get(reg::VPSGEADDR) + self.inbuf_sge * 8,
                parameter & 0xffff_f000,
            )?,
            // SET_OUTBUF_BA / SET_OUTBUF_LEN, four entries 8 bytes apart.
            0x1000..=0x101c => {
                let entry = &mut self.outbufs[((method - 0x1000) / 8) as usize];
                if method.is_multiple_of(8) {
                    entry.0 = parameter & 0x007f_ff00;
                } else {
                    entry.1 = parameter & 0x007f_ff00;
                }
            }
            0x1800 => self.outbuf_sge = parameter,
            0x1808 => ram.write32(
                self.get(reg::VPSGEADDR) + self.outbuf_sge * 8,
                parameter & 0xffff_f000,
            )?,
            _ => return Err(unsupported),
        }
        self.methods += 1;
        Ok(())
    }
}
