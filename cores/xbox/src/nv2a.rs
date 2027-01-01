//! Early NV2A command capture: checked MMIO, PRAMIN, PFIFO DMA and PCRTC.
//!
//! This is a reference pusher, not a PGRAPH renderer. A consumed method is
//! returned as typed data for a separate engine; it does not imply a completed
//! draw, fence, flip or frame. Unknown registers, engines and classes fail.
//! RAMHT lookup scans the bounded configured table; hardware hash-cache timing
//! and context switching through RAMFC are not emulated.
//!
//! Independent implementation from the register/layout descriptions in
//! <https://xboxdevwiki.net/Memory>, XboxDev/nxdk's `lib/pbkit`, and
//! <https://github.com/xemu-project/xemu/tree/master/hw/xbox/nv2a>.

use std::collections::BTreeMap;
use std::fmt;

pub const MMIO_BASE: u32 = 0xfd00_0000;
pub const MMIO_SIZE: u32 = 0x0100_0000;
pub const PRAMIN_BASE: u32 = 0xfd70_0000;
pub const PRAMIN_SIZE: usize = 1024 * 1024;
pub const USER_BASE: u32 = 0xfd80_0000;
pub const MAX_DMA_WORDS: usize = 65_536;
const RETAIL_RAM_SIZE: u64 = 64 * 1024 * 1024;

/// Absolute CPU MMIO addresses, unlike block-relative register headers.
pub mod reg {
    pub const PMC_INTR: u32 = 0xfd00_0100;
    pub const PMC_INTR_ENABLE: u32 = 0xfd00_0140;
    pub const PMC_ENABLE: u32 = 0xfd00_0200;
    pub const FIFO_INTR: u32 = 0xfd00_2100;
    pub const FIFO_INTR_ENABLE: u32 = 0xfd00_2140;
    pub const RAMHT: u32 = 0xfd00_2210;
    pub const RAMFC: u32 = 0xfd00_2214;
    pub const RAMRO: u32 = 0xfd00_2218;
    pub const RUNOUT_STATUS: u32 = 0xfd00_2400;
    pub const MODE: u32 = 0xfd00_2504;
    pub const DMA: u32 = 0xfd00_2508;
    pub const CACHES: u32 = 0xfd00_2500;
    pub const PUSH0: u32 = 0xfd00_3200;
    pub const PUSH1: u32 = 0xfd00_3204;
    pub const STATUS: u32 = 0xfd00_3214;
    pub const DMA_PUSH: u32 = 0xfd00_3220;
    pub const DMA_FETCH: u32 = 0xfd00_3224;
    pub const DMA_STATE: u32 = 0xfd00_3228;
    pub const DMA_INSTANCE: u32 = 0xfd00_322c;
    pub const DMA_PUT: u32 = 0xfd00_3240;
    pub const DMA_GET: u32 = 0xfd00_3244;
    pub const REFERENCE: u32 = 0xfd00_3248;
    pub const DMA_SUBROUTINE: u32 = 0xfd00_324c;
    pub const PULL0: u32 = 0xfd00_3250;
    pub const DMA_DCOUNT: u32 = 0xfd00_32a0;
    pub const PCRTC_INTR: u32 = 0xfd60_0100;
    pub const PCRTC_INTR_ENABLE: u32 = 0xfd60_0140;
    pub const PCRTC_START: u32 = 0xfd60_0800;
    pub const PCRTC_CONFIG: u32 = 0xfd60_0804;
    pub const PCRTC_RASTER: u32 = 0xfd60_0808;
    /// PGRAPH's flip counters: WRITE_3D (bits 20..22), READ_3D (24..26) and
    /// MODULO_3D (28..30).
    pub const PGRAPH_SURFACE: u32 = 0xfd40_0710;
    /// Writing READ_3D (bit 1) advances the read counter: the display side
    /// has taken a frame.
    pub const PGRAPH_INCREMENT: u32 = 0xfd40_071c;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidAddress {
        address: u32,
    },
    Unaligned {
        address: u32,
    },
    UnsupportedRegister {
        address: u32,
    },
    ReadOnlyRegister {
        address: u32,
    },
    /// A flip counter moved while MODULO_3D is 0.
    FlipModulo,
    InactiveChannel {
        channel: u8,
        active: u8,
    },
    UnsupportedPio {
        channel: u8,
    },
    InvalidBudget {
        words: usize,
    },
    PendingMethods,
    Ram {
        address: u32,
    },
    DmaObject {
        instance: u32,
        reason: &'static str,
    },
    DmaProtection {
        offset: u32,
        limit: u32,
    },
    InvalidCommand {
        get: u32,
        word: u32,
    },
    NestedCall {
        get: u32,
    },
    ReturnWithoutCall {
        get: u32,
    },
    DmaHalted {
        code: u8,
    },
    UnknownHandle {
        channel: u8,
        handle: u32,
    },
    AmbiguousHandle {
        channel: u8,
        handle: u32,
    },
    UnsupportedEngine {
        engine: u8,
    },
    UnsupportedClass {
        class: u16,
    },
    UnboundSubchannel {
        channel: u8,
        subchannel: u8,
    },
    UnsupportedMethod {
        method: u16,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NV2A {self:?}")
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ObjectBinding {
    pub handle: u32,
    /// Byte offset within PRAMIN, not the handle or a guest CPU pointer.
    pub instance: u32,
    pub class: u16,
    /// Object context at binding time, independent of subsequent PRAMIN writes.
    pub context: [u32; 4],
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Method {
    pub channel: u8,
    pub subchannel: u8,
    pub method: u16,
    /// Original parameter bits, including object handles before resolution.
    pub parameter: u32,
    pub object: Option<ObjectBinding>,
    /// PRAMIN instance resolved from method 0 or an object-parameter method
    /// in 0x180..0x200. This does not overwrite the original parameter.
    pub resolved_parameter: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmaStatus {
    Disabled,
    /// The pusher reached PUT with no partial packet; PGRAPH may still have
    /// unexecuted commands. This is not a GPU-idle or fence-complete signal.
    Idle,
    AwaitingData,
    BudgetExhausted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmaProgress {
    /// Actual fetched DWORDs, including packet headers and control flow.
    pub words: usize,
    pub commands: Vec<Method>,
    pub status: DmaStatus,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Nv2a {
    /// Only explicitly matched PMC/PFIFO registers are externally accessible.
    regs: Vec<u32>,
    #[serde(with = "savestate::snapshot::bytes")]
    pramin: Vec<u8>,
    // After a successful drain, no command can arrive without a register
    // write. Even changes to the DMA object's PRAMIN invalidate this flag.
    dma_quiet: bool,
    objects: [[Option<ObjectBinding>; 8]; 32],
    pcrtc_intr: u32,
    pcrtc_enable: u32,
    pcrtc_start: u32,
    pcrtc_config: u32,
    raster: u32,
    pending_methods: Vec<Method>,
    /// Plain control registers outside the PMC/PBUS/PFIFO window, written
    /// values only (unwritten ones read as their reset value).
    plain: Plain,
    /// PTIMER: the time in nanoseconds at the last virtual-time update, and
    /// the offset a guest write of TIME_0/TIME_1 set.
    time_ns: u64,
    time_offset: u64,
    /// PRMCIO's VGA CRTC: the index port (0x6013d4) and the registers it
    /// selects through the data port (0x6013d5), extended ones included.
    crtc_index: u8,
    #[serde(with = "serde_big_array::BigArray")]
    crtc: [u8; 256],
    /// PGRAPH's internal RAM as RDI exposes it: index and written words.
    rdi_index: u32,
    rdi: BTreeMap<u32, u32>,
    trap: Trap,
    /// PRMDIO's VGA DAC palette: the write index (0x6813c8), the component
    /// the next data byte (0x6813c9) goes to, and 256 RGB entries.
    palette_index: u8,
    palette_component: u8,
    #[serde(with = "serde_big_array::BigArray")]
    palette: [[u8; 3]; 256],
}

/// Read-only identification registers of a retail NV2A (revision A1): the
/// chip id, its PCI configuration as PBUS mirrors it, the 64 MiB of RAM.
fn constant_register(address: u32) -> Option<u32> {
    Some(match address - MMIO_BASE {
        0x00_0000 => 0x02a0_00a1, // PMC_BOOT_0
        0x00_1800 => 0x02a0_10de, // PCI device 0x02a0, vendor NVIDIA
        0x00_1808 => 0x0300_00a1, // VGA-compatible display controller, rev A1
        0x00_182c => 0,           // subsystem
        0x10_020c => 64 << 20,    // PFB_CSTATUS: RAM size
        _ => return None,
    })
}

/// The memory controller and PLL registers as the BIOS leaves them: its
/// X-code init table programs these values before the kernel starts (the
/// sequence decoded by github.com/Ernegien/xdecode). Plain read/write.
const BIOS_INITIALISED: [(u32, u32); 46] = [
    (0x00_10b0, 0x0763_3461),
    (0x00_10b4, 0),
    (0x00_10b8, 0x1111_0000),
    (0x00_10bc, 0x0000_5866),
    (0x00_10c4, 0x0351_c858),
    (0x00_10c8, 0x3000_7d67),
    (0x00_10cc, 0x6666_0000),
    (0x00_10d4, 0x0000_0009),
    (0x00_10d8, 0),
    (0x00_10dc, 0xa042_3635),
    (0x00_10e8, 0x0c65_58c6),
    (0x00_1210, 0x0000_0010),
    (0x00_1214, 0x0909_0909),
    (0x00_1218, 0x0001_0000),
    (0x00_1220, 0),
    (0x00_1228, 0),
    (0x00_122c, 0xaaaa_aaaa),
    (0x00_1230, 0xffff_ffff),
    (0x00_1234, 0xaaaa_aaaa),
    (0x00_1238, 0xaaaa_aaaa),
    (0x00_123c, 0x8b8b_8b8b),
    (0x00_1240, 0xffff_ffff),
    (0x00_1244, 0x8b8b_8b8b),
    (0x00_1248, 0x8b8b_8b8b),
    (0x00_124c, 0xaa8b_aa8b),
    (0x00_1250, 0x0000_aa8b),
    (0x00_1264, 0),
    (0x10_0200, 0x0307_0103),
    (0x10_0204, 0x1144_8000),
    (0x10_0210, 0x8000_0000),
    (0x10_0228, 0x0812_05ff),
    (0x10_02c0, 0x0000_0132),
    (0x10_02c4, 0x0010_0042),
    (0x10_02c8, 0x0000_0132),
    (0x10_02cc, 0x0010_0042),
    (0x10_02d0, 0x0000_0001),
    (0x10_02d4, 0x0000_0001),
    (0x10_0328, 0x0000_0001),
    (0x10_032c, 0xffff_cfff),
    (0x10_0330, 0x8484_8888),
    (0x10_0338, 0x0000_00df),
    (0x10_0410, 0x1100_0016),
    (0x68_0500, 0x0001_1c01),
    (0x68_050c, 0x000a_0400),
    // Not in the X-codes: the memory PLL left at M = 0 (as xemu has it,
    // which Direct3D reads as no clock) and the video PLL at xemu's value.
    (0x68_0504, 0),
    (0x68_0508, 0x0003_c20d),
];

/// PGRAPH_INTR's ERROR bit: a trapped method waits for the CPU.
pub const PGRAPH_INTR_ERROR: u32 = 1 << 20;
const PGRAPH_INTR: u32 = 0xfd40_0100;
const PGRAPH_INTR_ENABLE: u32 = 0xfd40_0140;
/// NV_PGRAPH_NSOURCE_NOTIFICATION.
const NSOURCE_NOTIFICATION: u32 = 1;

/// The last method PGRAPH trapped to the CPU.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Trap {
    nsource: u32,
    address: u32,
    data: u32,
}

/// Shifts of the 3D flip counters in PGRAPH_SURFACE.
pub const FLIP_WRITE: u32 = 20;
pub const FLIP_READ: u32 = 24;
pub const FLIP_MODULO: u32 = 28;
const INCREMENT_READ_3D: u32 = 1 << 1;

/// The display refreshes 60 times a second (the profile's 60 Hz choice):
/// how many vertical blanks have begun by a virtual time in 100 ns units.
pub fn refreshes(now_100ns: u64) -> u64 {
    now_100ns * 3 / 500_000
}

/// The virtual time (100 ns units) at which refresh `count` begins.
pub fn refresh_time(count: u64) -> u64 {
    (count * 500_000).div_ceil(3)
}

/// The stored registers by address; a few that every step looks at (the PGRAPH interrupt and its
/// enable, the PGRAPH FIFO access bit, the surface word with the flip counters) are kept apart,
/// since a tree lookup for each of them at every step costs a tenth of the run.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Plain {
    hot: [Option<u32>; 4],
    rest: BTreeMap<u32, u32>,
}

impl Plain {
    fn slot(address: u32) -> Option<usize> {
        match address {
            PGRAPH_INTR => Some(0),
            PGRAPH_INTR_ENABLE => Some(1),
            0xfd40_0720 => Some(2),
            reg::PGRAPH_SURFACE => Some(3),
            _ => None,
        }
    }

    fn get(&self, address: &u32) -> Option<&u32> {
        match Self::slot(*address) {
            Some(slot) => self.hot[slot].as_ref(),
            None => self.rest.get(address),
        }
    }

    fn insert(&mut self, address: u32, value: u32) {
        match Self::slot(address) {
            Some(slot) => self.hot[slot] = Some(value),
            None => {
                self.rest.insert(address, value);
            }
        }
    }
}

/// Plain read/write control registers: (reset value, writable bits).
fn plain_register(address: u32) -> Option<(u32, u32)> {
    let offset = address - MMIO_BASE;
    if let Some(&(_, value)) = BIOS_INITIALISED.iter().find(|(at, _)| *at == offset) {
        return Some((value, u32::MAX));
    }
    Some(match offset {
        // PBUS: interrupt enable; PCI command (status read-only: 66 MHz,
        // fast back-to-back, capabilities), latency timer, ROM base,
        // interrupt line (pin A, IRQ 3).
        0x00_1140 => (0, u32::MAX),
        0x00_1804 => (0x02b0_0007, 0x0000_0547),
        0x00_180c => (0, 0x0000_ff00),
        0x00_1830 => (0, 0xffff_f801),
        0x00_183c => (0x0000_0103, 0x0000_00ff),
        // PCI configuration 0x4c, NVIDIA-specific; Direct3D sets bits 24..28.
        0x00_184c => (0, u32::MAX),
        // PRAMDAC general control.
        0x68_0600 => (0, u32::MAX),
        // PGRAPH: the DEBUG registers, interrupt enable, context control,
        // user and switch words, FIFO access, the channel context table and
        // pointer.
        0x40_0080 | 0x40_0084 | 0x40_008c | 0x40_0090 | 0x40_0094 | 0x40_0098 | 0x40_009c => {
            (0, u32::MAX)
        }
        0x40_0140 | 0x40_0144 | 0x40_0148 | 0x40_014c | 0x40_0150 | 0x40_0154 | 0x40_0158 => {
            (0, u32::MAX)
        }
        0x40_0720 | 0x40_0780 | 0x40_0784 => (0, u32::MAX),
        // The flip counters (read, write and modulo for 3D and blits).
        0x40_0710 => (0, u32::MAX),
        // The colour and Z/stencil clear values Kelvin's methods set;
        // Direct3D's software methods pass their arguments in them.
        0x40_186c | 0x40_1a88 => (0, u32::MAX),
        // PGRAPH's copies of the memory controller setup (tiles, Z
        // compression, the frame buffer configuration words), its further
        // DEBUG words and 0x400764/0x400880.
        0x40_0900..=0x40_09ff | 0x40_0b80..=0x40_0b8f if offset.is_multiple_of(4) => (0, u32::MAX),
        0x40_0764 | 0x40_0880 => (0, u32::MAX),
        // PVIDEO: interrupt enable and the two overlay buffers' setup (base,
        // limit, luma, chroma, offset, sizes, points, scales, format).
        0x00_8140 => (0, u32::MAX),
        0x00_8900..=0x00_89ff if offset.is_multiple_of(4) => (0, u32::MAX),
        // PFB 0x100214 (Direct3D clears its bit 0) and PVIDEO's DEBUG_2 and
        // DEBUG_3 tuning registers: no BIOS value, reset 0.
        0x10_0214 | 0x10_0324 | 0x00_8088 | 0x00_808c => (0, u32::MAX),
        // PFB's eight tile regions (TILE, TLIMIT, TSIZE, TSTATUS) and Z
        // compression registers; the BIOS leaves them clear.
        0x10_0240..=0x10_02bf | 0x10_0300..=0x10_0323 if offset.is_multiple_of(4) => (0, u32::MAX),
        // PTIMER: interrupt enable, the clock ratio, the alarm.
        0x00_9140 => (0, 1),
        0x00_9200 | 0x00_9210 => (0, 0xffff),
        0x00_9420 => (0, 0xffff_ffe0),
        _ => return None,
    })
}

impl Default for Nv2a {
    fn default() -> Self {
        let mut device = Self {
            regs: vec![0; 0x4000 / 4],
            pramin: vec![0; PRAMIN_SIZE],
            dma_quiet: true,
            objects: [[None; 8]; 32],
            pcrtc_intr: 0,
            pcrtc_enable: 0,
            pcrtc_start: 0,
            pcrtc_config: 0,
            raster: 0,
            pending_methods: Vec::new(),
            plain: Plain::default(),
            time_ns: 0,
            time_offset: 0,
            crtc_index: 0,
            crtc: [0; 256],
            rdi_index: 0,
            rdi: BTreeMap::new(),
            trap: Trap::default(),
            palette_index: 0,
            palette_component: 0,
            // A grey ramp, as the DAC comes up (xemu's reset).
            palette: std::array::from_fn(|i| [i as u8; 3]),
        };
        device.set(reg::STATUS, 1 << 4);
        device
    }
}

impl Nv2a {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn contains_address(address: u32) -> bool {
        (MMIO_BASE..MMIO_BASE + MMIO_SIZE).contains(&address)
    }

    /// The instance memory, for a capture.
    pub fn pramin(&self) -> &[u8] {
        &self.pramin
    }

    pub fn read32(&self, address: u32) -> Result<u32, Error> {
        self.check_address(address)?;
        if let Some(offset) = self.pramin_offset(address) {
            return Ok(u32::from_le_bytes(
                self.pramin[offset..offset + 4].try_into().unwrap(),
            ));
        }
        if address >= USER_BASE {
            return Ok(self.get(self.user_register(address)?));
        }
        if let Some(value) = constant_register(address) {
            return Ok(value);
        }
        if let Some((reset, _)) = plain_register(address) {
            let value = self.plain.get(&address).copied().unwrap_or(reset);
            // PFB_WBC: a write-back cache flush (bit 16) completes at once,
            // since CPU writes reach RAM directly here.
            return Ok(if address == 0xfd10_0410 {
                value & !(1 << 16)
            } else {
                value
            });
        }
        Ok(match address {
            // PGRAPH is idle between methods: they run to completion at once.
            0xfd40_0700 => 0,
            // A trigger: it reads 0.
            reg::PGRAPH_INCREMENT => 0,
            // PGRAPH's interrupt source: what the last trap was.
            0xfd40_0108 => self.trap.nsource,
            // The trapped method (channel, subchannel, method) and its data.
            0xfd40_0704 => self.trap.address,
            0xfd40_0708 => self.trap.data,
            // The context trigger, whose READ_IN/WRITE_OUT bits read 0 once
            // done (at once here).
            0xfd40_0788 => 0,
            0xfd40_0754 => self.rdi.get(&self.rdi_index).copied().unwrap_or(0),
            0xfd40_0750 => self.rdi_index,
            // PTIMER: nanoseconds of virtual time, the low 5 bits zero.
            0xfd00_9400 => (self.time() as u32) & !0x1f,
            0xfd00_9410 => (self.time() >> 32) as u32 & 0x1fff_ffff,
            0xfd00_1100 | 0xfd00_9100 | 0xfd40_0100 | 0xfd00_8100 => {
                self.plain.get(&address).copied().unwrap_or(0)
            }
            reg::PMC_INTR => self.master_interrupts(),
            reg::PCRTC_INTR => self.pcrtc_intr,
            reg::PCRTC_INTR_ENABLE => self.pcrtc_enable,
            reg::PCRTC_START => self.pcrtc_start,
            reg::PCRTC_CONFIG => self.pcrtc_config,
            reg::PCRTC_RASTER => self.raster,
            reg::RUNOUT_STATUS => 1 << 4,
            address if stored_register(address) => self.get(address),
            _ => return Err(Error::UnsupportedRegister { address }),
        })
    }

    pub fn write32(&mut self, address: u32, value: u32) -> Result<(), Error> {
        self.check_address(address)?;
        self.dma_quiet = false;
        if let Some(offset) = self.pramin_offset(address) {
            self.pramin[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            return Ok(());
        }
        let address = if address >= USER_BASE {
            self.user_register(address)?
        } else {
            address
        };
        if constant_register(address).is_some() {
            // Identification registers ignore writes, as on the hardware.
            return Ok(());
        }
        if let Some((reset, mask)) = plain_register(address) {
            let old = self.plain.get(&address).copied().unwrap_or(reset);
            self.plain.insert(address, (old & !mask) | (value & mask));
            return Ok(());
        }
        match address {
            0xfd00_9400 | 0xfd00_9410 => {
                // Setting the time moves the counter's origin.
                let now = self.time();
                let wanted = if address == 0xfd00_9400 {
                    (now & !0xffff_ffff) | u64::from(value & !0x1f)
                } else {
                    (now & 0xffff_ffff) | (u64::from(value & 0x1fff_ffff) << 32)
                };
                self.time_offset = wanted.wrapping_sub(self.time_ns);
            }
            0xfd00_1100 | 0xfd00_9100 | 0xfd40_0100 | 0xfd00_8100 => {
                let old = self.plain.get(&address).copied().unwrap_or(0);
                self.plain.insert(address, old & !value);
            }
            reg::PGRAPH_INCREMENT => match value {
                0 => {}
                INCREMENT_READ_3D => {
                    let (read, _, modulo) = self.flip_counters();
                    if modulo == 0 {
                        return Err(Error::FlipModulo);
                    }
                    self.set_flip_counter(FLIP_READ, (read + 1) % modulo);
                }
                // READ_BLIT, the 2D engine's flip, has no user here yet.
                _ => return Err(Error::UnsupportedRegister { address }),
            },
            // CHANNEL_CTX_TRIGGER: with one channel and PGRAPH's state kept
            // here, not in instance memory, a context load or save has
            // nothing to move.
            0xfd40_0788 => {}
            // RDI: PGRAPH's internal RAM through an index that steps by 4.
            0xfd40_0750 => self.rdi_index = value & 0x1fff_fffc,
            0xfd40_0754 => {
                self.rdi.insert(self.rdi_index, value);
                self.rdi_index = self.rdi_index.wrapping_add(4) & 0x1fff_fffc;
            }
            reg::PMC_INTR | reg::RUNOUT_STATUS | reg::STATUS | reg::PCRTC_RASTER => {
                return Err(Error::ReadOnlyRegister { address });
            }
            reg::FIFO_INTR => self.set(address, self.get(address) & !value),
            reg::PCRTC_INTR => self.pcrtc_intr &= !value,
            reg::PCRTC_INTR_ENABLE => self.pcrtc_enable = value & 1,
            reg::PCRTC_START => self.pcrtc_start = value & 0x07ff_ffff,
            reg::PCRTC_CONFIG => self.pcrtc_config = value,
            reg::PMC_INTR_ENABLE => self.set(address, value & 3),
            reg::PMC_ENABLE => self.set(address, value),
            reg::PUSH0 | reg::PULL0 => self.set(address, value & 1),
            reg::PUSH1 => self.set(address, value & 0x11f),
            reg::DMA_INSTANCE => self.set(address, value & 0xffff),
            reg::DMA_STATE => self.set(address, value & 0xfffc_fffd),
            reg::DMA_SUBROUTINE => self.set(address, value & 0x1fff_fffd),
            reg::RAMHT => self.set(address, value & 0x0303_01f0),
            reg::DMA_PUT | reg::DMA_GET => {
                if value & 3 != 0 {
                    return Err(Error::Unaligned { address: value });
                }
                self.set(address, value);
            }
            address if stored_register(address) => self.set(address, value),
            _ => return Err(Error::UnsupportedRegister { address }),
        }
        Ok(())
    }

    /// A byte port: the VGA CRTC index and data registers. Other registers
    /// have no byte semantics here.
    pub fn is_byte_port(address: u32) -> bool {
        matches!(
            address,
            0xfd60_13d4 | 0xfd60_13d5 | 0xfd68_13c8 | 0xfd68_13c9
        )
    }

    pub fn read8(&self, address: u32) -> Result<u8, Error> {
        match address {
            0xfd60_13d4 => Ok(self.crtc_index),
            0xfd60_13d5 => Ok(self.crtc[usize::from(self.crtc_index)]),
            0xfd68_13c8 => Ok(self.palette_index),
            _ => Err(Error::UnsupportedRegister { address }),
        }
    }

    /// The CRTC registers store what is written; the extended-register lock
    /// (CR1F: 0x57 unlock, 0x99 lock) is not enforced.
    pub fn write8(&mut self, address: u32, value: u8) -> Result<(), Error> {
        match address {
            0xfd60_13d4 => self.crtc_index = value,
            0xfd60_13d5 => self.crtc[usize::from(self.crtc_index)] = value,
            // The DAC write index; then red, green, blue for each entry.
            0xfd68_13c8 => {
                self.palette_index = value;
                self.palette_component = 0;
            }
            0xfd68_13c9 => {
                self.palette[usize::from(self.palette_index)]
                    [usize::from(self.palette_component)] = value;
                self.palette_component += 1;
                if self.palette_component == 3 {
                    self.palette_component = 0;
                    self.palette_index = self.palette_index.wrapping_add(1);
                }
            }
            _ => return Err(Error::UnsupportedRegister { address }),
        }
        Ok(())
    }

    /// Virtual time for PTIMER, in 100 ns units. The guest programs the
    /// numerator/denominator so the counter runs in nanoseconds; it does here.
    pub fn set_time(&mut self, now_100ns: u64) {
        self.time_ns = now_100ns.saturating_mul(100);
    }

    fn time(&self) -> u64 {
        self.time_ns.wrapping_add(self.time_offset)
    }

    /// PGRAPH traps a method to the CPU (Direct3D's software methods,
    /// NO_OPERATION with a nonzero parameter): the ERROR interrupt with the
    /// method in TRAPPED_ADDR and its parameter in TRAPPED_DATA_LOW. The
    /// engine runs nothing more until the CPU acknowledges the interrupt.
    pub fn trap_method(&mut self, channel: u8, subchannel: u8, method: u16, parameter: u32) {
        self.trap = Trap {
            nsource: NSOURCE_NOTIFICATION,
            address: u32::from(method & 0x1ffc)
                | u32::from(subchannel & 7) << 16
                | u32::from(channel & 0x1f) << 20,
            data: parameter,
        };
        let pending = self.plain.get(&PGRAPH_INTR).copied().unwrap_or(0);
        self.plain.insert(PGRAPH_INTR, pending | PGRAPH_INTR_ERROR);
    }

    /// PGRAPH_FIFO's ACCESS bit: PGRAPH takes methods from PFIFO only while
    /// it is set; the CPU clears it while it services the engine.
    pub fn pgraph_fifo_access(&self) -> bool {
        self.plain.get(&0xfd40_0720).copied().unwrap_or(0) & 1 != 0
    }

    /// A trapped method waits for its interrupt to be acknowledged.
    pub fn pgraph_trapped(&self) -> bool {
        self.plain.get(&PGRAPH_INTR).copied().unwrap_or(0) & PGRAPH_INTR_ERROR != 0
    }

    /// The 3D flip counters: (read, write, modulo).
    pub fn flip_counters(&self) -> (u32, u32, u32) {
        let surface = self.plain.get(&reg::PGRAPH_SURFACE).copied().unwrap_or(0);
        (
            surface >> FLIP_READ & 7,
            surface >> FLIP_WRITE & 7,
            surface >> FLIP_MODULO & 7,
        )
    }

    /// Sets one 3D flip counter (FLIP_READ, FLIP_WRITE or FLIP_MODULO, the
    /// field's shift) to its low three bits.
    pub fn set_flip_counter(&mut self, field: u32, value: u32) {
        let surface = self.plain.get(&reg::PGRAPH_SURFACE).copied().unwrap_or(0);
        let surface = surface & !(7 << field) | (value & 7) << field;
        self.plain.insert(reg::PGRAPH_SURFACE, surface);
    }

    /// FLIP_INCREMENT_WRITE: the frame is drawn; the write counter moves on
    /// modulo the number of buffers.
    pub fn flip_increment_write(&mut self) -> Result<(), Error> {
        let (_, write, modulo) = self.flip_counters();
        if modulo == 0 {
            return Err(Error::FlipModulo);
        }
        self.set_flip_counter(FLIP_WRITE, (write + 1) % modulo);
        Ok(())
    }

    /// FLIP_STALL holds the 3D engine while the buffer it would draw next is
    /// the one being shown (read == write).
    pub fn flip_stalled(&self) -> bool {
        let (read, write, _) = self.flip_counters();
        read == write
    }

    /// Called by a real virtual-time event, never by reading a status register.
    pub fn vblank(&mut self) {
        self.pcrtc_intr |= 1;
        self.raster = 0;
    }

    /// The runtime supplies the current scanline from its video timing model.
    pub fn set_raster_line(&mut self, line: u16) {
        self.raster = u32::from(line);
    }

    pub fn scanout_start(&self) -> u32 {
        self.pcrtc_start
    }

    /// VBlank reaches the interrupt line: PCRTC's enable and the master
    /// hardware enable are set.
    pub fn vblank_interrupt_enabled(&self) -> bool {
        self.pcrtc_enable & 1 != 0 && self.get(reg::PMC_INTR_ENABLE) & 1 != 0
    }

    pub fn irq_pending(&self) -> bool {
        self.get(reg::PMC_INTR_ENABLE) & 1 != 0 && self.master_interrupts() != 0
    }

    /// Preserve captured methods if a later word faults. The caller must take
    /// these before resuming DMA; otherwise a retry could silently lose work.
    pub fn take_pending_methods(&mut self) -> Vec<Method> {
        std::mem::take(&mut self.pending_methods)
    }

    pub(crate) fn dma_quiet(&self) -> bool {
        self.dma_quiet
    }

    /// Fetch at most `word_budget` DWORDs from the configured physical DMA
    /// object. The callback reads retail physical RAM offsets, never MMIO.
    /// Unknown methods/classes are not interpreted as successful rasterization.
    pub fn process_dma<F>(
        &mut self,
        word_budget: usize,
        mut read_ram32: F,
    ) -> Result<DmaProgress, Error>
    where
        F: FnMut(u32) -> Result<u32, Error>,
    {
        if word_budget > MAX_DMA_WORDS {
            return Err(Error::InvalidBudget { words: word_budget });
        }
        if !self.pending_methods.is_empty() {
            return Err(Error::PendingMethods);
        }
        match self.process_inner(word_budget, &mut read_ram32) {
            Ok((words, status)) => {
                self.dma_quiet = status != DmaStatus::BudgetExhausted;
                Ok(DmaProgress {
                    words,
                    commands: self.take_pending_methods(),
                    status,
                })
            }
            Err(error) => {
                let code = match error {
                    Error::NestedCall { .. } => 1,
                    Error::ReturnWithoutCall { .. } => 3,
                    Error::Ram { .. } | Error::DmaProtection { .. } | Error::DmaObject { .. } => 6,
                    Error::DmaHalted { code } => code,
                    _ => 4,
                };
                self.set(
                    reg::DMA_STATE,
                    (self.get(reg::DMA_STATE) & 0x1fff_ffff) | (u32::from(code) << 29),
                );
                self.set(reg::DMA_PUSH, self.get(reg::DMA_PUSH) | (1 << 12));
                let bit = if matches!(
                    error,
                    Error::UnknownHandle { .. } | Error::AmbiguousHandle { .. }
                ) {
                    0
                } else {
                    12
                };
                self.set(reg::FIFO_INTR, self.get(reg::FIFO_INTR) | (1 << bit));
                Err(error)
            }
        }
    }

    fn process_inner<F>(&mut self, budget: usize, read: &mut F) -> Result<(usize, DmaStatus), Error>
    where
        F: FnMut(u32) -> Result<u32, Error>,
    {
        let code = (self.get(reg::DMA_STATE) >> 29) as u8;
        if code != 0 {
            return Err(Error::DmaHalted { code });
        }
        let channel = self.channel();
        if self.get(reg::PMC_ENABLE) & (1 << 8) == 0
            || self.get(reg::PUSH0) & 1 == 0
            || self.get(reg::DMA_PUSH) & 1 == 0
            || self.get(reg::DMA_PUSH) & (1 << 12) != 0
            || self.get(reg::MODE) & (1 << channel) == 0
            || self.get(reg::PUSH1) & 0x100 == 0
        {
            return Ok((0, DmaStatus::Disabled));
        }
        let instance = self.get(reg::DMA_INSTANCE) << 4;
        let flags = self.instance_word(instance)?;
        let class = flags & 0xfff;
        let target = (flags >> 16) & 3;
        // Both NVM and PCI targets address Xbox UMA RAM. Tiled or AGP
        // translation requires additional mapping and is explicitly unsupported.
        if !matches!(class, 0x02 | 0x3d) || !matches!(target, 0 | 2) {
            return Err(Error::DmaObject {
                instance,
                reason: "unsupported DMA class or target",
            });
        }
        let limit = self.instance_word(instance + 4)?;
        let frame = self.instance_word(instance + 8)?;
        let base = (frame & 0xffff_f000) | (flags >> 20);
        let put = self.get(reg::DMA_PUT);
        if u64::from(put) > u64::from(limit) + 1 {
            return Err(Error::DmaProtection { offset: put, limit });
        }
        let mut words = 0;
        loop {
            let get = self.get(reg::DMA_GET);
            let state = self.get(reg::DMA_STATE);
            let remaining = (state >> 18) & 0x7ff;
            if get == put {
                return Ok((
                    words,
                    if remaining == 0 {
                        DmaStatus::Idle
                    } else {
                        DmaStatus::AwaitingData
                    },
                ));
            }
            if words == budget {
                return Ok((words, DmaStatus::BudgetExhausted));
            }
            if get & 3 != 0 || u64::from(get) + 3 > u64::from(limit) {
                return Err(Error::DmaProtection { offset: get, limit });
            }
            let address = u64::from(base) + u64::from(get);
            if address + 4 > RETAIL_RAM_SIZE || address & 3 != 0 {
                return Err(Error::DmaProtection { offset: get, limit });
            }
            let word = read(address as u32)?;
            let next = get
                .checked_add(4)
                .ok_or(Error::DmaProtection { offset: get, limit })?;
            if remaining != 0 {
                let method = (state & 0x1ffc) as u16;
                let subchannel = ((state >> 13) & 7) as u8;
                let command = self.capture_method(channel, subchannel, method, word)?;
                self.pending_methods.push(command);
                let method = if state & 1 == 0 {
                    (u32::from(method) + 4) & 0x1ffc
                } else {
                    u32::from(method)
                };
                self.set(
                    reg::DMA_STATE,
                    (state & !0x1ffc_1ffc) | ((remaining - 1) << 18) | method,
                );
                self.set(reg::DMA_DCOUNT, self.get(reg::DMA_DCOUNT).wrapping_add(1));
                self.set(reg::DMA_GET, next);
            } else if word & 0xe000_0003 == 0x2000_0000 {
                self.set(reg::DMA_GET, word & 0x1fff_ffff);
            } else if word & 3 == 1 {
                self.set(reg::DMA_GET, word & 0xffff_fffc);
            } else if word & 3 == 2 {
                if self.get(reg::DMA_SUBROUTINE) & 1 != 0 {
                    return Err(Error::NestedCall { get });
                }
                self.set(reg::DMA_SUBROUTINE, next | 1);
                self.set(reg::DMA_GET, word & 0xffff_fffc);
            } else if word == 0x0002_0000 {
                let subroutine = self.get(reg::DMA_SUBROUTINE);
                if subroutine & 1 == 0 {
                    return Err(Error::ReturnWithoutCall { get });
                }
                self.set(reg::DMA_GET, subroutine & 0xffff_fffc);
                self.set(reg::DMA_SUBROUTINE, subroutine & !1);
            } else if matches!(word & 0xe003_0003, 0 | 0x4000_0000) {
                let count = (word >> 18) & 0x7ff;
                self.set(
                    reg::DMA_STATE,
                    (word & 0x1ffc_e000) | (word & 0x1ffc) | (count << 18) | ((word >> 30) & 1),
                );
                self.set(reg::DMA_DCOUNT, 0);
                self.set(reg::DMA_GET, next);
            } else {
                return Err(Error::InvalidCommand { get, word });
            }
            words += 1;
        }
    }

    fn capture_method(
        &mut self,
        channel: u8,
        subchannel: u8,
        method: u16,
        parameter: u32,
    ) -> Result<Method, Error> {
        let mut resolved_parameter = None;
        if method == 0 {
            let (binding, engine) = self.lookup_object(channel, parameter)?;
            if engine != 1 {
                return Err(Error::UnsupportedEngine { engine });
            }
            if !matches!(binding.class, 0x12 | 0x39 | 0x44 | 0x62 | 0x97 | 0x9f) {
                return Err(Error::UnsupportedClass {
                    class: binding.class,
                });
            }
            self.objects[usize::from(channel)][usize::from(subchannel)] = Some(binding);
            resolved_parameter = Some(binding.instance);
        } else {
            if method < 0x100 {
                return Err(Error::UnsupportedMethod { method });
            }
            if (0x180..0x200).contains(&method) {
                resolved_parameter = Some(self.lookup_object(channel, parameter)?.0.instance);
            }
        }
        let object = self.objects[usize::from(channel)][usize::from(subchannel)];
        if object.is_none() {
            return Err(Error::UnboundSubchannel {
                channel,
                subchannel,
            });
        }
        Ok(Method {
            channel,
            subchannel,
            method,
            parameter,
            object,
            resolved_parameter,
        })
    }

    fn lookup_object(&self, channel: u8, handle: u32) -> Result<(ObjectBinding, u8), Error> {
        let config = self.get(reg::RAMHT);
        let start = ((config & 0x1f0) >> 4) << 12;
        let size = 1usize << (((config >> 16) & 3) + 12);
        let mut found = None;
        for offset in (start as usize..start as usize + size).step_by(8) {
            let entry_handle = self.instance_word(offset as u32)?;
            let context = self.instance_word(offset as u32 + 4)?;
            if context & 0x8000_0000 == 0
                || ((context >> 24) & 0x1f) != u32::from(channel)
                || entry_handle != handle
            {
                continue;
            }
            if found.is_some() {
                return Err(Error::AmbiguousHandle { channel, handle });
            }
            let instance = (context & 0xffff) << 4;
            let mut object_context = [0; 4];
            for (index, word) in object_context.iter_mut().enumerate() {
                *word = self.instance_word(instance + index as u32 * 4)?;
            }
            found = Some((
                ObjectBinding {
                    handle,
                    instance,
                    class: (object_context[0] & 0xff) as u16,
                    context: object_context,
                },
                ((context >> 16) & 3) as u8,
            ));
        }
        found.ok_or(Error::UnknownHandle { channel, handle })
    }

    fn instance_word(&self, offset: u32) -> Result<u32, Error> {
        let start = offset as usize;
        let bytes = self
            .pramin
            .get(start..start.saturating_add(4))
            .ok_or(Error::DmaObject {
                instance: offset,
                reason: "PRAMIN range",
            })?;
        Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
    }

    fn user_register(&self, address: u32) -> Result<u32, Error> {
        let relative = address - USER_BASE;
        let channel = (relative >> 16) as u8;
        if channel >= 32 {
            return Err(Error::UnsupportedRegister { address });
        }
        if self.get(reg::MODE) & (1 << channel) == 0 {
            return Err(Error::UnsupportedPio { channel });
        }
        let active = self.channel();
        if channel != active {
            return Err(Error::InactiveChannel { channel, active });
        }
        match relative & 0xffff {
            0x40 => Ok(reg::DMA_PUT),
            0x44 => Ok(reg::DMA_GET),
            0x48 => Ok(reg::REFERENCE),
            _ => Err(Error::UnsupportedRegister { address }),
        }
    }

    fn check_address(&self, address: u32) -> Result<(), Error> {
        if !Self::contains_address(address) {
            return Err(Error::InvalidAddress { address });
        }
        if address & 3 != 0 {
            return Err(Error::Unaligned { address });
        }
        Ok(())
    }

    fn pramin_offset(&self, address: u32) -> Option<usize> {
        (PRAMIN_BASE..PRAMIN_BASE + PRAMIN_SIZE as u32)
            .contains(&address)
            .then(|| (address - PRAMIN_BASE) as usize)
    }

    fn channel(&self) -> u8 {
        (self.get(reg::PUSH1) & 0x1f) as u8
    }
    fn get(&self, address: u32) -> u32 {
        self.regs[((address - MMIO_BASE) / 4) as usize]
    }
    fn set(&mut self, address: u32, value: u32) {
        self.regs[((address - MMIO_BASE) / 4) as usize] = value;
    }

    fn master_interrupts(&self) -> u32 {
        let fifo = if self.get(reg::FIFO_INTR) & self.get(reg::FIFO_INTR_ENABLE) != 0 {
            1 << 8
        } else {
            0
        };
        let crtc = if self.pcrtc_intr & self.pcrtc_enable != 0 {
            1 << 24
        } else {
            0
        };
        let graph = self.plain.get(&PGRAPH_INTR).copied().unwrap_or(0)
            & self.plain.get(&PGRAPH_INTR_ENABLE).copied().unwrap_or(0);
        fifo | if graph != 0 { 1 << 12 } else { 0 } | crtc
    }
}

fn stored_register(address: u32) -> bool {
    matches!(
        address,
        reg::PMC_INTR_ENABLE
            | reg::PMC_ENABLE
            | reg::FIFO_INTR
            | reg::FIFO_INTR_ENABLE
            | reg::RAMHT
            | reg::RAMFC
            | reg::RAMRO
            | reg::MODE
            | reg::DMA
            | reg::CACHES
            | reg::PUSH0
            | reg::PUSH1
            | reg::STATUS
            | reg::DMA_PUSH
            | reg::DMA_FETCH
            | reg::DMA_STATE
            | reg::DMA_INSTANCE
            | reg::DMA_PUT
            | reg::DMA_GET
            | reg::REFERENCE
            | reg::DMA_SUBROUTINE
            | reg::PULL0
            | reg::DMA_DCOUNT
    ) || matches!(
        address - MMIO_BASE,
        // PFIFO: timeslices and delays, runout pointers, the FIFO size,
        // CACHE0's push/pull/hash, CACHE1's put/get, DMA control, pull,
        // hash, the acquire/semaphore state and the engine assignment.
        0x2040
            | 0x2044
            | 0x204c
            | 0x2080
            | 0x2410
            | 0x2420
            | 0x250c
            | 0x3000
            | 0x3050
            | 0x3058
            | 0x3210
            | 0x3230
            | 0x3254
            | 0x3258
            | 0x3260
            | 0x3264
            | 0x3268
            | 0x326c
            | 0x3270
            | 0x3280
    )
}
