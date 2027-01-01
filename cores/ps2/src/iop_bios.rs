//! Our native Rust IOP BIOS, executing guest code on the actual R3000A.
//!
//! No Sony ROM is required. Native imports have an explicit whitelist and
//! real JR RA/NOP thunks in reserved IOP RAM. Both instructions retire before
//! an import runs, so load/branch delays and blocked-call continuations are
//! preserved. Unsupported exceptions/imports stop execution diagnostically.
//! Interrupt callbacks are non-reentrant and run on a private real RAM stack.
//! The native IRQ owner uses delegated CPU steps: Cause samples the physical
//! lines, but transport-owned SIF DMA9/10 never enter a raw ROM vector or get
//! acknowledged by this manager. Raw Iop::step retains hardware IRQ delivery.
//!
//! ABI references (independently implemented): PS2SDK iop/system/threadman
//! include/{thbase,thsemap,thevent}.h, sysmem/include/sysmem.h, and
//! loadcore/src/exports.tab. Firmware policy: host-owned kernel objects and
//! shared physical Sysmem; no invented guest pointers to kernel structures.
use crate::{
    Memory, MemoryError,
    iop::{Bus, Exception, Iop, StepOutcome},
    iop_heap::{AllocationMode, Block, SharedSysmem},
    iop_interrupts::{self as intr, Handler, Interrupts, Invocation},
    iop_kernel::{self as k, CallOutcome, Dispatch, Kernel, ThreadConfig, ThreadId},
    iop_linker::{self, Library, LinkError, NativeExport},
    iop_sysclib, irx,
};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
};

pub const THUNK_BASE: u32 = 0x8000;
pub const THUNK_END: u32 = 0xc000;
pub const THREAD_RETURN: u32 = 0x7ff0;
pub const MODULE_RETURN: u32 = 0x7ff8;
pub const INTERRUPT_RETURN: u32 = 0x7fe0;
pub const RPC_RETURN: u32 = 0x7fc0;
pub const DMA_CALLBACK_RETURN: u32 = 0x7fc8;
pub const VBLANK_CHILD_RETURN: u32 = 0x7fb8;
pub const ALARM_RETURN: u32 = 0x7fb0;
pub const LIBRARY_EXIT_RETURN: u32 = 0x7fa8;
pub const INTERRUPT_STACK: std::ops::Range<u32> = 0xe000..0xf000;
/// Low RAM includes thunks, ctype, the IRQ stack and native SIF tag banks.
pub const RESERVED_END: u32 = crate::iop_rpc::RPC_POOL_END;
const IDLE_PC: u32 = 0x7fd0;
const JR_RA: u32 = 0x03e0_0008;
const JR_K0: u32 = 0x0340_0008;
const RFE: u32 = 0x4200_0010;
const CLOCK_HZ: u64 = 36_864_000;

#[derive(Debug)]
pub enum Error {
    Memory(MemoryError),
    Irx(irx::IrxError),
    Link(LinkError),
    Sysclib(iop_sysclib::ImportError),
    Stdio(crate::iop_stdio::StdioError),
    Dmacman(crate::iop_dmacman::Error),
    Sifman(crate::iop_sifman::Error),
    Rpc(crate::iop_rpc::Error),
    Vblank(crate::iop_vblank::Error),
    Timrman(crate::iop_timrman::Error),
    Cdvdman(crate::iop_cdvdman::Error),
    Ioman(crate::iop_ioman::Error),
    Lifecycle(crate::iop_library_lifecycle::Error),
    Command(crate::iop_cmd::Error),
    Secrman(crate::iop_secrman::Error),
    Interrupt(intr::Error),
    Kernel(i32),
    Invalid(&'static str),
    Cpu {
        thread: ThreadId,
        outcome: StepOutcome,
    },
    Faulted,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(e) => e.fmt(f),
            Self::Irx(e) => e.fmt(f),
            Self::Link(e) => e.fmt(f),
            Self::Sysclib(e) => e.fmt(f),
            Self::Stdio(e) => e.fmt(f),
            Self::Dmacman(e) => e.fmt(f),
            Self::Sifman(e) => e.fmt(f),
            Self::Rpc(e) => e.fmt(f),
            Self::Vblank(e) => e.fmt(f),
            Self::Timrman(e) => e.fmt(f),
            Self::Cdvdman(e) => e.fmt(f),
            Self::Ioman(e) => e.fmt(f),
            Self::Lifecycle(e) => e.fmt(f),
            Self::Command(e) => e.fmt(f),
            Self::Secrman(e) => e.fmt(f),
            Self::Interrupt(e) => e.fmt(f),
            Self::Kernel(code) => write!(f, "native IOP kernel error {code}"),
            Self::Invalid(reason) => write!(f, "native IOP BIOS: {reason}"),
            Self::Cpu { thread, outcome } => write!(f, "IOP thread {thread}: {outcome:?}"),
            Self::Faulted => write!(f, "native IOP BIOS execution is stopped after a fault"),
        }
    }
}
impl std::error::Error for Error {}
impl From<MemoryError> for Error {
    fn from(e: MemoryError) -> Self {
        Self::Memory(e)
    }
}
impl From<irx::IrxError> for Error {
    fn from(e: irx::IrxError) -> Self {
        Self::Irx(e)
    }
}
impl From<LinkError> for Error {
    fn from(e: LinkError) -> Self {
        Self::Link(e)
    }
}
impl From<iop_sysclib::ImportError> for Error {
    fn from(e: iop_sysclib::ImportError) -> Self {
        Self::Sysclib(e)
    }
}
impl From<crate::iop_stdio::StdioError> for Error {
    fn from(e: crate::iop_stdio::StdioError) -> Self {
        Self::Stdio(e)
    }
}
impl From<crate::iop_dmacman::Error> for Error {
    fn from(e: crate::iop_dmacman::Error) -> Self {
        Self::Dmacman(e)
    }
}
impl From<crate::iop_sifman::Error> for Error {
    fn from(e: crate::iop_sifman::Error) -> Self {
        Self::Sifman(e)
    }
}
impl From<crate::iop_rpc::Error> for Error {
    fn from(e: crate::iop_rpc::Error) -> Self {
        Self::Rpc(e)
    }
}
impl From<crate::iop_vblank::Error> for Error {
    fn from(e: crate::iop_vblank::Error) -> Self {
        Self::Vblank(e)
    }
}
impl From<crate::iop_cdvdman::Error> for Error {
    fn from(e: crate::iop_cdvdman::Error) -> Self {
        Self::Cdvdman(e)
    }
}
impl From<crate::iop_timrman::Error> for Error {
    fn from(e: crate::iop_timrman::Error) -> Self {
        Self::Timrman(e)
    }
}
impl From<crate::iop_ioman::Error> for Error {
    fn from(e: crate::iop_ioman::Error) -> Self {
        Self::Ioman(e)
    }
}
impl From<crate::iop_library_lifecycle::Error> for Error {
    fn from(e: crate::iop_library_lifecycle::Error) -> Self {
        Self::Lifecycle(e)
    }
}
impl From<crate::iop_cmd::Error> for Error {
    fn from(e: crate::iop_cmd::Error) -> Self {
        Self::Command(e)
    }
}
impl From<crate::iop_secrman::Error> for Error {
    fn from(e: crate::iop_secrman::Error) -> Self {
        Self::Secrman(e)
    }
}
impl From<intr::Error> for Error {
    fn from(e: intr::Error) -> Self {
        Self::Interrupt(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NativeCall {
    pub library: [u8; 8],
    pub ordinal: u16,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Thunk {
    Import(NativeCall),
    ThreadReturn,
    ModuleReturn,
    InterruptReturn,
    RpcReturn,
    DmaCallbackReturn,
    VblankChildReturn,
    LibraryExitReturn,
    AlarmReturn,
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Pending {
    delay_pc: u32,
    thunk: Thunk,
}
/// A module LOADFILE could not load or start, for diagnostics: games that
/// miss something tend to ask again and again.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FailedLoad {
    /// The path asked for, or `LBbyEE` for a module in a buffer.
    pub path: String,
    /// LOADFILE's answer to the EE (a negative kernel error).
    pub result: i32,
    pub reason: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ModuleState {
    Loaded,
    Starting(ThreadId),
    Returned(i32),
    /// Entry thread stopped without returning a module-residency result.
    ExitedWithoutReturn,
}
pub type ModuleId = u32;
#[derive(Clone, Debug)]
pub struct ModuleStatus {
    pub id: ModuleId,
    pub name: Option<String>,
    pub base: u32,
    pub size: u32,
    /// Loaded image bytes, excluding the allocation's alignment padding.
    pub image_size: u32,
    pub state: ModuleState,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Module {
    id: ModuleId,
    image: iop_linker::LinkedImage,
    allocation: Block,
    state: ModuleState,
    arguments: Option<Block>,
}
#[derive(Clone, Debug, Default)]
pub struct Step {
    pub thread_id: Option<ThreadId>,
    pub instruction: Option<StepOutcome>,
    pub native_call: Option<NativeCall>,
    pub module_return: Option<(ModuleId, i32)>,
    /// A callback context uses thread_id0; this is the real selected IRQ.
    pub interrupt: Option<u32>,
    pub interrupt_return: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct InterruptFrame {
    invocation: Invocation,
    interrupted: Option<Dispatch>,
    handler: Dispatch,
    native_vblank: bool,
    /// A timer IRQ: timrman's guest handlers run one after another inside this one interrupt.
    native_timer: Option<TimerIrq>,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct TimerIrq {
    slot: usize,
    /// The CPU as the exception left it, for each handler's turn.
    template: Iop,
    waiting: VecDeque<(crate::iop_timrman::Kind, crate::iop_timrman::Callback)>,
    running: Option<crate::iop_timrman::Kind>,
    results: Vec<(crate::iop_timrman::Kind, u32)>,
}
impl TimerIrq {
    /// Start the next waiting handler on a fresh copy of the exception context; false when none is left.
    fn next(&mut self, cpu: &mut Iop) -> bool {
        *cpu = self.template.clone();
        match self.waiting.pop_front() {
            Some((kind, callback)) => {
                cpu.jump(callback.pc);
                cpu.r[4] = callback.argument;
                cpu.r[28] = callback.gp;
                cpu.r[31] = INTERRUPT_RETURN;
                self.running = Some(kind);
                true
            }
            None => {
                cpu.jump(INTERRUPT_RETURN);
                cpu.r[31] = INTERRUPT_RETURN;
                self.running = None;
                false
            }
        }
    }
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum GuestCallOwner {
    Rpc(crate::iop_rpc::Token),
    Secrman(crate::iop_secrman::Token),
    /// AddDrv's call of the driver's `init`, for this device slot.
    DeviceInit(usize),
    /// DelDrv's call of the driver's `deinit`, for this device slot.
    DeviceDeinit(usize),
}
#[derive(serde::Serialize, serde::Deserialize)]
struct GuestCallFrame {
    owner: GuestCallOwner,
    registers: [u32; 32],
    hi: u32,
    lo: u32,
    return_pc: u32,
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct RpcWait {
    token: crate::iop_rpc::Token,
    saved_v0: u32,
}
/// A SetAlarm alarm: when the IOP clock reaches `target`, `handler(argument)`
/// runs in interrupt context with the GP of the code that set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum AlarmKind {
    /// SetAlarm's: the handler's nonzero result arms it again.
    Guest,
    /// A guest function called once, in interrupt context, whatever it returns (cdvdman's
    /// callback).
    Callback,
    /// A moment of cdvdman's: no guest code, `argument` names the command that finishes.
    CdvdCommand,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Alarm {
    target: u64,
    handler: u32,
    argument: u32,
    gp: u32,
    kind: AlarmKind,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct AlarmFrame {
    alarm: Alarm,
    interrupted: Option<Dispatch>,
    handler: Dispatch,
    resume_pc: u32,
}
/// Threadman's shortest alarm or re-arm, USec2SysClock(100) in its source.
const ALARM_MIN_WAIT: u64 = 100 * CLOCK_HZ / 1_000_000;
const KE_FOUND_HANDLER: i32 = -104;
const KE_NOTFOUND_HANDLER: i32 = -105;
#[derive(serde::Serialize, serde::Deserialize)]
struct DmaCallbackFrame {
    invocation: crate::iop_sifman::CallbackInvocation,
    interrupted: Option<Dispatch>,
    handler: Dispatch,
    resume_pc: u32,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct LibraryExitJob {
    invocation: crate::iop_library_lifecycle::ExitInvocation,
    thread: ThreadId,
    returned: bool,
}

/// begin() acknowledges/masks after selecting a real pending source. Exception
/// entry is linearized at that selection: this bus retains only the already
/// sampled physical line while Iop::step performs its real CP0 transition.
/// It is used for that entry alone, never for executing a guest instruction.
struct LatchedInterrupt<'a> {
    memory: &'a mut Memory,
    pending: bool,
}
impl Bus for LatchedInterrupt<'_> {
    type Error = MemoryError;
    fn irq_pending(&self) -> bool {
        self.pending
    }
    fn read8(&mut self, a: u32) -> Result<u8, Self::Error> {
        Bus::read8(self.memory, a)
    }
    fn read16(&mut self, a: u32) -> Result<u16, Self::Error> {
        Bus::read16(self.memory, a)
    }
    fn read32(&mut self, a: u32) -> Result<u32, Self::Error> {
        Bus::read32(self.memory, a)
    }
    fn write8(&mut self, a: u32, v: u8) -> Result<(), Self::Error> {
        Bus::write8(self.memory, a, v)
    }
    fn write16(&mut self, a: u32, v: u16) -> Result<(), Self::Error> {
        Bus::write16(self.memory, a, v)
    }
    fn write32(&mut self, a: u32, v: u32) -> Result<(), Self::Error> {
        Bus::write32(self.memory, a, v)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Bios {
    kernel: Kernel,
    console: crate::iop_stdio::Console,
    sif_dma: crate::iop_sifman::Broker,
    rpc: crate::iop_rpc::Rpc,
    guest_calls: BTreeMap<ThreadId, Vec<GuestCallFrame>>,
    rpc_waits: BTreeMap<ThreadId, RpcWait>,
    sif_init_waits: BTreeMap<ThreadId, u32>,
    dma_callback: Option<DmaCallbackFrame>,
    dma_callback_active: bool,
    /// Armed alarms by target, equal targets in the order they were set.
    alarms: Vec<Alarm>,
    alarm_callback: Option<AlarmFrame>,
    /// An alarm handler runs, also while its frame is out for a step.
    alarm_active: bool,
    /// The disc the RPC services also read, for ioman's `cdrom0:` files.
    #[serde(skip)]
    disc: crate::disc_fs::SharedDisc,
    ioman: crate::iop_ioman::Ioman,
    /// The drive's clock for cdvdman's sceCdReadClock and sceCdRC, as the
    /// host gave it (the EE's CDVD RPC answers with the same).
    drive_clock: Option<[u8; 8]>,
    cdvdman: crate::iop_cdvdman::Cdvdman,
    /// cdvdman's own event flag: bit 0 is set while the drive is idle, and `sceCdSync` waits on it.
    cd_event: k::EventId,
    /// modload's SetCheckKelfPathCallback: kept, never called (no KELF
    /// loading here).
    check_kelf_path: u32,
    last_failed_load: Option<FailedLoad>,
    failed_loads: u64,
    system_status_event: k::EventId,
    vblank: crate::iop_vblank::Vblank,
    vblank_token: Option<crate::iop_vblank::Token>,
    vblank_waits: BTreeMap<ThreadId, u32>,
    /// Where a thread blocked in ReceiveMbx wants its message stored.
    mbx_waits: BTreeMap<ThreadId, u32>,
    /// The thread whose interrupt-controller enable (I_CTRL) the hardware holds now, and what the
    /// threads switched out left theirs at. A thread that disables interrupts and then waits or
    /// is preempted does not keep every other thread's interrupts off, and each starts enabled.
    i_ctrl_owner: Option<ThreadId>,
    saved_i_ctrl: BTreeMap<ThreadId, u32>,
    timrman: crate::iop_timrman::Timrman,
    lifecycle: crate::iop_library_lifecycle::Registry,
    secrman: crate::iop_secrman::Secrman,
    library_exit_phase: Option<crate::iop_library_lifecycle::Phase>,
    library_exit_job: Option<LibraryExitJob>,
    sysmem: SharedSysmem,
    libraries: Vec<Library>,
    thunks: BTreeMap<u32, Thunk>,
    pending: BTreeMap<ThreadId, Pending>,
    event_outputs: BTreeMap<ThreadId, u32>,
    delay_requests: BTreeMap<ThreadId, u32>,
    initial_args: BTreeMap<ThreadId, (u32, u32)>,
    modules: BTreeMap<ModuleId, Module>,
    module_returns: BTreeMap<ModuleId, i32>,
    thread_positions: BTreeMap<ThreadId, (u32, u32, u32)>,
    guest_libraries: BTreeMap<u32, (ModuleId, Library)>,
    next_module: ModuleId,
    /// Modules whose job one of our own services does: they have a name and an ID, to be found
    /// by it, and no image.
    native_modules: std::collections::BTreeMap<ModuleId, String>,
    faulted: bool,
    interrupts: Interrupts,
    interrupt: Option<InterruptFrame>,
    interrupt_resume_pc: u32,
    idle: Iop,
    interrupt_dispatch: u64,
}

// IOP RAM only, with explicit aliases and no MMIO/read-sensitive side effects.
fn mapped(address: u32, size: usize) -> Result<u32, Error> {
    let physical = match address {
        0..=0x007f_ffff => address,
        0x8000_0000..=0x807f_ffff | 0xa000_0000..=0xa07f_ffff => address & 0x1fff_ffff,
        _ => return Err(Error::Invalid("IOP argument is outside RAM")),
    };
    let offset = physical & 0x1f_ffff;
    if size > 0x20_0000 - offset as usize {
        return Err(Error::Invalid("IOP argument crosses a RAM mirror"));
    }
    Ok(0x1c00_0000 | offset)
}
/// The NUL-terminated string the guest passed at ADDRESS, without its NUL;
/// LIMIT bytes at most, including the NUL.
fn c_string(memory: &Memory, address: u32, limit: usize) -> Result<Vec<u8>, Error> {
    let start = mapped(address, 1)?;
    let room = 0x20_0000 - (start & 0x1f_ffff) as usize;
    let bytes = memory.read(start, limit.min(room))?;
    let end = bytes
        .iter()
        .position(|&b| b == 0)
        .ok_or(Error::Invalid("IOP string has no NUL within its limit"))?;
    Ok(bytes[..end].to_vec())
}
fn read_words<const N: usize>(memory: &Memory, address: u32) -> Result<[u32; N], Error> {
    if address & 3 != 0 {
        return Err(Error::Invalid("unaligned IOP argument"));
    }
    let bytes = memory.read(mapped(address, N * 4)?, N * 4)?;
    Ok(std::array::from_fn(|i| {
        u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
    }))
}
fn write_words(memory: &mut Memory, address: u32, words: &[u32]) -> Result<(), Error> {
    if address & 3 != 0 {
        return Err(Error::Invalid("unaligned IOP output"));
    }
    let target = mapped(address, words.len() * 4)?;
    let bytes: Vec<u8> = words.iter().flat_map(|v| v.to_le_bytes()).collect();
    memory.load(target, &bytes)?;
    Ok(())
}
fn code(result: Result<(), i32>) -> u32 {
    result.err().unwrap_or(0) as u32
}

impl Bios {
    /// Install our own executable import entries. The caller reserves low RAM
    /// and shares this exact Sysmem handle with every native allocator user.
    pub fn new(memory: &mut Memory, sysmem: SharedSysmem) -> Result<Self, Error> {
        if sysmem.snapshot().start < RESERVED_END {
            return Err(Error::Invalid("Sysmem overlaps BIOS reserved RAM"));
        }
        let mut kernel = Kernel::new();
        let system_status_event = kernel
            .create_event(k::EA_MULTI, 0, 0)
            .map_err(Error::Kernel)?;
        let cd_event = kernel
            .create_event(k::EA_MULTI, 0, 1)
            .map_err(Error::Kernel)?;
        let vblank = crate::iop_vblank::Vblank::new(&mut kernel)?;
        let mut bios = Self {
            kernel,
            console: crate::iop_stdio::Console::default(),
            sif_dma: crate::iop_sifman::Broker::new(),
            rpc: crate::iop_rpc::Rpc::new(),
            guest_calls: BTreeMap::new(),
            rpc_waits: BTreeMap::new(),
            sif_init_waits: BTreeMap::new(),
            dma_callback: None,
            dma_callback_active: false,
            alarms: Vec::new(),
            alarm_callback: None,
            alarm_active: false,
            disc: Default::default(),
            ioman: crate::iop_ioman::Ioman::new(),
            drive_clock: None,
            cdvdman: crate::iop_cdvdman::Cdvdman::new(),
            cd_event,
            check_kelf_path: 0,
            last_failed_load: None,
            failed_loads: 0,
            system_status_event,
            vblank,
            vblank_token: None,
            vblank_waits: BTreeMap::new(),
            mbx_waits: BTreeMap::new(),
            i_ctrl_owner: None,
            saved_i_ctrl: BTreeMap::new(),
            timrman: crate::iop_timrman::Timrman::new(),
            lifecycle: crate::iop_library_lifecycle::Registry::new(),
            secrman: crate::iop_secrman::Secrman::new(sysmem.clone()),
            library_exit_phase: None,
            library_exit_job: None,
            sysmem,
            libraries: Vec::new(),
            thunks: BTreeMap::new(),
            pending: BTreeMap::new(),
            event_outputs: BTreeMap::new(),
            delay_requests: BTreeMap::new(),
            initial_args: BTreeMap::new(),
            modules: BTreeMap::new(),
            module_returns: BTreeMap::new(),
            thread_positions: BTreeMap::new(),
            guest_libraries: BTreeMap::new(),
            next_module: 1,
            native_modules: Default::default(),
            faulted: false,
            interrupts: Interrupts::new(),
            interrupt: None,
            interrupt_resume_pc: IDLE_PC,
            idle: {
                let mut cpu = Iop::new(IDLE_PC);
                cpu.status = 0x401;
                cpu
            },
            interrupt_dispatch: !(1u64 << 0x2a | 1u64 << 0x2b),
        };
        // Hybrid ownership: IopHle retains SIF0/1 DMA children 9/10. A stale
        // transport flag must neither be acknowledged here nor starve modules.
        bios.interrupts.disable_dispatch(0x2a)?;
        bios.interrupts.disable_dispatch(0x2b)?;
        bios.interrupts
            .register(0, 1, Handler::Native(intr::NativeToken::VBLANK_START), 0)?;
        bios.interrupts
            .register(11, 1, Handler::Native(intr::NativeToken::VBLANK_END), 0)?;
        bios.interrupts.enable(memory, 0)?;
        bios.interrupts.enable(memory, 11)?;
        bios.thunks.insert(THREAD_RETURN, Thunk::ThreadReturn);
        bios.thunks.insert(MODULE_RETURN, Thunk::ModuleReturn);
        bios.thunks.insert(INTERRUPT_RETURN, Thunk::InterruptReturn);
        bios.thunks.insert(RPC_RETURN, Thunk::RpcReturn);
        bios.thunks
            .insert(DMA_CALLBACK_RETURN, Thunk::DmaCallbackReturn);
        bios.thunks
            .insert(VBLANK_CHILD_RETURN, Thunk::VblankChildReturn);
        bios.thunks
            .insert(LIBRARY_EXIT_RETURN, Thunk::LibraryExitReturn);
        bios.thunks.insert(ALARM_RETURN, Thunk::AlarmReturn);
        bios.add_library(
            *b"sysclib\0",
            0x101,
            &[
                6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28,
                29, 30, 31, 32, 33, 34, 36, 38, 40, 41,
            ],
        )?;
        bios.add_library(*b"stdio\0\0\0", 0x103, &[4])?;
        bios.add_library(*b"sifman\0\0", 0x101, &[5, 7, 8, 29, 32])?;
        bios.add_library(
            *b"sifcmd\0\0",
            0x101,
            &[
                4, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 28,
            ],
        )?;
        bios.add_library(
            *b"dmacman\0",
            crate::iop_dmacman::VERSION,
            crate::iop_dmacman::ORDINALS,
        )?;
        // Our boot installs a native console sink for Kprintf. PS2SDK's
        // SYSMEM otherwise returns zero with no handler; this is our explicit
        // firmware policy, not an alias for the unimplemented KprintfSet15.
        bios.add_library(*b"sysmem\0\0", 0x101, &[4, 5, 6, 7, 8, 9, 10, 14])?;
        bios.add_library(
            *b"thbase\0\0",
            0x102,
            &[
                4, 5, 6, 8, 9, 10, 11, 14, 15, 16, 17, 18, 19, 20, 22, 23, 24, 25, 26, 27, 28, 29,
                30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47,
            ],
        )?;
        bios.add_library(*b"thsemap\0", 0x101, &[4, 5, 6, 7, 8, 9, 11, 12])?;
        bios.add_library(*b"thevent\0", 0x101, &[4, 5, 6, 7, 8, 9, 10, 11, 13, 14])?;
        bios.add_library(*b"thmsgbx\0", 0x101, &[4, 5, 6, 7, 8, 9, 11, 12])?;
        bios.add_library(
            *b"intrman\0",
            0x102,
            &[4, 5, 6, 7, 8, 9, 15, 16, 17, 18, 23, 24],
        )?;
        bios.add_library(*b"loadcore", 0x103, &[4, 5, 6, 7, 27])?;
        bios.add_library(
            *b"vblank\0\0",
            crate::iop_vblank::VERSION,
            crate::iop_vblank::ORDINALS,
        )?;
        bios.add_library(
            *b"timrman\0",
            crate::iop_timrman::VERSION,
            crate::iop_timrman::ORDINALS,
        )?;
        bios.add_library(*b"secrman\0", 0x103, &[4, 5, 6])?;
        bios.add_library(
            *b"ioman\0\0\0",
            crate::iop_ioman::VERSION,
            crate::iop_ioman::ORDINALS,
        )?;
        // SetCheckKelfPathCallback.
        bios.add_library(*b"modload\0", 0x107, &[13])?;
        bios.add_library(
            *b"cdvdman\0",
            crate::iop_cdvdman::VERSION,
            &[
                crate::iop_cdvdman::ORDINALS,
                crate::iop_cdvdman::RETURN_ZERO,
            ]
            .concat(),
        )?;
        for (&address, &thunk) in &bios.thunks {
            write_words(
                memory,
                address,
                &if matches!(
                    thunk,
                    Thunk::InterruptReturn | Thunk::DmaCallbackReturn | Thunk::AlarmReturn
                ) {
                    [JR_K0, RFE]
                } else if matches!(thunk, Thunk::RpcReturn | Thunk::VblankChildReturn) {
                    [JR_K0, 0]
                } else {
                    [JR_RA, 0]
                },
            )?;
        }
        write_words(memory, IDLE_PC, &[0x0800_0000 | IDLE_PC >> 2, 0])?;
        memory.load(
            mapped(INTERRUPT_STACK.start, INTERRUPT_STACK.len())?,
            &vec![0; INTERRUPT_STACK.len()],
        )?;
        iop_sysclib::initialize(memory)?;
        bios.rpc.initialize(memory)?;
        memory.iop_hardware.invalidate_instruction_cache();
        Ok(bios)
    }
    fn add_library(&mut self, name: [u8; 8], version: u16, ordinals: &[u16]) -> Result<(), Error> {
        let mut exports = Vec::new();
        for &ordinal in ordinals {
            let address = self
                .thunks
                .range(THUNK_BASE..THUNK_END)
                .next_back()
                .map_or(THUNK_BASE, |(&a, _)| a + 8);
            if address + 8 > THUNK_END {
                return Err(Error::Invalid("native thunk table full"));
            }
            self.thunks.insert(
                address,
                Thunk::Import(NativeCall {
                    library: name,
                    ordinal,
                }),
            );
            exports.push(NativeExport {
                ordinal,
                address,
                token: address,
            });
        }
        self.libraries
            .push(Library::native(name, version, &exports)?);
        Ok(())
    }
    pub fn kernel(&self) -> &Kernel {
        &self.kernel
    }
    pub fn vblank(&self) -> &crate::iop_vblank::Vblank {
        &self.vblank
    }
    pub fn system_status_event(&self) -> k::EventId {
        self.system_status_event
    }
    pub(crate) fn has_library_exits(&self) -> bool {
        self.lifecycle.has_exit_functions()
    }
    pub fn system_status_bits(&self) -> u32 {
        self.kernel
            .event_status(self.system_status_event)
            .map_or(0, |s| s.current)
    }
    fn native_buffer_references(&self, address: u32, size: u32) -> bool {
        self.vblank.references_range(address, size)
            || self.secrman.references_range(address, size)
            || self.lifecycle.active_exit_references_range(address, size)
    }
    /// Advance only real library-exit bookkeeping. false means the selected
    /// guest thread must still execute; the owner supplies the IOP clocks.
    pub(crate) fn library_exit_progress(
        &mut self,
        memory: &mut Memory,
        phase: crate::iop_library_lifecycle::Phase,
    ) -> Result<bool, Error> {
        // RESET can arrive while a real guest IRQ callback is still running.
        // Finish that entire exception frame before mutating the exit plan or
        // allowing the caller to disable hardware interrupts for the DI pass.
        if self.in_interrupt() {
            return Ok(false);
        }
        if self.library_exit_phase.is_none() {
            self.lifecycle.begin_exit_plan(phase)?;
            self.library_exit_phase = Some(phase);
        } else if self.library_exit_phase != Some(phase) {
            return Err(Error::Invalid(
                "reboot exit phase changed before completion",
            ));
        }
        if let Some(job) = &self.library_exit_job {
            if !job.returned {
                if self
                    .kernel
                    .thread_status(job.thread)
                    .map_or(true, |s| s.state == k::ThreadState::Dormant)
                {
                    return Err(Error::Invalid(
                        "library exit thread stopped without returning",
                    ));
                }
                return Ok(false);
            }
            let job = self.library_exit_job.take().unwrap();
            self.lifecycle.finish_exit(job.invocation)?;
        }
        if let Some(invocation) = self.lifecycle.next_exit(memory)? {
            let thread = self.create_thread(
                memory,
                ThreadConfig {
                    entry: invocation.pc,
                    gp: invocation.gp,
                    stack_base: 0,
                    stack_size: 4096,
                    priority: 1,
                    attr: k::TH_C,
                    option: 0,
                },
            )?;
            self.kernel
                .start_thread(thread, invocation.argument, LIBRARY_EXIT_RETURN)
                .map_err(Error::Kernel)?;
            self.thread_positions.insert(
                thread,
                (
                    invocation.pc,
                    invocation.pc.wrapping_add(4),
                    LIBRARY_EXIT_RETURN,
                ),
            );
            self.library_exit_job = Some(LibraryExitJob {
                invocation,
                thread,
                returned: false,
            });
            return Ok(false);
        }
        self.library_exit_phase = None;
        Ok(true)
    }
    pub(crate) fn set_system_status(&mut self, bits: u32) -> Result<(), Error> {
        self.kernel
            .set_event(self.system_status_event, bits)
            .map_err(Error::Kernel)
    }
    pub fn console(&self) -> &crate::iop_stdio::Console {
        &self.console
    }
    pub fn drain_console(&mut self) -> Vec<u8> {
        self.console.drain()
    }
    pub fn sif_dma(&self) -> &crate::iop_sifman::Broker {
        &self.sif_dma
    }
    pub(crate) fn complete_sif_init(&mut self) -> Result<(), Error> {
        if self.sif_dma.check_init() != 0 {
            return Ok(());
        }
        self.sif_dma.complete_init();
        let waiters = self.sif_init_waits.keys().copied().collect();
        self.wake_rpc_threads(waiters)
    }
    pub fn rpc(&self) -> &crate::iop_rpc::Rpc {
        &self.rpc
    }
    pub(crate) fn rpc_mut(&mut self) -> &mut crate::iop_rpc::Rpc {
        &mut self.rpc
    }
    pub(crate) fn enqueue_sif_dma(
        &mut self,
        descriptors: &[crate::iop_sifman::Descriptor],
    ) -> Result<u32, Error> {
        Ok(self.sif_dma.enqueue(descriptors)?)
    }
    pub(crate) fn wake_rpc_threads(&mut self, threads: Vec<u32>) -> Result<(), Error> {
        for id in threads {
            self.kernel
                .wakeup_thread_interrupt(id)
                .map_err(Error::Kernel)?;
        }
        Ok(())
    }
    pub(crate) fn accept_rpc_call(
        &mut self,
        memory: &mut Memory,
        call: &crate::sif_rpc::RpcCall,
    ) -> Result<crate::iop_rpc::Accept, Error> {
        let accepted = self.rpc.accept_call(memory, call)?;
        if let crate::iop_rpc::Accept::Accepted {
            wake_thread: Some(id),
        } = accepted
        {
            self.wake_rpc_threads(vec![id])?;
        }
        Ok(accepted)
    }
    pub(crate) fn accept_rpc_end(
        &mut self,
        memory: &mut Memory,
        packet: &[u8],
    ) -> Result<(), Error> {
        let result = self.rpc.accept_end(memory, packet)?;
        self.wake_rpc_threads(result.wake_threads)
    }
    pub(crate) fn observe_sif_dma(&mut self, memory: &Memory) -> Result<(), Error> {
        self.sif_dma.observe(memory)?;
        Ok(())
    }
    /// The command/RPC owner calls this after observing both DMA owners.
    /// Standalone Bios::step executes imports but does not advance devices.
    pub(crate) fn start_sif_dma(
        &mut self,
        memory: &mut Memory,
        external_busy: bool,
    ) -> Result<bool, Error> {
        if self.in_interrupt() {
            return Ok(false);
        }
        Ok(self.sif_dma.start_next(memory, external_busy)?)
    }
    pub(crate) fn cancel_sif_dma(&mut self, memory: &mut Memory) -> Result<(), Error> {
        self.sif_dma.cancel(memory)?;
        self.secrman.cancel_all()?;
        let _ = self.kernel.clear_event(self.system_status_event, 0);
        // This is the firmware-generation teardown, called before whole-link
        // FIFO/RAM reset. No abandoned RPC job or callback is completed.
        self.rpc = crate::iop_rpc::Rpc::new();
        self.guest_calls.clear();
        self.rpc_waits.clear();
        self.sif_init_waits.clear();
        self.vblank_waits.clear();
        self.mbx_waits.clear();
        self.saved_i_ctrl.clear();
        self.i_ctrl_owner = None;
        self.dma_callback = None;
        self.dma_callback_active = false;
        self.pending.remove(&0);
        Ok(())
    }
    pub fn work_pending(&self) -> bool {
        self.interrupt.is_some()
            || self.dma_callback.is_some()
            || self.sif_dma.callbacks_pending()
            || self
                .event_outputs
                .keys()
                .any(|&id| self.kernel.thread_state(id) == Some(k::ThreadState::Ready))
            || self.kernel.next_deadline().is_some()
            || !self.alarms.is_empty()
            || self.alarm_callback.is_some()
            || self.kernel.has_runnable_thread()
    }
    pub(crate) fn reconnect_sysmem(&mut self) {
        self.secrman.heap = self.sysmem.clone();
    }

    /// Shares the mounted disc with the BIOS (IopHle does this at boot).
    pub fn set_disc(&mut self, disc: crate::disc_fs::SharedDisc) {
        self.disc = disc;
    }
    /// LOADFILE notes each module it could not load or start.
    pub fn note_failed_load(&mut self, failed: FailedLoad) {
        self.failed_loads += 1;
        self.last_failed_load = Some(failed);
    }
    /// The latest module LOADFILE could not load or start, and how many failed.
    pub fn failed_loads(&self) -> (Option<&FailedLoad>, u64) {
        (self.last_failed_load.as_ref(), self.failed_loads)
    }
    /// The drive's clock in sceCdCLOCK's BCD bytes (IopHle sets it at boot).
    /// The host's CD drive, shared with the EE's RPC services (IopHle does this at boot).
    pub fn set_drive(&mut self, drive: Option<crate::cdvd_hle::Drive>) {
        self.cdvdman.set_drive(drive);
    }
    pub fn set_drive_clock(&mut self, clock: Option<[u8; 8]>) {
        self.drive_clock = clock;
    }
    pub fn next_alarm(&self) -> Option<u64> {
        self.alarms.first().map(|a| a.target)
    }
    /// Number of idle BIOS steps before a delay expires or an alarm fires.
    /// The caller bounds this by external device edges. Even a switch into
    /// idle needs one real step, to restore I_CTRL and resample IRQ lines.
    pub(crate) fn idle_ticks(&self, memory: &Memory) -> u64 {
        if self.faulted
            || self.kernel.needs_reap
            || self.i_ctrl_owner.is_some()
            || self.interrupt.is_some()
            || self.dma_callback.is_some()
            || self.alarm_callback.is_some()
            || self.kernel.has_runnable_thread()
            || self.idle.cause & 0x700 != 0
            || Bus::irq_pending(memory)
            || self.kernel.event_wait_changed
        {
            return 0;
        }
        let now = self.kernel.now();
        let deadline = self
            .kernel
            .next_deadline()
            .into_iter()
            .chain(self.next_alarm())
            .min();
        deadline.map_or(u64::MAX - now, |t| t.saturating_sub(now).saturating_sub(1))
    }
    pub fn sysmem(&self) -> SharedSysmem {
        self.sysmem.clone()
    }
    pub fn ioman(&self) -> &crate::iop_ioman::Ioman {
        &self.ioman
    }
    pub fn ioman_mut(&mut self) -> &mut crate::iop_ioman::Ioman {
        &mut self.ioman
    }
    pub fn in_interrupt(&self) -> bool {
        self.interrupts.in_interrupt() || self.dma_callback_active || self.alarm_active
    }
    fn sif_callback_pending(&self, memory: &Memory) -> bool {
        self.sif_dma.callbacks_pending() && Self::sif_callback_line(memory)
    }
    fn sif_callback_line(memory: &Memory) -> bool {
        Bus::irq_pending(memory)
            && memory.iop_hardware.interrupt_status & memory.iop_hardware.interrupt_mask & 8 != 0
            && memory.iop_hardware.dma.read(0x1f80_1574).unwrap() & (1 << 26) != 0
    }
    pub fn interrupts(&self) -> &Interrupts {
        &self.interrupts
    }
    /// A clock-pump hint when all guest threads are blocked. Ownership excludes
    /// transport DMA9/10 even while their physical shared IRQ remains asserted.
    pub fn interrupt_pending(&self, memory: &Memory) -> bool {
        if self.in_interrupt() {
            return true;
        }
        if self.sif_callback_pending(memory) {
            return true;
        }
        if memory.iop_hardware.interrupt_control & 1 == 0 {
            return false;
        }
        let mut pending = memory.iop_hardware.interrupt_status
            & memory.iop_hardware.interrupt_mask
            & self.interrupt_dispatch as u32;
        let dma = &memory.iop_hardware.dma;
        let first = dma.read(0x1f80_10f4).unwrap();
        let second = dma.read(0x1f80_1574).unwrap();
        let children =
            ((u64::from(first >> 24 & 0x7f)) << 32) | ((u64::from(second >> 24 & 0x3f)) << 40);
        if children & self.interrupt_dispatch == 0
            && !(first & (1 << 15) != 0 && self.interrupt_dispatch & (1u64 << 0x27) != 0)
        {
            pending &= !8;
        }
        pending != 0
    }
    pub fn libraries(&self) -> &[Library] {
        &self.libraries
    }
    pub fn native_target(&self, name: [u8; 8], ordinal: u16) -> Option<u32> {
        self.libraries
            .iter()
            .find(|l| l.name() == name)?
            .target(ordinal)
            .map(|t| t.address)
    }
    pub fn advance_ticks(&mut self, ticks: u64) -> Result<(), Error> {
        self.kernel
            .advance_ticks(ticks)
            .map_err(|_| Error::Invalid("IOP clock overflow"))
    }
    pub fn wakeup_thread(&mut self, id: ThreadId) -> Result<(), i32> {
        self.kernel.wakeup_thread(id)
    }
    pub fn signal_semaphore(&mut self, id: u32) -> Result<(), i32> {
        self.kernel.signal_semaphore(id)
    }
    pub fn set_event(&mut self, id: u32, bits: u32) -> Result<(), i32> {
        self.kernel.set_event(id, bits)
    }

    /// Allocate a real high-end stack, initialize it according to its flags,
    /// and create a dormant kernel thread. No entry is executed here.
    pub fn create_thread(
        &mut self,
        memory: &mut Memory,
        mut config: ThreadConfig,
    ) -> Result<ThreadId, Error> {
        mapped(config.entry, 4)?;
        // Validate before allocation; stack_base is owned by this BIOS.
        if config.entry & 3 != 0 {
            return Err(Error::Kernel(k::KE_ILLEGAL_ENTRY));
        }
        if config.stack_size < 0x130 {
            return Err(Error::Kernel(k::KE_ILLEGAL_STACK_SIZE));
        }
        if config.priority > 126 {
            return Err(Error::Kernel(k::KE_ILLEGAL_PRIORITY));
        }
        if config.attr
            & !(k::TH_ASM | k::TH_C | k::TH_UMODE | k::TH_NO_FILLSTACK | k::TH_CLEAR_STACK)
            != 0
        {
            return Err(Error::Kernel(k::KE_ILLEGAL_ATTR));
        }
        let stack = self
            .sysmem
            .allocate_block(AllocationMode::Last, config.stack_size)
            .ok_or(Error::Kernel(k::KE_NO_MEMORY))?;
        config.stack_base = stack.address;
        config.stack_size = stack.size;
        let result = self.kernel.create_thread(config);
        let id = match result {
            Ok(id) => id,
            Err(e) => {
                self.sysmem.free(stack.address);
                return Err(Error::Kernel(e));
            }
        };
        self.thread_positions
            .insert(id, (config.entry, config.entry.wrapping_add(4), 0));
        if config.attr & k::TH_NO_FILLSTACK == 0 {
            memory.load(
                mapped(stack.address, (stack.size - 0x30) as usize)?,
                &vec![0xff; (stack.size - 0x30) as usize],
            )?;
        }
        Ok(id)
    }
    pub fn start_thread(&mut self, id: ThreadId, arg: u32) -> Result<(), Error> {
        self.kernel
            .start_thread(id, arg, THREAD_RETURN)
            .map_err(Error::Kernel)?;
        self.cancel_native_thread(id)?;
        self.guest_calls.remove(&id);
        self.rpc_waits.remove(&id);
        self.sif_init_waits.remove(&id);
        self.vblank_waits.remove(&id);
        self.mbx_waits.remove(&id);
        self.pending.remove(&id);
        self.event_outputs.remove(&id);
        self.delay_requests.remove(&id);
        self.initial_args.remove(&id);
        let entry = self
            .kernel
            .thread_status(id)
            .map_err(Error::Kernel)?
            .config
            .entry;
        self.thread_positions
            .insert(id, (entry, entry.wrapping_add(4), THREAD_RETURN));
        Ok(())
    }
    fn reap(&mut self, memory: &mut Memory) -> Result<(), Error> {
        let ended: std::collections::BTreeSet<_> = self
            .rpc_waits
            .keys()
            .chain(self.guest_calls.keys())
            .chain(self.sif_init_waits.keys())
            .copied()
            .filter(|&id| {
                self.kernel
                    .thread_status(id)
                    .map_or(true, |s| s.state == k::ThreadState::Dormant)
            })
            .collect();
        for id in ended {
            self.cancel_native_thread(id)?;
            self.guest_calls.remove(&id);
            self.rpc_waits.remove(&id);
            self.sif_init_waits.remove(&id);
        }
        for module in self.modules.values_mut() {
            if let ModuleState::Starting(id) = module.state
                && self
                    .kernel
                    .thread_status(id)
                    .map_or(true, |s| s.state == k::ThreadState::Dormant)
            {
                if module
                    .arguments
                    .is_some_and(|args| self.sif_dma.references_range(args.address, args.size))
                {
                    return Err(Error::Invalid(
                        "module arguments still have live DMA sources",
                    ));
                }
                if module
                    .arguments
                    .is_some_and(|args| self.rpc.references_range(args.address, args.size))
                {
                    return Err(Error::Invalid(
                        "module arguments still have live RPC references",
                    ));
                }
                if module.arguments.is_some_and(|args| {
                    self.vblank.references_range(args.address, args.size)
                        || self.secrman.references_range(args.address, args.size)
                }) {
                    return Err(Error::Invalid(
                        "module arguments still have native callback references",
                    ));
                }
                module.state = ModuleState::ExitedWithoutReturn;
                if let Some(arguments) = module.arguments.take()
                    && self.sysmem.free(arguments.address) != 0
                {
                    return Err(Error::Invalid("module arguments are not owned"));
                }
            }
        }
        while let Some(config) = self.kernel.take_deleted_thread() {
            if self
                .sif_dma
                .references_range(config.stack_base, config.stack_size)
            {
                return Err(Error::Invalid(
                    "deleted thread stack still has live DMA sources",
                ));
            }
            if self
                .rpc
                .references_range(config.stack_base, config.stack_size)
            {
                return Err(Error::Invalid(
                    "deleted thread stack still has live RPC references",
                ));
            }
            if self.native_buffer_references(config.stack_base, config.stack_size) {
                return Err(Error::Invalid(
                    "deleted thread stack still has native callback references",
                ));
            }
            if config.attr & k::TH_CLEAR_STACK != 0 {
                memory.load(
                    mapped(config.stack_base, config.stack_size as usize)?,
                    &vec![0; config.stack_size as usize],
                )?;
            }
            if self.sysmem.free(config.stack_base) != 0 {
                return Err(Error::Invalid("deleted thread stack is not owned"));
            }
        }
        let alive = |id: &ThreadId| {
            self.kernel
                .thread_status(*id)
                .is_ok_and(|s| s.state != k::ThreadState::Dormant)
        };
        self.pending.retain(|id, _| alive(id));
        self.event_outputs.retain(|id, _| alive(id));
        self.delay_requests.retain(|id, _| alive(id));
        self.initial_args.retain(|id, _| alive(id));
        self.vblank_waits.retain(|id, _| alive(id));
        self.mbx_waits.retain(|id, _| alive(id));
        self.saved_i_ctrl.retain(|id, _| alive(id));
        self.thread_positions.retain(|id, _| alive(id));
        self.kernel.needs_reap = false;
        Ok(())
    }
    pub fn module_status(&self, id: ModuleId) -> Option<ModuleStatus> {
        if let Some(name) = self.native_modules.get(&id) {
            return Some(ModuleStatus {
                id,
                name: Some(name.clone()),
                base: 0,
                size: 0,
                image_size: 0,
                state: ModuleState::Returned(2),
            });
        }
        self.modules.get(&id).map(|m| ModuleStatus {
            id: m.id,
            name: m.image.image().module.name.clone(),
            base: m.image.image().base,
            size: m.allocation.size,
            image_size: m.image.image().bytes.len() as u32,
            state: m.state,
        })
    }
    /// A module a game loads whose work our own service does (the drive's stream, for one): it is
    /// not run, and answers to its name as a resident module that returned 2.
    pub fn load_native_module(&mut self, name: &str) -> Result<ModuleId, Error> {
        let id = self.next_module;
        self.next_module = id
            .checked_add(1)
            .filter(|&n| n <= i32::MAX as u32)
            .ok_or(Error::Invalid("module ID space exhausted"))?;
        self.native_modules.insert(id, name.to_owned());
        Ok(id)
    }
    /// Owned snapshots include images loaded directly by the host as well as
    /// by a service. `.size` is ownership; `.image_size` is the searchable image.
    pub fn module_statuses(&self) -> impl Iterator<Item = ModuleStatus> + '_ {
        let mut ids: Vec<ModuleId> = self
            .modules
            .keys()
            .chain(self.native_modules.keys())
            .copied()
            .collect();
        ids.sort_unstable();
        ids.into_iter().map(|id| self.module_status(id).unwrap())
    }
    /// Actual entry return, including after a NO_RESIDENT image is released.
    /// A receipt is historical completion, not a resident/searchable module.
    pub fn module_return(&self, id: ModuleId) -> Option<i32> {
        self.module_returns.get(&id).copied()
    }
    /// A service may acknowledge a receipt after publishing its real reply.
    pub fn take_module_return(&mut self, id: ModuleId) -> Option<i32> {
        self.module_returns.remove(&id)
    }

    fn release_nonresident(
        &mut self,
        memory: &mut Memory,
        id: ModuleId,
        entry_thread: ThreadId,
    ) -> Result<(), Error> {
        let module = &self.modules[&id];
        let base = module.allocation.address;
        let end = base + module.allocation.size;
        let refers = |address: u32| {
            mapped(address, 1).is_ok_and(|p| {
                let p = p & 0x1f_ffff;
                p >= base && p < end
            })
        };
        if self.modules.iter().any(|(&other,m)|other!=id && m.image.resolutions().iter().any(|r|matches!(r.target.kind,iop_linker::TargetKind::Guest{module_base,..} if module_base==base))){
            return Err(Error::Invalid("NO_RESIDENT image still has linked clients"));
        }
        for thread in self.kernel.thread_ids().filter(|&t| t != entry_thread) {
            let status = self.kernel.thread_status(thread).map_err(Error::Kernel)?;
            if refers(status.config.entry)
                || refers(status.config.gp)
                || (status.state != k::ThreadState::Dormant
                    && self
                        .thread_positions
                        .get(&thread)
                        .is_some_and(|&(pc, next, ra)| refers(pc) || refers(next) || refers(ra)))
            {
                return Err(Error::Invalid(
                    "NO_RESIDENT image still has thread references",
                ));
            }
        }
        if (0..64)
            .filter_map(|irq| self.interrupts.handler(irq))
            .any(|r| matches!(r.handler,Handler::Guest{pc,gp} if refers(pc)||refers(gp)))
        {
            return Err(Error::Invalid(
                "NO_RESIDENT image still has interrupt callbacks",
            ));
        }
        if self.sif_dma.references_range(base, module.allocation.size) {
            return Err(Error::Invalid(
                "NO_RESIDENT image still has live DMA sources",
            ));
        }
        if self.rpc.references_range(base, module.allocation.size)
            || self
                .guest_calls
                .values()
                .flatten()
                .any(|f| refers(f.return_pc) || refers(f.registers[28]) || refers(f.registers[31]))
        {
            return Err(Error::Invalid(
                "NO_RESIDENT image still has live RPC references",
            ));
        }
        if self.vblank.references_range(base, module.allocation.size)
            || self.secrman.references_range(base, module.allocation.size)
            || self
                .lifecycle
                .active_exit_references_range(base, module.allocation.size)
        {
            return Err(Error::Invalid(
                "NO_RESIDENT image still has native callback or exit references",
            ));
        }
        if self.sysmem.query_block_top_address(base) != base
            || self.sysmem.query_block_size(base) != module.allocation.size
        {
            return Err(Error::Invalid("NO_RESIDENT allocation is not owned"));
        }
        // All patches are within a verified loaded IOP RAM image. Restore only
        // its imports; a live external client was rejected above, not left
        // pointing to freed code or changed into a successful JR-RA fallback.
        let mut patches = Vec::new();
        for import in &module.image.image().imports {
            let address = mapped(import.address + 10, 2)?;
            memory.read(address, 2)?;
            patches.push((address, (import.flags & !7).to_le_bytes().to_vec()));
            for stub in &import.stubs {
                let address = mapped(stub.address, 4)?;
                memory.read(address, 4)?;
                patches.push((address, JR_RA.to_le_bytes().to_vec()));
            }
        }
        let owned_libraries: Vec<_> = self
            .guest_libraries
            .iter()
            .filter(|(_, (owner, _))| *owner == id)
            .map(|(&address, (_, l))| (address, l.name(), l.version()))
            .collect();
        for (address, bytes) in patches {
            memory.load(address, &bytes)?;
        }
        for (address, name, version) in owned_libraries {
            self.libraries
                .retain(|l| l.name() != name || l.version() != version);
            self.guest_libraries.remove(&address);
            self.lifecycle.release(address);
        }
        self.modules.remove(&id);
        if self.sysmem.free(base) != 0 {
            return Err(Error::Invalid("NO_RESIDENT allocation release failed"));
        }
        memory.iop_hardware.invalidate_instruction_cache();
        Ok(())
    }
    /// Allocate, relocate and completely resolve imports before publishing any
    /// image bytes. Loading alone does not start code or register its exports.
    pub fn load_module(&mut self, memory: &mut Memory, bytes: &[u8]) -> Result<ModuleId, Error> {
        let size = irx::image_size(bytes)?;
        let allocation = self
            .sysmem
            .allocate_block(AllocationMode::First, size)
            .ok_or(Error::Kernel(k::KE_NO_MEMORY))?;
        let result = (|| {
            let image = irx::load(bytes, allocation.address)?;
            let linked = iop_linker::link(&image, &self.libraries)?;
            let id = self.next_module;
            let next = id
                .checked_add(1)
                .filter(|&n| n <= i32::MAX as u32)
                .ok_or(Error::Invalid("module ID space exhausted"))?;
            memory.load(
                mapped(image.base, linked.image().bytes.len())?,
                &linked.image().bytes,
            )?;
            memory.iop_hardware.invalidate_instruction_cache();
            self.modules.insert(
                id,
                Module {
                    id,
                    image: linked,
                    allocation,
                    state: ModuleState::Loaded,
                    arguments: None,
                },
            );
            self.next_module = next;
            Ok(id)
        })();
        if result.is_err() {
            self.sysmem.free(allocation.address);
        }
        result
    }
    /// Start `_start(argc,argv)` on a real kernel thread. Entry stack size and
    /// priority are our BIOS policy (2KiB / 32), not a firmware identity claim.
    pub fn start_module(
        &mut self,
        memory: &mut Memory,
        id: ModuleId,
        args: &[&[u8]],
    ) -> Result<ThreadId, Error> {
        let module = self
            .modules
            .get(&id)
            .ok_or(Error::Invalid("unknown module ID"))?;
        if module.state != ModuleState::Loaded {
            return Err(Error::Invalid("module was already started"));
        }
        if args.len() > 16 || args.iter().any(|a| a.contains(&0)) {
            return Err(Error::Invalid("invalid module argument list"));
        }
        let size = args
            .iter()
            .try_fold((args.len() + 1) * 4, |n, a| n.checked_add(a.len() + 1))
            .filter(|&s| s <= 4096)
            .ok_or(Error::Invalid("module arguments exceed 4KiB"))?;
        let config = ThreadConfig {
            entry: module.image.image().entry,
            gp: module.image.image().gp,
            stack_base: 0,
            stack_size: 2048,
            priority: 32,
            attr: k::TH_C,
            option: 0,
        };
        let arguments = if args.is_empty() {
            None
        } else {
            Some(
                self.sysmem
                    .allocate_block(AllocationMode::First, size as u32)
                    .ok_or(Error::Kernel(k::KE_NO_MEMORY))?,
            )
        };
        let thread = match self.create_thread(memory, config) {
            Ok(t) => t,
            Err(e) => {
                if let Some(a) = arguments {
                    self.sysmem.free(a.address);
                }
                return Err(e);
            }
        };
        let argv = arguments.map_or(0, |b| b.address);
        if let Some(block) = arguments {
            let mut data = vec![0; size];
            let mut at = (args.len() + 1) * 4;
            for (i, arg) in args.iter().enumerate() {
                data[i * 4..i * 4 + 4].copy_from_slice(&(block.address + at as u32).to_le_bytes());
                data[at..at + arg.len()].copy_from_slice(arg);
                at += arg.len() + 1;
            }
            memory.load(mapped(block.address, data.len())?, &data)?;
        }
        self.kernel
            .start_thread(thread, args.len() as u32, MODULE_RETURN)
            .map_err(Error::Kernel)?;
        self.initial_args.insert(thread, (args.len() as u32, argv));
        let module = self.modules.get_mut(&id).unwrap();
        module.state = ModuleState::Starting(thread);
        module.arguments = arguments;
        Ok(thread)
    }
    fn register_library(&mut self, memory: &mut Memory, address: u32) -> Result<u32, Error> {
        if self.guest_libraries.contains_key(&address) {
            return Ok(u32::MAX);
        }
        for (&id, module) in &self.modules {
            let image = module.image.image();
            if let Some(index) = image.exports.iter().position(|e| e.address == address) {
                let export = &image.exports[index];
                let at = (address - image.base) as usize;
                let size = 20 + (export.functions.len() + 1) * 4;
                let mut expected = image.bytes[at..at + size].to_vec();
                let actual = memory.read(mapped(address, size)?, size)?;
                // Auto-registration and reboot policy are mutable LOADCORE
                // bits. Code targets and the rest of the identity stay pinned.
                expected[10] = actual[10] & 7 | (expected[10] & !7);
                if actual != expected {
                    return Err(Error::Invalid(
                        "dynamic export table differs from verified module",
                    ));
                }
                let lib =
                    Library::from_linked_image(&module.image, index)?.automatic_registration();
                if self
                    .libraries
                    .iter()
                    .any(|l| l.name() == lib.name() && l.version() >> 8 == lib.version() >> 8)
                {
                    return Ok(u32::MAX);
                }
                // Preflight is complete before publishing either RAM mode or
                // the live registry. No successful registration is hidden.
                let mode = u16::from_le_bytes(actual[10..12].try_into().unwrap()) & !1;
                self.lifecycle.register(
                    memory,
                    crate::iop_library_lifecycle::Registration {
                        table: address,
                        module_base: image.base,
                        module_size: module.allocation.size,
                        gp: image.gp,
                        init: lib.target(1).map_or(0, |t| t.address),
                        exit: lib.target(2).map_or(0, |t| t.address),
                    },
                )?;
                memory.load(mapped(address + 10, 2)?, &mode.to_le_bytes())?;
                self.libraries.push(lib.clone());
                self.guest_libraries.insert(address, (id, lib));
                return Ok(0);
            }
        }
        Err(Error::Invalid(
            "export table is not owned by a loaded module",
        ))
    }
    fn release_library(&mut self, address: u32) -> u32 {
        let Some((_, library)) = self.guest_libraries.get(&address) else {
            return (-213_i32) as u32; // KE_LIBRARY_NOTFOUND
        };
        // Never leave a live J pointing into a released provider. Rebinding/
        // unlinking guest clients is a separate, currently unsupported action.
        // Primary loadcore applies KE_LIBRARY_INUSE during exit callbacks too.
        if self.modules.values().any(|module| {
            module.image.resolutions().iter().any(|resolution| {
                matches!(
                    resolution.target.kind,
                    iop_linker::TargetKind::Guest { library_address, .. }
                        if library_address == address
                )
            })
        }) {
            return (-215_i32) as u32; // KE_LIBRARY_INUSE
        }
        let name = library.name();
        let version = library.version();
        self.libraries
            .retain(|l| l.name() != name || l.version() != version);
        self.guest_libraries.remove(&address);
        self.lifecycle.release(address);
        0
    }

    /// Execute one real IOP instruction. Native work occurs only after its
    /// thunk's JR and delay slot, before any resumed caller instruction.
    pub fn step(&mut self, memory: &mut Memory) -> Result<Step, Error> {
        if self.faulted {
            return Err(Error::Faulted);
        }
        // Event grants own their output write, not the eventual waiter CPU
        // instruction. External event inputs commit at this emulated boundary,
        // before another IRQ or an already active callback can observe RAM.
        if self.kernel.event_wait_changed || self.kernel.needs_reap {
            self.marshal_event_outputs(memory)?;
            self.kernel.event_wait_changed = false;
        }
        if self
            .next_alarm()
            .is_some_and(|target| target <= self.kernel.now())
        {
            self.run_cdvdman_events(memory)?;
        }
        if self.dma_callback.is_some() {
            return self.step_dma_callback(memory);
        }
        if self.alarm_callback.is_some() {
            return self.step_alarm(memory);
        }
        if self.interrupt.is_some() {
            return self.step_interrupt(memory);
        }
        // Releasing stacks and guest references requires scanning the module
        // and thread tables only on a transition to dormant or deleted.
        if self.kernel.needs_reap {
            self.reap(memory)?;
        }
        if !Bus::irq_pending(memory)
            && self
                .next_alarm()
                .is_none_or(|target| target > self.kernel.now())
        {
            if let Some(id) = self.i_ctrl_owner {
                if let Some(step) = self.continue_thread(memory, id) {
                    return step;
                }
            } else if !self.kernel.has_runnable_thread() && self.idle.cause & 0x700 == 0 {
                return Ok(Step::default());
            }
        }
        let mut dispatch = self.kernel.dispatch();
        self.switch_interrupt_enable(dispatch.as_ref().map(|d| d.thread_id), memory);
        if let Some(d) = dispatch.as_mut() {
            match self.prepare_dispatch(memory, d) {
                Ok(true) => {}
                Ok(false) => {
                    let d = dispatch.take().unwrap();
                    let id = d.thread_id;
                    self.kernel.return_context(d).map_err(Error::Kernel)?;
                    return Ok(Step {
                        thread_id: Some(id),
                        ..Step::default()
                    });
                }
                Err(error) => {
                    self.kernel
                        .return_context(dispatch.take().unwrap())
                        .map_err(Error::Kernel)?;
                    self.faulted = true;
                    return Err(error);
                }
            }
        }
        let interrupted = dispatch.as_mut().map_or(&mut self.idle, |d| &mut d.context);
        let mut exception = interrupted.clone();
        let line = Bus::irq_pending(memory);
        let selected = self.interrupts.begin(interrupted, memory);
        let selected = match selected {
            Ok(value) => value,
            Err(error) => {
                if let Some(d) = dispatch {
                    self.kernel.return_context(d).map_err(Error::Kernel)?;
                }
                self.faulted = true;
                return Err(error.into());
            }
        };
        if let Some(invocation) = selected {
            let outcome = exception.step(&mut LatchedInterrupt {
                memory,
                pending: line,
            });
            if outcome.exception != Some(Exception::Interrupt) {
                if let Some(d) = dispatch {
                    self.kernel.return_context(d).map_err(Error::Kernel)?;
                }
                self.faulted = true;
                return Err(Error::Invalid(
                    "selected IRQ did not enter the CPU exception",
                ));
            }
            // Exception entry really commits the preceding load. Keep the
            // interrupted PC/next-PC/private branch pipeline for continuation.
            interrupted.retire_pending_load();
            // Software IRQ acknowledgement was performed by the manager;
            // retain the real exception's BD/ExcCode while publishing that ACK.
            exception.cause = (exception.cause & !0x300) | (interrupted.cause & 0x300);
            let resume_pc = interrupted.pc;
            // This is a separate callback context after actual CPU exception
            // entry, not a jump/reset of the saved interrupted pipeline.
            exception.r[29] = INTERRUPT_STACK.end - 0x20;
            let mut native_timer = None;
            let native_vblank = match invocation.registration.handler {
                Handler::Guest { pc, gp } => {
                    exception.jump(pc);
                    exception.r[4] = invocation.registration.argument;
                    exception.r[28] = gp;
                    exception.r[31] = INTERRUPT_RETURN;
                    false
                }
                Handler::Native(token)
                    if matches!(
                        token,
                        intr::NativeToken::VBLANK_START | intr::NativeToken::VBLANK_END
                    ) =>
                {
                    let edge = if token == intr::NativeToken::VBLANK_START {
                        crate::iop_vblank::Edge::Start
                    } else {
                        crate::iop_vblank::Edge::End
                    };
                    let status = self.vblank.system_status_before(edge);
                    if status != 0 {
                        self.set_system_status(status)?;
                    }
                    let action = self.vblank.begin_irq(edge, &mut self.kernel)?;
                    self.vblank_action(&mut exception, action);
                    true
                }
                Handler::Native(token) if crate::iop_timrman::slot_of(token).is_some() => {
                    let slot = crate::iop_timrman::slot_of(token).unwrap();
                    let mut timer = TimerIrq {
                        slot,
                        template: exception.clone(),
                        waiting: self.timrman.irq_begin(slot, memory)?.into(),
                        running: None,
                        results: Vec::new(),
                    };
                    timer.next(&mut exception);
                    native_timer = Some(timer);
                    false
                }
                _ => {
                    if let Some(d) = dispatch {
                        self.kernel.return_context(d).map_err(Error::Kernel)?;
                    }
                    self.faulted = true;
                    return Err(Error::Invalid("unimplemented native interrupt callback"));
                }
            };
            self.interrupt_resume_pc = resume_pc;
            self.interrupt = Some(InterruptFrame {
                invocation,
                interrupted: dispatch,
                handler: Dispatch {
                    thread_id: 0,
                    context: exception,
                    completion: None,
                },
                native_vblank,
                native_timer,
            });
            return Ok(Step {
                instruction: Some(outcome),
                interrupt: Some(invocation.irq),
                ..Step::default()
            });
        }
        if self.sif_dma.callbacks_pending()
            && Self::sif_callback_line(memory)
            && interrupted.status & 0x401 == 0x401
        {
            let outcome = exception.step(&mut LatchedInterrupt {
                memory,
                pending: true,
            });
            if outcome.exception != Some(Exception::Interrupt) {
                if let Some(d) = dispatch {
                    self.kernel.return_context(d).map_err(Error::Kernel)?;
                }
                self.faulted = true;
                return Err(Error::Invalid(
                    "SIF callback did not enter the CPU exception",
                ));
            }
            interrupted.retire_pending_load();
            exception.cause = (exception.cause & !0x300) | (interrupted.cause & 0x300);
            let resume_pc = interrupted.pc;
            let invocation = self
                .sif_dma
                .begin_callback()
                .ok_or(Error::Invalid("SIF callback owner lost"))?;
            let callback = invocation.callback;
            exception.jump(callback.pc);
            exception.r[4] = callback.argument;
            exception.r[28] = callback.gp;
            exception.r[29] = INTERRUPT_STACK.end - 0x20;
            exception.r[31] = DMA_CALLBACK_RETURN;
            self.dma_callback_active = true;
            self.dma_callback = Some(DmaCallbackFrame {
                invocation,
                interrupted: dispatch,
                handler: Dispatch {
                    thread_id: 0,
                    context: exception,
                    completion: None,
                },
                resume_pc,
            });
            return Ok(Step {
                instruction: Some(outcome),
                interrupt: Some(0x2a),
                ..Step::default()
            });
        }
        // Threadman's own timer: the first due alarm interrupts whatever runs,
        // when interrupts are enabled, as its hardware timer IRQ would.
        if self
            .alarms
            .first()
            .is_some_and(|a| a.target <= self.kernel.now())
            && interrupted.status & 0x401 == 0x401
        {
            let outcome = exception.step(&mut LatchedInterrupt {
                memory,
                pending: true,
            });
            if outcome.exception != Some(Exception::Interrupt) {
                if let Some(d) = dispatch {
                    self.kernel.return_context(d).map_err(Error::Kernel)?;
                }
                self.faulted = true;
                return Err(Error::Invalid("alarm did not enter the CPU exception"));
            }
            interrupted.retire_pending_load();
            exception.cause = (exception.cause & !0x300) | (interrupted.cause & 0x300);
            let resume_pc = interrupted.pc;
            // Removed while it runs, as threadman does: its own CancelAlarm
            // finds nothing, and a nonzero return arms it again.
            let alarm = self.alarms.remove(0);
            exception.jump(alarm.handler);
            exception.r[4] = alarm.argument;
            exception.r[28] = alarm.gp;
            exception.r[29] = INTERRUPT_STACK.end - 0x20;
            exception.r[31] = ALARM_RETURN;
            self.alarm_active = true;
            self.alarm_callback = Some(AlarmFrame {
                alarm,
                interrupted: dispatch,
                handler: Dispatch {
                    thread_id: 0,
                    context: exception,
                    completion: None,
                },
                resume_pc,
            });
            return Ok(Step {
                instruction: Some(outcome),
                ..Step::default()
            });
        }
        let Some(mut dispatch) = dispatch else {
            return Ok(Step::default());
        };
        let result = self.step_dispatch(memory, &mut dispatch);
        self.thread_positions.insert(
            dispatch.thread_id,
            (
                dispatch.context.pc,
                dispatch.context.next_pc,
                dispatch.context.r[31],
            ),
        );
        let returned = self.kernel.return_context(dispatch).map_err(Error::Kernel);
        if result.is_err() || returned.is_err() {
            self.faulted = true;
        }
        returned?;
        let result = result?;
        if self.kernel.needs_reap {
            self.reap(memory)?;
        }
        Ok(result)
    }
    /// Only plain guest code can continue in place. The complete dispatch
    /// path owns first entries, wake-ups, callbacks and both instructions of
    /// every native thunk, including those reached through a RAM mirror.
    fn continue_thread(
        &mut self,
        memory: &mut Memory,
        id: ThreadId,
    ) -> Option<Result<Step, Error>> {
        if self.pending.contains_key(&id)
            || self.initial_args.contains_key(&id)
            || self.vblank_waits.contains_key(&id)
            || self.rpc_waits.contains_key(&id)
            || self.sif_init_waits.contains_key(&id)
        {
            return None;
        }
        let cpu = self.kernel.dispatch_in_place(id, |cpu| {
            cpu.cause & 0x300 == 0
                && !(LIBRARY_EXIT_RETURN..THUNK_END).contains(&(cpu.pc & 0x1f_ffff))
        })?;
        let outcome = cpu.step_delegated_interrupts(memory);
        self.thread_positions
            .insert(id, (cpu.pc, cpu.next_pc, cpu.r[31]));
        if outcome.exception.is_some() || outcome.unsupported.is_some() {
            self.faulted = true;
            return Some(Err(Error::Cpu {
                thread: id,
                outcome,
            }));
        }
        Some(Ok(Step {
            thread_id: Some(id),
            instruction: Some(outcome),
            ..Step::default()
        }))
    }

    /// The interrupt controller's enable is part of what a thread switch carries: a thread
    /// switched out keeps whatever it left (a thread may disable interrupts, start or wake another
    /// and be switched away from inside), a thread switched back in gets that back, a thread that
    /// never ran starts with what it finds, and the idle loop runs enabled. Without this a sleeping
    /// thread's disabled section would hold every interrupt off, the SIF transport's included.
    fn switch_interrupt_enable(&mut self, next: Option<ThreadId>, memory: &mut Memory) {
        if self.i_ctrl_owner == next {
            return;
        }
        let hardware = &mut memory.iop_hardware.interrupt_control;
        if let Some(previous) = self.i_ctrl_owner {
            self.saved_i_ctrl.insert(previous, *hardware & 1);
            // A switch can save the last owner's enable after its exit.
            // Recheck that entry at the next normal cleanup boundary.
            if self
                .kernel
                .thread_state(previous)
                .is_none_or(|s| s == k::ThreadState::Dormant)
            {
                self.kernel.needs_reap = true;
            }
        }
        match next {
            Some(thread) => {
                if let Some(saved) = self.saved_i_ctrl.remove(&thread) {
                    *hardware = saved;
                }
            }
            None => *hardware = 1,
        }
        self.i_ctrl_owner = next;
    }
    fn step_interrupt(&mut self, memory: &mut Memory) -> Result<Step, Error> {
        let mut frame = self.interrupt.take().unwrap();
        let result = self.step_dispatch(memory, &mut frame.handler);
        match result {
            Err(error) => {
                self.interrupt = Some(frame);
                self.faulted = true;
                Err(error)
            }
            Ok(mut step) => {
                step.interrupt = Some(frame.invocation.irq);
                if step.interrupt_return {
                    if let Some(timer) = frame.native_timer.as_mut() {
                        if let Some(kind) = timer.running {
                            timer.results.push((kind, frame.handler.context.r[2]));
                        }
                        if timer.next(&mut frame.handler.context) {
                            // Another handler of the same timer IRQ is still to run.
                            step.interrupt_return = false;
                            self.interrupt = Some(frame);
                            return Ok(step);
                        }
                    }
                    let result = if let Some(timer) = frame.native_timer.as_ref() {
                        self.timrman.irq_end(timer.slot, memory, &timer.results)?
                    } else if frame.native_vblank {
                        1
                    } else {
                        frame.handler.context.r[2] as i32
                    };
                    let context = frame
                        .interrupted
                        .as_mut()
                        .map_or(&mut self.idle, |d| &mut d.context);
                    self.interrupts
                        .finish(context, memory, frame.invocation, result)?;
                    self.pending.remove(&0);
                    if let Some(dispatch) = frame.interrupted {
                        self.kernel
                            .return_context(dispatch)
                            .map_err(Error::Kernel)?;
                    }
                    self.reap(memory)?;
                } else {
                    self.interrupt = Some(frame);
                }
                Ok(step)
            }
        }
    }
    fn marshal_event_outputs(&mut self, memory: &mut Memory) -> Result<(), Error> {
        let ids: Vec<_> = self.event_outputs.keys().copied().collect();
        for id in ids {
            let completion = self.kernel.take_completion(id).map_err(Error::Kernel)?;
            if let Some(completion) = completion {
                let address = self.event_outputs.remove(&id).unwrap();
                if let Some(bits) = completion.event_bits {
                    write_words(memory, address, &[bits])?;
                }
            }
        }
        Ok(())
    }
    fn step_dma_callback(&mut self, memory: &mut Memory) -> Result<Step, Error> {
        let mut frame = self.dma_callback.take().unwrap();
        self.interrupt_resume_pc = frame.resume_pc;
        let result = self.step_dispatch(memory, &mut frame.handler);
        match result {
            Err(error) => {
                self.dma_callback = Some(frame);
                self.faulted = true;
                Err(error)
            }
            Ok(mut step) => {
                step.interrupt = Some(0x2a);
                if step.interrupt_return {
                    self.sif_dma.finish_callback(frame.invocation)?;
                    self.pending.remove(&0);
                    self.dma_callback_active = false;
                    if let Some(dispatch) = frame.interrupted {
                        self.kernel
                            .return_context(dispatch)
                            .map_err(Error::Kernel)?;
                    }
                    self.reap(memory)?;
                } else {
                    self.dma_callback = Some(frame);
                }
                Ok(step)
            }
        }
    }
    fn step_alarm(&mut self, memory: &mut Memory) -> Result<Step, Error> {
        let mut frame = self.alarm_callback.take().unwrap();
        self.interrupt_resume_pc = frame.resume_pc;
        let result = self.step_dispatch(memory, &mut frame.handler);
        match result {
            Err(error) => {
                self.alarm_callback = Some(frame);
                self.faulted = true;
                Err(error)
            }
            Ok(step) => {
                if step.interrupt_return {
                    // A nonzero result is the time to the next call, at least
                    // the minimum wait, counted from the old target.
                    let again = frame.handler.context.r[2];
                    if again != 0 && frame.alarm.kind == AlarmKind::Guest {
                        let mut alarm = frame.alarm;
                        alarm.target += u64::from(again).max(ALARM_MIN_WAIT);
                        self.insert_alarm(alarm);
                    }
                    self.pending.remove(&0);
                    self.alarm_active = false;
                    if let Some(dispatch) = frame.interrupted {
                        self.kernel
                            .return_context(dispatch)
                            .map_err(Error::Kernel)?;
                    }
                    self.reap(memory)?;
                } else {
                    self.alarm_callback = Some(frame);
                }
                Ok(step)
            }
        }
    }
    /// cdvdman's commands whose time has come finish, whatever the CPU is doing: the drive goes
    /// idle, `sceCdSync` waiters wake, and the registered callback is queued as a one-shot alarm so
    /// that it runs in interrupt context when interrupts are enabled.
    fn run_cdvdman_events(&mut self, memory: &mut Memory) -> Result<(), Error> {
        let now = self.kernel.now();
        while let Some(index) = self
            .alarms
            .iter()
            .position(|a| a.kind == AlarmKind::CdvdCommand && a.target <= now)
        {
            let alarm = self.alarms.remove(index);
            let Some(done) = self.cdvdman.complete(alarm.argument, memory)? else {
                continue;
            };
            self.kernel
                .set_event(self.cd_event, 1)
                .map_err(Error::Kernel)?;
            if let Some(callback) = done.callback {
                self.insert_alarm(Alarm {
                    target: now,
                    handler: callback.pc,
                    argument: done.func,
                    gp: callback.gp,
                    kind: AlarmKind::Callback,
                });
            }
        }
        Ok(())
    }
    fn insert_alarm(&mut self, alarm: Alarm) {
        let at = self.alarms.partition_point(|a| a.target <= alarm.target);
        self.alarms.insert(at, alarm);
    }
    fn vblank_action(&mut self, cpu: &mut Iop, action: crate::iop_vblank::Action) {
        match action {
            crate::iop_vblank::Action::Invoke { token, pc, gp, a0 } => {
                self.vblank_token = Some(token);
                cpu.jump(pc);
                cpu.r[4] = a0;
                cpu.r[28] = gp;
                cpu.r[29] = INTERRUPT_STACK.end - 0x20;
                cpu.r[31] = VBLANK_CHILD_RETURN;
            }
            crate::iop_vblank::Action::Complete => {
                self.vblank_token = None;
                cpu.jump(INTERRUPT_RETURN);
                cpu.r[31] = INTERRUPT_RETURN;
            }
        }
    }
    fn cancel_native_thread(&mut self, id: ThreadId) -> Result<(), Error> {
        if self.guest_calls.get(&id).is_some_and(|frames| {
            frames
                .iter()
                .any(|f| matches!(f.owner, GuestCallOwner::Secrman(_)))
        }) {
            return Err(Error::Invalid("cannot cancel an executing MC handler"));
        }
        self.rpc.cancel_thread(id)?;
        Ok(())
    }
    fn enter_guest_call(
        &mut self,
        d: &mut Dispatch,
        owner: GuestCallOwner,
        pc: u32,
        gp: u32,
        args: [u32; 3],
    ) {
        self.guest_calls
            .entry(d.thread_id)
            .or_default()
            .push(GuestCallFrame {
                owner,
                registers: d.context.r,
                hi: d.context.hi,
                lo: d.context.lo,
                return_pc: d.context.pc,
            });
        d.context.jump(pc);
        d.context.r[4..7].copy_from_slice(&args);
        d.context.r[28] = gp;
        d.context.r[31] = RPC_RETURN;
    }
    fn secrman_action(&mut self, d: &mut Dispatch, action: crate::iop_secrman::Action) {
        match action {
            crate::iop_secrman::Action::Return(value) => d.context.r[2] = value as u32,
            crate::iop_secrman::Action::Invoke {
                token,
                pc,
                gp,
                args,
            } => self.enter_guest_call(d, GuestCallOwner::Secrman(token), pc, gp, args),
        }
    }
    fn rpc_action(
        &mut self,
        d: &mut Dispatch,
        action: crate::iop_rpc::Action,
    ) -> Result<(), Error> {
        use crate::iop_rpc::Action;
        match action {
            Action::Return(value) => d.context.r[2] = value,
            Action::Void => {}
            Action::Invoke {
                token,
                handler,
                args,
            } => {
                // Native entry has retired JR/NOP. There is no unretired load
                // at this boundary; a real return thunk also retires its two
                // instructions before restoring the caller's register frame.
                self.enter_guest_call(
                    d,
                    GuestCallOwner::Rpc(token),
                    handler,
                    d.context.r[28],
                    args,
                );
            }
            Action::Wait { token } => {
                self.rpc_waits.insert(
                    d.thread_id,
                    RpcWait {
                        token,
                        saved_v0: d.context.r[2],
                    },
                );
                if let CallOutcome::Completed(result) = self.kernel.sleep_thread()
                    && result != k::KE_OK
                {
                    return Err(Error::Kernel(result));
                }
            }
        }
        Ok(())
    }
    fn prepare_dispatch(&mut self, memory: &mut Memory, d: &mut Dispatch) -> Result<bool, Error> {
        let id = d.thread_id;
        if let Some((argc, argv)) = self.initial_args.remove(&id) {
            d.context.r[4] = argc;
            d.context.r[5] = argv;
        }
        if let Some(completion) = d.completion.take() {
            self.delay_requests.remove(&id);
            // A message box that was deleted under the waiter leaves nothing to store.
            self.mbx_waits.remove(&id);
            if let Some(address) = self.event_outputs.remove(&id)
                && let Some(bits) = completion.event_bits
            {
                write_words(memory, address, &[bits])?;
            }
        }
        if let Some(value) = self.vblank_waits.remove(&id) {
            d.context.r[2] = value;
        }
        if let Some(wait) = self.rpc_waits.remove(&id) {
            d.context.r[2] = wait.saved_v0;
            let action = self.rpc.resume(wait.token, memory)?;
            self.rpc_action(d, action)?;
            if self.rpc_waits.contains_key(&id) {
                return Ok(false);
            }
        }
        if let Some(saved_v0) = self.sif_init_waits.remove(&id) {
            d.context.r[2] = saved_v0;
            if self.sif_dma.check_init() == 0 {
                self.sif_init_waits.insert(id, saved_v0);
                if let CallOutcome::Completed(result) = self.kernel.sleep_thread()
                    && result != k::KE_OK
                {
                    return Err(Error::Kernel(result));
                }
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn step_dispatch(&mut self, memory: &mut Memory, d: &mut Dispatch) -> Result<Step, Error> {
        let id = d.thread_id;
        let pending = self.pending.remove(&id);
        let mut entering = None;
        if let Some(pending) = pending {
            if d.context.pc != pending.delay_pc || !d.context.in_delay_slot() {
                return Err(Error::Invalid("native thunk continuation lost"));
            }
        } else if let Some(&thunk) = mapped(d.context.pc, 4)
            .ok()
            .and_then(|p| self.thunks.get(&(p & 0x1f_ffff)))
        {
            if d.context.in_delay_slot() {
                return Err(Error::Invalid("native thunk entered in a delay slot"));
            }
            let expected = if matches!(
                thunk,
                Thunk::InterruptReturn | Thunk::DmaCallbackReturn | Thunk::AlarmReturn
            ) {
                [JR_K0, RFE]
            } else if matches!(thunk, Thunk::RpcReturn | Thunk::VblankChildReturn) {
                [JR_K0, 0]
            } else {
                [JR_RA, 0]
            };
            if read_words::<2>(memory, d.context.pc)? != expected {
                return Err(Error::Invalid("native BIOS thunk was overwritten"));
            }
            if matches!(
                thunk,
                Thunk::InterruptReturn | Thunk::DmaCallbackReturn | Thunk::AlarmReturn
            ) {
                if !self.in_interrupt() || id != 0 {
                    return Err(Error::Invalid("interrupt return outside callback"));
                }
                d.context.r[26] = self.interrupt_resume_pc;
            }
            if thunk == Thunk::RpcReturn {
                let frame = self
                    .guest_calls
                    .get(&id)
                    .and_then(|f| f.last())
                    .ok_or(Error::Invalid("RPC return without an active handler"))?;
                d.context.r[26] = frame.return_pc;
            }
            if thunk == Thunk::VblankChildReturn {
                if !self.interrupts.in_interrupt() || self.vblank_token.is_none() || id != 0 {
                    return Err(Error::Invalid("Vblank child return outside active chain"));
                }
                d.context.r[26] = VBLANK_CHILD_RETURN;
            }
            entering = Some(Pending {
                delay_pc: d.context.pc + 4,
                thunk,
            });
        }
        let outcome = d.context.step_delegated_interrupts(memory);
        if outcome.exception.is_some() || outcome.unsupported.is_some() {
            return Err(Error::Cpu {
                thread: id,
                outcome,
            });
        }
        let mut result = Step {
            thread_id: Some(id),
            instruction: Some(outcome),
            ..Step::default()
        };
        if let Some(pending) = pending {
            match pending.thunk {
                Thunk::Import(call) => {
                    self.invoke(memory, d, call)?;
                    result.native_call = Some(call);
                }
                Thunk::ThreadReturn => {
                    self.kernel.exit_thread(true).map_err(Error::Kernel)?;
                }
                Thunk::LibraryExitReturn => {
                    let job = self
                        .library_exit_job
                        .as_mut()
                        .filter(|j| j.thread == id)
                        .ok_or(Error::Invalid(
                            "library exit return has no matching invocation",
                        ))?;
                    job.returned = true;
                    self.kernel.exit_thread(true).map_err(Error::Kernel)?;
                }
                Thunk::ModuleReturn => {
                    let value = d.context.r[2] as i32;
                    let module_id = self
                        .modules
                        .values()
                        .find(|m| m.state == ModuleState::Starting(id))
                        .ok_or(Error::Invalid("module return without active module"))?
                        .id;
                    let arguments = self.modules[&module_id].arguments;
                    if arguments
                        .is_some_and(|args| self.sif_dma.references_range(args.address, args.size))
                    {
                        return Err(Error::Invalid(
                            "module arguments still have live DMA sources",
                        ));
                    }
                    if arguments
                        .is_some_and(|args| self.rpc.references_range(args.address, args.size))
                    {
                        return Err(Error::Invalid(
                            "module arguments still have live RPC references",
                        ));
                    }
                    if arguments
                        .is_some_and(|args| self.native_buffer_references(args.address, args.size))
                    {
                        return Err(Error::Invalid(
                            "module arguments still have native callback references",
                        ));
                    }
                    if let Some(args) = arguments
                        && (self.sysmem.query_block_top_address(args.address) != args.address
                            || self.sysmem.query_block_size(args.address) != args.size)
                    {
                        return Err(Error::Invalid("module arguments are not owned"));
                    }
                    if value & 3 == 1 {
                        // PS2SDK modload.start_module's NO_RESIDENT case.
                        self.release_nonresident(memory, module_id, id)?;
                    } else {
                        let module = self.modules.get_mut(&module_id).unwrap();
                        module.state = ModuleState::Returned(value);
                        module.arguments = None;
                    }
                    if let Some(args) = arguments {
                        self.sysmem.free(args.address);
                    }
                    self.module_returns.insert(module_id, value);
                    result.module_return = Some((module_id, value));
                    self.kernel.exit_thread(true).map_err(Error::Kernel)?;
                }
                Thunk::RpcReturn => {
                    let value = d.context.r[2];
                    let frames = self
                        .guest_calls
                        .get_mut(&id)
                        .ok_or(Error::Invalid("RPC handler frame lost"))?;
                    let frame = frames
                        .pop()
                        .ok_or(Error::Invalid("RPC handler frame empty"))?;
                    if frames.is_empty() {
                        self.guest_calls.remove(&id);
                    }
                    // Preserve actual CP0/debug state and instruction count.
                    // Restoring this call frame must not undo guest effects.
                    d.context.r = frame.registers;
                    d.context.hi = frame.hi;
                    d.context.lo = frame.lo;
                    d.context.jump(frame.return_pc);
                    match frame.owner {
                        GuestCallOwner::Rpc(token) => {
                            let action = self.rpc.handler_return(token, value, memory)?;
                            self.rpc_action(d, action)?;
                        }
                        GuestCallOwner::Secrman(token) => {
                            let action =
                                self.secrman.callback_return(token, value as i32, memory)?;
                            self.secrman_action(d, action);
                        }
                        GuestCallOwner::DeviceInit(slot) => {
                            d.context.r[2] =
                                self.ioman.device_initialized(slot, value as i32) as u32;
                        }
                        GuestCallOwner::DeviceDeinit(slot) => {
                            self.ioman.remove_device(slot);
                            d.context.r[2] = 0;
                        }
                    }
                }
                Thunk::VblankChildReturn => {
                    let token = self
                        .vblank_token
                        .take()
                        .ok_or(Error::Invalid("Vblank token lost"))?;
                    let action =
                        self.vblank
                            .returned(token, d.context.r[2] as i32, &mut self.kernel)?;
                    self.vblank_action(&mut d.context, action);
                }
                Thunk::InterruptReturn | Thunk::DmaCallbackReturn | Thunk::AlarmReturn => {
                    result.interrupt_return = true;
                }
            }
        }
        if let Some(entering) = entering {
            self.pending.insert(id, entering);
        }
        Ok(result)
    }
    fn invoke(
        &mut self,
        memory: &mut Memory,
        d: &mut Dispatch,
        call: NativeCall,
    ) -> Result<(), Error> {
        if self.wrong_call_context(call) {
            d.context.r[2] = k::KE_ILLEGAL_CONTEXT as u32;
            return Ok(());
        }
        let [a0, a1, a2, a3] = std::array::from_fn(|i| d.context.r[4 + i]);
        let ordinal = call.ordinal;
        let value = match &call.library {
            b"stdio\0\0\0" => {
                if ordinal != 4 {
                    return Err(Error::Invalid("unimplemented registered stdio ordinal"));
                }
                self.console.printf(&mut d.context, memory)?;
                return Ok(());
            }
            b"dmacman\0" => {
                crate::iop_dmacman::invoke(ordinal, &mut d.context, memory)?;
                return Ok(());
            }
            b"timrman\0" => {
                let irq = self.in_interrupt();
                if (20..=24).contains(&ordinal) {
                    self.timrman.invoke_hard(
                        ordinal,
                        &mut d.context,
                        memory,
                        &mut self.interrupts,
                        irq,
                    )?;
                } else {
                    self.timrman.invoke(ordinal, &mut d.context, memory, irq)?;
                    // A freed timer's Intrman handler goes with it.
                    for slot in self.timrman.take_released() {
                        let _ = self
                            .interrupts
                            .release(u32::from(crate::iop_timers::IRQS[slot]));
                    }
                }
                return Ok(());
            }
            b"secrman\0" => {
                match ordinal {
                    4 => self.secrman.set_command_handler(a0, d.context.r[28])?,
                    5 => self.secrman.set_device_id_handler(a0, d.context.r[28])?,
                    6 => {
                        let action = self
                            .secrman
                            .begin_auth(memory, a0 as i32, a1 as i32, a2 as i32)?;
                        self.secrman_action(d, action);
                    }
                    _ => return Err(Error::Invalid("unimplemented registered SECRMAN ordinal")),
                }
                return Ok(());
            }
            b"ioman\0\0\0" => {
                let mut disc = self.disc.borrow_mut();
                match ordinal {
                    4 => {
                        let name = c_string(memory, a0, 1024)?;
                        self.ioman.open(
                            disc.as_mut(),
                            memory.iop_hardware.sio2.cards_mut(),
                            &name,
                            a1,
                        )? as u32
                    }
                    5 => self.ioman.close(a0 as i32) as u32,
                    6 => {
                        let (result, bytes) = self.ioman.read(
                            disc.as_mut(),
                            memory.iop_hardware.sio2.cards_mut(),
                            a0 as i32,
                            a2 as i32,
                        );
                        if !bytes.is_empty() {
                            memory.load(mapped(a1, bytes.len())?, &bytes)?;
                        }
                        result as u32
                    }
                    7 => {
                        let size = a2 as i32;
                        if size < 0 {
                            crate::iop_ioman::EINVAL as u32
                        } else if size == 0 {
                            self.ioman.write(
                                memory.iop_hardware.sio2.cards_mut(),
                                a0 as i32,
                                &[],
                                0,
                            ) as u32
                        } else {
                            let bytes =
                                memory.read(mapped(a1, size as usize)?, size as usize)?.to_vec();
                            let count = bytes.len() as i32;
                            self.ioman.write(
                                memory.iop_hardware.sio2.cards_mut(),
                                a0 as i32,
                                &bytes,
                                count,
                            ) as u32
                        }
                    }
                    8 => self.ioman.lseek(a0 as i32, a1 as i32, a2) as u32,
                    // AddDrv(device): {name, type, version, desc, ops}.
                    20 => {
                        if self.in_interrupt() {
                            return Err(Error::Invalid("AddDrv/DelDrv in interrupt context"));
                        }
                        drop(disc);
                        let [name, _, _, _, ops] = read_words::<5>(memory, a0)?;
                        let name = c_string(memory, name, 256)?;
                        let Some(slot) = self.ioman.add_device(&name, a0) else {
                            d.context.r[2] = -1i32 as u32;
                            return Ok(());
                        };
                        // ioman flushes the instruction cache before init.
                        memory.iop_hardware.invalidate_instruction_cache();
                        let [init] = read_words::<1>(memory, ops)?;
                        let gp = d.context.r[28];
                        self.enter_guest_call(
                            d,
                            GuestCallOwner::DeviceInit(slot),
                            init,
                            gp,
                            [a0, 0, 0],
                        );
                        return Ok(());
                    }
                    // DelDrv(name).
                    21 => {
                        if self.in_interrupt() {
                            return Err(Error::Invalid("AddDrv/DelDrv in interrupt context"));
                        }
                        drop(disc);
                        let name = c_string(memory, a0, 256)?;
                        match self.ioman.find_device(&name) {
                            None => -1i32 as u32,
                            Some((slot, None)) => {
                                self.ioman.remove_device(slot);
                                0
                            }
                            Some((slot, Some(device))) => {
                                let [_, _, _, _, ops] = read_words::<5>(memory, device)?;
                                let [_, deinit] = read_words::<2>(memory, ops)?;
                                let gp = d.context.r[28];
                                self.enter_guest_call(
                                    d,
                                    GuestCallOwner::DeviceDeinit(slot),
                                    deinit,
                                    gp,
                                    [device, 0, 0],
                                );
                                return Ok(());
                            }
                        }
                    }
                    _ => return Err(Error::Invalid("unimplemented registered ioman ordinal")),
                }
            }
            b"modload\0" => match ordinal {
                // Void: v0 keeps what the caller had.
                13 => {
                    self.check_kelf_path = a0;
                    return Ok(());
                }
                _ => return Err(Error::Invalid("unimplemented registered modload ordinal")),
            },
            // sceCdReadClock and sceCdRC: the drive's S-command 0x08, done.
            b"cdvdman\0" => match ordinal {
                24 | 51 => {
                    let mut clock = self
                        .drive_clock
                        .ok_or(Error::Invalid("the host gave the drive no clock"))?;
                    if ordinal == 24 {
                        clock[4] = 0;
                        clock[6] &= 0x7f;
                    }
                    memory.load(mapped(a0, 8)?, &clock)?;
                    1
                }
                _ => {
                    let now = self.kernel.now();
                    let in_interrupt = self.in_interrupt();
                    let disc = self.disc.clone();
                    let (outcome, scheduled) = self.cdvdman.invoke(
                        crate::iop_cdvdman::Call {
                            ordinal,
                            args: [a0, a1, a2, a3],
                            gp: d.context.r[28],
                            now,
                            in_interrupt,
                        },
                        &mut disc.borrow_mut(),
                        memory,
                    )?;
                    if let Some(scheduled) = scheduled {
                        // The drive is busy until that moment.
                        self.kernel
                            .clear_event(self.cd_event, !1)
                            .map_err(Error::Kernel)?;
                        self.insert_alarm(Alarm {
                            target: scheduled.at,
                            handler: 0,
                            argument: scheduled.sequence,
                            gp: 0,
                            kind: AlarmKind::CdvdCommand,
                        });
                    }
                    match outcome {
                        crate::iop_cdvdman::Outcome::Value(value) => value,
                        crate::iop_cdvdman::Outcome::WaitIdle { value } => {
                            match self.kernel.wait_event(self.cd_event, 1, 0) {
                                CallOutcome::Blocked => {
                                    // v0 when the drive goes idle.
                                    self.vblank_waits.insert(d.thread_id, value);
                                    return Ok(());
                                }
                                CallOutcome::Completed(_) => value,
                            }
                        }
                    }
                }
            },
            b"vblank\0\0" => {
                use crate::iop_vblank::{Guest, WaitKind};
                match ordinal {
                    4..=7 => {
                        let kind = match ordinal {
                            4 => WaitKind::StartPulse,
                            5 => WaitKind::EndPulse,
                            6 => WaitKind::BlankLevel,
                            _ => WaitKind::NonblankLevel,
                        };
                        if let CallOutcome::Blocked = self.vblank.wait(kind, &mut self.kernel) {
                            self.vblank_waits.insert(d.thread_id, d.context.r[2]);
                        }
                        return Ok(());
                    }
                    8 => self
                        .vblank
                        .register(
                            a0 as i32,
                            a1 as i32,
                            Guest {
                                pc: a2,
                                gp: d.context.r[28],
                            },
                            a3,
                            self.in_interrupt(),
                        )
                        .map_or_else(|e| e.code() as u32, |()| 0),
                    9 => self
                        .vblank
                        .release(a0 as i32, a1, self.in_interrupt())
                        .map_or_else(|e| e.code() as u32, |()| 0),
                    _ => return Err(Error::Invalid("unimplemented registered Vblank ordinal")),
                }
            }
            b"sifman\0\0" => match ordinal {
                5 => {
                    if self.sif_dma.check_init() == 0 {
                        if self.in_interrupt() {
                            return Err(Error::Invalid(
                                "SIF initialization cannot block in IRQ context",
                            ));
                        }
                        self.sif_init_waits.insert(d.thread_id, d.context.r[2]);
                        if let CallOutcome::Completed(result) = self.kernel.sleep_thread()
                            && result != k::KE_OK
                        {
                            return Err(Error::Kernel(result));
                        }
                    }
                    return Ok(());
                }
                7 => self.sif_dma.set_dma(memory, a0, a1 as i32)?,
                8 => {
                    self.sif_dma.observe(memory)?;
                    self.sif_dma.dma_stat(a0) as u32
                }
                29 => self.sif_dma.check_init() as u32,
                32 => self
                    .sif_dma
                    .set_dma_intr(memory, a0, a1 as i32, a2, a3, d.context.r[28])?,
                _ => return Err(Error::Invalid("unimplemented registered SIFMAN ordinal")),
            },
            // sceSifInitCmd: the command layer was initialised at boot, with its flag in SIFMAN's
            // status, so a module asking for it again finds it ready.
            b"sifcmd\0\0" if ordinal == 4 => {
                d.context.r[2] = 0;
                return Ok(());
            }
            b"sifcmd\0\0" => {
                // sceSifSendCmd (12), isceSifSendCmd (13) and sceSifSendCmdIntr (28) are one send;
                // the first two have no completion callback and only six arguments.
                if matches!(ordinal, 12 | 13 | 28) {
                    let Some(peer) = self.rpc.command_peer() else {
                        d.context.r[2] = 0;
                        return Ok(());
                    };
                    let stack = d.context.r[29]
                        .checked_add(16)
                        .ok_or(Error::Invalid("command argument stack overflow"))?;
                    let mut args = [a0, a1, a2, a3, 0, 0, 0, 0];
                    args[4..].copy_from_slice(&read_words::<4>(memory, stack)?);
                    if ordinal != 28 {
                        args[6] = 0;
                        args[7] = 0;
                    }
                    d.context.r[2] =
                        if let Some(plan) = crate::iop_cmd::prepare(memory, args, peer)? {
                            self.sif_dma.enqueue_intr(
                                &plan.descriptors[..plan.count],
                                plan.callback,
                                plan.argument,
                                d.context.r[28],
                            )?
                        } else {
                            0
                        };
                    return Ok(());
                }
                let mut args = [0; 9];
                args[..4].copy_from_slice(&[a0, a1, a2, a3]);
                let stack = d.context.r[29]
                    .checked_add(16)
                    .ok_or(Error::Invalid("RPC argument stack overflow"));
                if ordinal == 17 {
                    args[4..7].copy_from_slice(&read_words::<3>(memory, stack?)?);
                } else if ordinal == 16 {
                    args[4..9].copy_from_slice(&read_words::<5>(memory, stack?)?);
                } else if ordinal == 23 {
                    args[4..5].copy_from_slice(&read_words::<1>(memory, stack?)?);
                }
                let action = self.rpc.invoke(ordinal, args, d.thread_id, memory)?;
                self.rpc_action(d, action)?;
                return Ok(());
            }
            // sprintf shares stdio's printf formatter.
            b"sysclib\0" if ordinal == 19 => {
                crate::iop_stdio::sprintf(&mut d.context, memory)?;
                return Ok(());
            }
            b"sysclib\0" => {
                iop_sysclib::invoke(ordinal, &mut d.context, memory)?;
                return Ok(());
            }
            b"sysmem\0\0" => match ordinal {
                4 => self
                    .sysmem
                    .allocate_raw(a0, a1, a2)
                    .map_or(0, |b| b.address),
                5 => self.sysmem.free(a0) as u32,
                6 => self.sysmem.query_mem_size(),
                7 => self.sysmem.query_max_free_mem_size(),
                8 => self.sysmem.query_total_free_mem_size(),
                9 => self.sysmem.query_block_top_address(a0),
                10 => self.sysmem.query_block_size(a0),
                14 => {
                    self.console.printf(&mut d.context, memory)?;
                    return Ok(());
                }
                _ => return Err(Error::Invalid("unimplemented registered Sysmem ordinal")),
            },
            b"thbase\0\0" => self.thread_call(memory, d, ordinal, [a0, a1, a2, a3])?,
            b"intrman\0" => self.interrupt_call(memory, d, ordinal, [a0, a1, a2, a3])?,
            b"thsemap\0" => match ordinal {
                4 => {
                    let [attr, option, initial, max] = read_words::<4>(memory, a0)?;
                    self.kernel
                        .create_semaphore(attr, option, initial, max)
                        .unwrap_or_else(|e| e as u32)
                }
                5 => code(self.kernel.delete_semaphore(a0)),
                6 | 7 => code(self.kernel.signal_semaphore(a0)),
                8 => match self.kernel.wait_semaphore(a0) {
                    CallOutcome::Completed(v) => v as u32,
                    CallOutcome::Blocked => return Ok(()),
                },
                9 => code(self.kernel.poll_semaphore(a0)),
                11 | 12 => {
                    mapped(a1, 32)?;
                    match self.kernel.semaphore_status(a0) {
                        Ok(s) => {
                            write_words(
                                memory,
                                a1,
                                &[
                                    s.attr,
                                    s.option,
                                    s.initial,
                                    s.max,
                                    s.current,
                                    s.waiters as u32,
                                    0,
                                    0,
                                ],
                            )?;
                            0
                        }
                        Err(e) => e as u32,
                    }
                }
                _ => return Err(Error::Invalid("unimplemented registered semaphore ordinal")),
            },
            // Message boxes: the messages stay in guest memory, whose first word the SDK uses as a
            // queue link and whose fifth byte is the message's priority; here the kernel keeps the
            // order and the guest's words stay as the guest left them.
            b"thmsgbx\0" => match ordinal {
                4 => {
                    let [attr, option] = read_words::<2>(memory, a0)?;
                    self.kernel
                        .create_mbx(attr, option)
                        .unwrap_or_else(|e| e as u32)
                }
                5 => code(self.kernel.delete_mbx(a0)),
                6 | 7 => {
                    mapped(a1, 8)?;
                    let priority = u32::from(memory.read(mapped(a1 + 4, 1)?, 1)?[0]);
                    match self.kernel.send_mbx(a0, a1, priority) {
                        Ok(Some(waiter)) => {
                            if let Some(destination) = self.mbx_waits.remove(&waiter) {
                                write_words(memory, destination, &[a1])?;
                            }
                            0
                        }
                        Ok(None) => 0,
                        Err(e) => e as u32,
                    }
                }
                8 | 9 => {
                    mapped(a0, 4)?;
                    if a0 & 3 != 0 {
                        return Err(Error::Invalid("unaligned message variable"));
                    }
                    let outcome = if ordinal == 8 {
                        self.kernel.receive_mbx(a1)
                    } else {
                        match self.kernel.poll_mbx(a1) {
                            Ok(message) => k::MbxReceive::Message(message),
                            Err(e) => k::MbxReceive::Error(e),
                        }
                    };
                    match outcome {
                        k::MbxReceive::Message(message) => {
                            write_words(memory, a0, &[message])?;
                            0
                        }
                        k::MbxReceive::Blocked => {
                            self.mbx_waits.insert(d.thread_id, a0);
                            return Ok(());
                        }
                        k::MbxReceive::Error(e) => e as u32,
                    }
                }
                11 | 12 => {
                    mapped(a1, 28)?;
                    match self.kernel.mbx_status(a0) {
                        Ok(s) => {
                            write_words(
                                memory,
                                a1,
                                &[
                                    s.attr,
                                    s.option,
                                    s.waiters as u32,
                                    s.messages as u32,
                                    s.top,
                                    0,
                                    0,
                                ],
                            )?;
                            0
                        }
                        Err(e) => e as u32,
                    }
                }
                _ => {
                    return Err(Error::Invalid(
                        "unimplemented registered message box ordinal",
                    ));
                }
            },
            b"thevent\0" => match ordinal {
                4 => {
                    let [attr, option, bits] = read_words::<3>(memory, a0)?;
                    self.kernel
                        .create_event(attr, option, bits)
                        .unwrap_or_else(|e| e as u32)
                }
                5 => code(self.kernel.delete_event(a0)),
                6 | 7 => code(self.kernel.set_event(a0, a1)),
                8 | 9 => code(self.kernel.clear_event(a0, a1)),
                10 => {
                    if a3 != 0 {
                        mapped(a3, 4)?;
                        if a3 & 3 != 0 {
                            return Err(Error::Invalid("unaligned event result"));
                        }
                    }
                    match self.kernel.wait_event(a0, a1, a2) {
                        CallOutcome::Blocked => {
                            if a3 != 0 {
                                self.event_outputs.insert(d.thread_id, a3);
                            }
                            return Ok(());
                        }
                        CallOutcome::Completed(v) => {
                            if let Some(c) = self
                                .kernel
                                .take_completion(d.thread_id)
                                .map_err(Error::Kernel)?
                                && let Some(bits) = c.event_bits
                                && a3 != 0
                            {
                                write_words(memory, a3, &[bits])?;
                            }
                            v as u32
                        }
                    }
                }
                11 => {
                    if a3 != 0 {
                        mapped(a3, 4)?;
                        if a3 & 3 != 0 {
                            return Err(Error::Invalid("unaligned event result"));
                        }
                    }
                    match self.kernel.poll_event(a0, a1, a2) {
                        Ok(bits) => {
                            if a3 != 0 {
                                write_words(memory, a3, &[bits])?;
                            }
                            0
                        }
                        Err(e) => e as u32,
                    }
                }
                13 | 14 => {
                    mapped(a1, 28)?;
                    match self.kernel.event_status(a0) {
                        Ok(s) => {
                            write_words(
                                memory,
                                a1,
                                &[
                                    s.attr,
                                    s.option,
                                    s.initial,
                                    s.current,
                                    s.waiters as u32,
                                    0,
                                    0,
                                ],
                            )?;
                            0
                        }
                        Err(e) => e as u32,
                    }
                }
                _ => return Err(Error::Invalid("unimplemented registered event ordinal")),
            },
            b"loadcore" => match ordinal {
                4 => {
                    memory.iop_hardware.invalidate_instruction_cache();
                    return Ok(());
                }
                5 => {
                    return Ok(());
                } // Ordinary RAM is coherent; no dirty data lines exist in this model.
                6 => self.register_library(memory, a0)?,
                7 => self.release_library(a0),
                27 => self.lifecycle.set_mode(memory, a0, a1)? as u32,
                _ => return Err(Error::Invalid("unimplemented registered loadcore ordinal")),
            },
            _ => return Err(Error::Invalid("unknown registered native library")),
        };
        d.context.r[2] = value;
        self.marshal_event_outputs(memory)?;
        Ok(())
    }
    // Primary Threadman distinguishes normal and i* imports before validating
    // pointers/objects. iReferThreadStatus is the deliberate exception: the SDK
    // permits either context, but requires an explicit nonzero thread ID.
    fn wrong_call_context(&self, call: NativeCall) -> bool {
        let irq = self.in_interrupt();
        match &call.library {
            b"thbase\0\0" => match call.ordinal {
                11 | 15 | 17 | 19 | 26 | 28 | 30 | 32 | 36 | 38 => !irq,
                4 | 5 | 6 | 8 | 9 | 10 | 14 | 16 | 18 | 20 | 22 | 24 | 25 | 27 | 29 | 31 | 33
                | 35 | 37 | 42 | 45 | 46 | 47 => irq,
                _ => false,
            },
            b"thsemap\0" => {
                if matches!(call.ordinal, 7 | 12) {
                    !irq
                } else {
                    irq
                }
            }
            b"thevent\0" => {
                if matches!(call.ordinal, 7 | 9 | 14) {
                    !irq
                } else {
                    irq
                }
            }
            // The i forms (iSendMbx, iReferMbxStatus) are for interrupt context, the rest for threads.
            b"thmsgbx\0" => {
                if matches!(call.ordinal, 7 | 12) {
                    !irq
                } else {
                    irq
                }
            }
            b"intrman\0" => irq && matches!(call.ordinal, 4 | 5),
            b"vblank\0\0" => irq,
            b"secrman\0" => irq && call.ordinal == 6,
            // The SDK's send functions check no context: the i form only skips the interrupt suspension.
            b"sifcmd\0\0" => irq && !matches!(call.ordinal, 12 | 13 | 18),
            _ => false,
        }
    }
    fn interrupt_call(
        &mut self,
        memory: &mut Memory,
        d: &mut Dispatch,
        ordinal: u16,
        [a0, a1, a2, a3]: [u32; 4],
    ) -> Result<u32, Error> {
        let reserved = matches!(a0 & 255, 3 | 0x2a | 0x2b);
        let rejected = intr::Error::IllegalIrq(a0).code() as u32;
        Ok(match ordinal {
            4 => {
                if reserved {
                    return Ok(rejected);
                }
                if mapped(a2, 4).is_err() {
                    return Ok(k::KE_ILLEGAL_ENTRY as u32);
                }
                self.interrupts
                    .register(
                        a0,
                        a1,
                        Handler::Guest {
                            pc: a2,
                            gp: d.context.r[28],
                        },
                        a3,
                    )
                    .err()
                    .map_or(0, |e| e.code() as u32)
            }
            5 => {
                if reserved {
                    return Ok(rejected);
                }
                self.interrupts
                    .release(a0)
                    .err()
                    .map_or(0, |e| e.code() as u32)
            }
            6 => {
                if reserved {
                    return Ok(rejected);
                }
                self.interrupts
                    .enable(memory, a0)
                    .err()
                    .map_or(0, |e| e.code() as u32)
            }
            7 => {
                if a1 != 0 {
                    if a1 & 3 != 0 {
                        return Err(Error::Invalid("unaligned interrupt result"));
                    }
                    mapped(a1, 4)?;
                }
                if reserved {
                    return Ok(rejected);
                }
                let result = self.interrupts.disable(memory, a0);
                let value = result.unwrap_or_else(|e| e.code() as u32);
                if a1 != 0 {
                    write_words(memory, a1, &[value])?;
                }
                if result.is_ok() { 0 } else { value }
            }
            8 => intr::cpu_disable(memory)? as u32,
            9 => {
                intr::cpu_enable(&mut d.context, memory)?;
                0
            }
            15 | 16 => {
                if reserved {
                    return Err(Error::Invalid("transport-owned interrupt dispatch"));
                }
                if ordinal == 15 {
                    self.interrupts.disable_dispatch(a0)?;
                    self.interrupt_dispatch &= !(1u64 << (a0 & 255));
                } else {
                    self.interrupts.enable_dispatch(a0)?;
                    self.interrupt_dispatch |= 1u64 << (a0 & 255);
                }
                return Ok(d.context.r[2]); // Both are void imports.
            }
            17 => {
                if a0 != 0 {
                    if a0 & 3 != 0 {
                        return Err(Error::Invalid("unaligned interrupt state"));
                    }
                    mapped(a0, 4)?;
                }
                let (result, state) = intr::cpu_suspend(memory)?;
                if a0 != 0 {
                    write_words(memory, a0, &[state])?;
                }
                result as u32
            }
            18 => {
                intr::cpu_resume(memory, a0)?;
                0
            }
            23 => u32::from(self.in_interrupt()),
            24 => u32::from(INTERRUPT_STACK.start < a0 && a0 < INTERRUPT_STACK.end),
            _ => return Err(Error::Invalid("unimplemented registered Intrman ordinal")),
        })
    }
    /// What a thread waits for as ReferThreadStatus reports it: the type (sleep, delay,
    /// semaphore, event flag, message box) and the object or the microseconds asked for.
    fn wait_info(&self, s: &k::ThreadStatus) -> (u32, u32) {
        match s.state {
            k::ThreadState::Waiting(k::WaitReason::Sleep) => (1, 0),
            k::ThreadState::Waiting(k::WaitReason::Delay { .. }) => {
                (2, self.delay_requests.get(&s.id).copied().unwrap_or(0))
            }
            k::ThreadState::Waiting(k::WaitReason::Semaphore(id)) => (3, id),
            k::ThreadState::Waiting(k::WaitReason::Event { id, .. }) => (4, id),
            k::ThreadState::Waiting(k::WaitReason::Mbx(id)) => (5, id),
            _ => (0, 0),
        }
    }
    fn thread_call(
        &mut self,
        memory: &mut Memory,
        d: &mut Dispatch,
        ordinal: u16,
        [a0, a1, a2, _a3]: [u32; 4],
    ) -> Result<u32, Error> {
        Ok(match ordinal {
            4 => {
                let [attr, option, entry, stack_size, priority] = read_words::<5>(memory, a0)?;
                match self.create_thread(
                    memory,
                    ThreadConfig {
                        entry,
                        gp: d.context.r[28],
                        stack_base: 0,
                        stack_size,
                        priority,
                        attr,
                        option,
                    },
                ) {
                    Ok(id) => {
                        let size = self
                            .kernel
                            .thread_status(id)
                            .map_err(Error::Kernel)?
                            .config
                            .stack_size;
                        write_words(memory, a0 + 12, &[size])?;
                        id
                    }
                    Err(Error::Kernel(e)) => e as u32,
                    Err(e) => return Err(e),
                }
            }
            5 => code(self.kernel.delete_thread(a0)),
            6 => match self.start_thread(a0, a1) {
                Ok(()) => 0,
                Err(Error::Kernel(e)) => e as u32,
                Err(e) => return Err(e),
            },
            8 | 9 => code(self.kernel.exit_thread(ordinal == 9)),
            10 | 11 => {
                let id = if a0 == 0 { d.thread_id } else { a0 };
                // An in-flight handler cannot be discarded while the RPC
                // transport still owns its remote request and live buffers.
                self.cancel_native_thread(id)?;
                let value = code(self.kernel.terminate_thread(a0));
                if value == 0 {
                    self.guest_calls.remove(&id);
                    self.rpc_waits.remove(&id);
                    self.sif_init_waits.remove(&id);
                }
                value
            }
            14 => code(self.kernel.change_priority(a0, a1)),
            15 => {
                if a0 == 0 {
                    return Ok(k::KE_ILLEGAL_THID as u32);
                }
                let priority = if a1 == 0 {
                    let Some(current) = self.kernel.current_thread() else {
                        return Ok(k::KE_ILLEGAL_CONTEXT as u32);
                    };
                    self.kernel
                        .thread_status(current)
                        .map_err(Error::Kernel)?
                        .priority
                } else {
                    a1
                };
                if !(1..=126).contains(&priority) {
                    return Ok(k::KE_ILLEGAL_PRIORITY as u32);
                }
                code(self.kernel.change_priority(a0, priority))
            }
            16 => code(self.kernel.rotate_ready_queue(a0)),
            17 => {
                if a0 >= 126 {
                    return Ok(k::KE_ILLEGAL_PRIORITY as u32);
                }
                let priority = if a0 == 0 {
                    self.kernel
                        .thread_ids()
                        .filter_map(|id| self.kernel.thread_status(id).ok())
                        .filter(|s| {
                            !s.suspended
                                && matches!(
                                    s.state,
                                    k::ThreadState::Ready | k::ThreadState::Running
                                )
                        })
                        .map(|s| s.priority)
                        .min()
                } else {
                    Some(a0)
                };
                priority.map_or(0, |p| code(self.kernel.rotate_ready_queue(p)))
            }
            18 | 19 => code(self.kernel.release_wait(a0)),
            20 => d.thread_id,
            22 | 23 => {
                if ordinal == 23 && a0 == 0 {
                    return Ok(k::KE_ILLEGAL_THID as u32);
                }
                mapped(a1, 68)?;
                match self.kernel.thread_status(a0) {
                    Ok(s) => {
                        let (wait_type, wait_id) = self.wait_info(&s);
                        write_words(
                            memory,
                            a1,
                            &[
                                s.config.attr,
                                s.config.option,
                                s.status_bits,
                                s.config.entry,
                                s.config.stack_base,
                                s.config.stack_size,
                                s.config.gp,
                                s.config.priority,
                                s.priority,
                                wait_type,
                                wait_id,
                                s.wakeup_count,
                                0,
                                0,
                                0,
                                0,
                                0,
                            ],
                        )?;
                        0
                    }
                    Err(e) => e as u32,
                }
            }
            24 => match self.kernel.sleep_thread() {
                CallOutcome::Completed(v) => v as u32,
                CallOutcome::Blocked => return Ok(d.context.r[2]),
            },
            // ReferThreadRunStatus(thread, status, size): the thread's state and wait; the
            // processor time it has run and the times it was preempted are not kept.
            45 => {
                let s = match self.kernel.thread_status(a0) {
                    Ok(s) => s,
                    Err(e) => return Ok(e as u32),
                };
                if a2 < 44 {
                    return Ok(k::KE_ILLEGAL_SIZE as u32);
                }
                let (wait_type, wait_id) = self.wait_info(&s);
                let mut words = vec![0; (a2 as usize / 4).min(64)];
                words[..5].copy_from_slice(&[
                    s.status_bits,
                    s.priority,
                    wait_type,
                    wait_id,
                    s.wakeup_count,
                ]);
                write_words(memory, a1, &words)?;
                0
            }
            // GetThreadStackFreeSize(thread): the bytes at the bottom of its stack that nothing
            // has written, which the fill at creation makes countable.
            46 => match self.kernel.thread_status(a0) {
                Err(e) => e as u32,
                Ok(s) => {
                    let (base, size) = (s.config.stack_base, s.config.stack_size);
                    let words = memory.read(mapped(base, size as usize)?, size as usize)?;
                    let untouched = words
                        .chunks_exact(4)
                        .take_while(|word| *word == [0xff; 4])
                        .count();
                    untouched as u32 * 4
                }
            },
            // GetThreadmanIdList(type, buffer, size, count): the ids of every thread (1),
            // semaphore (2), event flag (3) or message box (4) that exists, as many as fit in
            // the buffer, and how many there are. The other kinds this kernel lacks.
            47 => {
                let ids: Vec<u32> = match a0 {
                    1 => self.kernel.thread_ids().collect(),
                    2 => self.kernel.semaphore_ids().collect(),
                    3 => self.kernel.event_ids().collect(),
                    4 => self.kernel.mbx_ids().collect(),
                    _ => Vec::new(),
                };
                let written = ids.len().min((a2 as i32).max(0) as usize);
                write_words(memory, a1, &ids[..written])?;
                if d.context.r[7] != 0 {
                    write_words(memory, d.context.r[7], &[ids.len() as u32])?;
                }
                written as u32
            }
            44 => {
                // ReferSystemStatus(info, size): 64 bytes of status, then zeros up to `size`.
                // The processor-time counters (idle and kernel clocks, returns from idle) are
                // not kept; the thread switches are.
                if a1 < 64 {
                    return Ok(k::KE_ERROR as u32);
                }
                let status = if self.in_interrupt() {
                    4 // TSS_NOTHREAD
                } else if memory.iop_hardware.interrupt_control & 1 == 0 {
                    3 // TSS_DISABLEINTR
                } else {
                    0 // TSS_THREAD
                };
                let mut words = vec![0; (a1 as usize / 4).min(64)];
                words[..8].copy_from_slice(&[
                    status,
                    32,
                    0,
                    0,
                    0,
                    0,
                    0,
                    self.kernel.switch_count(),
                ]);
                write_words(memory, a0, &words)?;
                0
            }
            25 => code(self.kernel.wakeup_thread(a0)),
            26 => code(self.kernel.wakeup_thread_interrupt(a0)),
            27 | 28 => {
                if ordinal == 28 && a0 == 0 {
                    return Ok(k::KE_ILLEGAL_THID as u32);
                }
                self.kernel.cancel_wakeup(a0).unwrap_or_else(|e| e as u32)
            }
            // Suspend/Resume retain our documented native BIOS policy rather
            // than the unconditional stub returns of current PS2SDK sources.
            29 | 30 => {
                if ordinal == 30 && a0 == 0 {
                    return Ok(k::KE_ILLEGAL_THID as u32);
                }
                code(self.kernel.suspend_thread(a0))
            }
            31 | 32 => {
                if ordinal == 32 && a0 == 0 {
                    return Ok(k::KE_ILLEGAL_THID as u32);
                }
                code(self.kernel.resume_thread(a0))
            }
            33 => {
                // SDK Threadman programs a minimum 100us alarm. Keep the
                // original requested usecs for ReferThreadStatus.waitId.
                let ticks = u64::from(a0.max(100)) * CLOCK_HZ / 1_000_000;
                match self.kernel.delay_ticks(ticks) {
                    CallOutcome::Completed(v) => v as u32,
                    CallOutcome::Blocked => {
                        self.delay_requests.insert(d.thread_id, a0);
                        return Ok(d.context.r[2]);
                    }
                }
            }
            34 => {
                let now = self.kernel.now();
                write_words(memory, a0, &[now as u32, (now >> 32) as u32])?;
                0
            }
            35 | 36 => {
                // SetAlarm / iSetAlarm(clock, handler, argument), after
                // ps2sdk's threadman: one alarm per handler and argument, a
                // short clock raised (in the caller's structure) to the minimum.
                let [mut lo, hi] = read_words::<2>(memory, a0)?;
                if self
                    .alarms
                    .iter()
                    .any(|a| a.handler == a1 && a.argument == a2)
                {
                    KE_FOUND_HANDLER as u32
                } else {
                    mapped(a1, 4)?;
                    if a1 & 3 != 0 {
                        return Err(Error::Invalid("unaligned alarm handler"));
                    }
                    if hi == 0 && u64::from(lo) < ALARM_MIN_WAIT {
                        lo = ALARM_MIN_WAIT as u32;
                        write_words(memory, a0, &[lo])?;
                    }
                    let delay = (u64::from(hi) << 32) | u64::from(lo);
                    self.insert_alarm(Alarm {
                        target: self.kernel.now().saturating_add(delay),
                        handler: a1,
                        argument: a2,
                        gp: d.context.r[28],
                        kind: AlarmKind::Guest,
                    });
                    0
                }
            }
            37 | 38 => {
                match self
                    .alarms
                    .iter()
                    .position(|a| a.handler == a0 && a.argument == a1)
                {
                    Some(index) => {
                        self.alarms.remove(index);
                        0
                    }
                    None => KE_NOTFOUND_HANDLER as u32,
                }
            }
            39 => {
                let ticks = u64::from(a0) * CLOCK_HZ / 1_000_000;
                write_words(memory, a1, &[ticks as u32, (ticks >> 32) as u32])?;
                return Ok(d.context.r[2]);
            }
            40 => {
                let [lo, hi] = read_words::<2>(memory, a0)?;
                let usec =
                    ((u128::from(hi) << 32) | u128::from(lo)) * 1_000_000 / u128::from(CLOCK_HZ);
                mapped(a1, 4)?;
                mapped(a2, 4)?;
                if (a1 | a2) & 3 != 0 {
                    return Err(Error::Invalid("unaligned clock output"));
                }
                write_words(memory, a1, &[(usec / 1_000_000) as u32])?;
                write_words(memory, a2, &[(usec % 1_000_000) as u32])?;
                return Ok(d.context.r[2]);
            }
            41 => self.system_status_event,
            42 => {
                self.kernel
                    .thread_status(d.thread_id)
                    .map_err(Error::Kernel)?
                    .priority
            }
            43 => self.kernel.now() as u32,
            _ => return Err(Error::Invalid("unimplemented registered thread ordinal")),
        })
    }
}
