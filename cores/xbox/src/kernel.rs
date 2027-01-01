//! A small, stateful Xbox thread bootstrap, not a kernel success-stub table.
//!
//! ABI: nxdk's lib/xboxkrnl/xboxkrnl.h and lib/winapi/thread.c (CC0/MIT).
//! Structure offsets and stack layout are documented by Cxbx-Reloaded in
//! common/types.h, EmuKrnlKi.cpp and EmuFS.cpp. TLS payload initialization is
//! deliberately left to the title's SystemRoutine, as on the Xbox.

mod sha;

use crate::contiguous::{self, Contiguous, PAGE_READWRITE};
use crate::cpu::{Cpu, EAX, ECX, EDX, ESP, IF};
use crate::disk::{self, Disk};
use crate::dispatcher::{self, DispatcherError};
use crate::memory::{Memory, MemoryError};
use crate::notifications::{self, NotificationError, ShutdownNotification, ShutdownNotifications};
use crate::object::{self, ObjectError};
use crate::optical::Optical;
use crate::pool::{self, Pool};
use crate::sections::{Error as SectionError, Sections};
use crate::settings::{self, Query as SettingsQuery, SettingsError, SettingsProfile};
use crate::status;
use crate::sync::{self, CriticalSections, EnterOutcome, SyncError};
use crate::timers::{self, Advance, Clocks, GuestDpc, TimerError, Timers};
use crate::vfs::{self, FileId, FsError, GuestFs, OpenRequest, Root};
use crate::vmm::{self, Vmm};
use crate::xiso::{DiscError, Entry, SectorReader};
use std::collections::BTreeMap;

pub const KPCR_ADDRESS: u32 = 0xffdf_f000;
pub const BOOTSTRAP_RETURN: u32 = 0xf000_0000;
pub const THREAD_RETURN: u32 = 0xf000_0010;
/// Where a deferred procedure call returns to: the kernel then runs the next
/// queued DPC or resumes what the DPCs interrupted.
pub const DPC_RETURN: u32 = 0xf000_0020;
const DPC_STACK_SIZE: u32 = 0x4000;
/// Where an interrupt service routine returns to.
pub const INTERRUPT_RETURN: u32 = 0xf000_0030;
/// Return from a KeSynchronizeExecution callback on the caller's stack.
pub const SYNCH_RETURN: u32 = 0xf000_0040;
const INTERRUPT_STACK_SIZE: u32 = 0x4000;
pub const FX_SAVE_SIZE: u32 = 0x210;
const PROCESS: u32 = KPCR_ADDRESS + 0x400;
const ARENA_BASE: u32 = 0x8100_0000;
const ARENA_END: u32 = 0x8380_0000;
const PAGE: u32 = 4096;
const ETHREAD_SIZE: u32 = 0x140;
const MAX_THREADS: usize = 256;
const MIN_STACK: u32 = 0x3000;
const MAX_STACK: u32 = 4 << 20;
const MAX_EXTENSION: u32 = 64 << 10;
const MAX_FILE_IO_STAGING: usize = 1 << 20;
const STATUS_SUCCESS: u32 = 0;
const STATUS_INVALID_HANDLE: u32 = 0xc000_0008;
const STATUS_INVALID_PARAMETER: u32 = 0xc000_000d;
const STATUS_OBJECT_TYPE_MISMATCH: u32 = 0xc000_0024;
const STATUS_INFO_LENGTH_MISMATCH: u32 = 0xc000_0004;
const STATUS_INSUFFICIENT_RESOURCES: u32 = 0xc000_009a;
const STATUS_BUFFER_TOO_SMALL: u32 = 0xc000_0023;
const STATUS_TIMEOUT: u32 = 0x0000_0102;
/// The most objects one KeWaitForMultipleObjects takes (MAXIMUM_WAIT_OBJECTS).
const MAXIMUM_WAIT_OBJECTS: u32 = 64;
const PERFORMANCE_FREQUENCY: u64 = 733_333_333;
const DEVICE_OBJECT_SIZE: u32 = 0x48;
const AV_QUERY_AV_CAPABILITIES: u32 = 6;
const AV_OPTION_BLANK_SCREEN: u32 = 9;
const AV_OPTION_FLICKER_FILTER: u32 = 11;
const AV_OPTION_ENABLE_LUMA_FILTER: u32 = 14;
const AV_OPTION_GUESS_FIELD: u32 = 15;
const DO_EXCLUSIVE: u32 = 0x08;
const DO_DEVICE_HAS_NAME: u32 = 0x40;
const DO_DEVICE_INITIALIZING: u32 = 0x80;
const IOCTL_DISK_GET_DRIVE_GEOMETRY: u32 = 0x0007_0000;
const IOCTL_DISK_GET_PARTITION_INFO: u32 = 0x0007_4004;
const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KernelOutcome {
    Continue,
    /// Live threads exist, but all are suspended or waiting.
    Idle,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ThreadState {
    Ready,
    Running,
    Suspended,
    Waiting,
    Terminated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ThreadInfo {
    pub id: u32,
    pub object: u32,
    pub stack_base: u32,
    pub stack_limit: u32,
    pub tls_data: u32,
    pub state: ThreadState,
    pub suspend_count: u8,
    pub exit_status: Option<u32>,
    /// KeSetBasePriorityThread's value, initially the process priority (8).
    pub base_priority: i32,
    /// KeSetDisableBoostThread's flag, which the scheduler does not read.
    pub disable_boost: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum KernelError {
    Memory(MemoryError),
    Sync(SyncError),
    Notification(NotificationError),
    Dispatcher(DispatcherError),
    Settings(SettingsError),
    Timer(TimerError),
    Pool(pool::Error),
    VirtualMemory(vmm::Error),
    Object(ObjectError),
    FileSystem(FsError),
    Sections(SectionError),
    Contiguous(contiguous::Error),
    UnsupportedOrdinal(u32),
    UnsupportedIoctl(u32),
    Disc(DiscError),
    Invalid(&'static str),
    AddressConflict(u32),
    InsufficientResources,
}

impl From<MemoryError> for KernelError {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

impl From<SyncError> for KernelError {
    fn from(value: SyncError) -> Self {
        Self::Sync(value)
    }
}

impl From<NotificationError> for KernelError {
    fn from(value: NotificationError) -> Self {
        Self::Notification(value)
    }
}

impl From<DispatcherError> for KernelError {
    fn from(value: DispatcherError) -> Self {
        Self::Dispatcher(value)
    }
}

impl From<SettingsError> for KernelError {
    fn from(value: SettingsError) -> Self {
        Self::Settings(value)
    }
}

impl From<TimerError> for KernelError {
    fn from(value: TimerError) -> Self {
        Self::Timer(value)
    }
}

impl From<pool::Error> for KernelError {
    fn from(value: pool::Error) -> Self {
        Self::Pool(value)
    }
}

impl From<vmm::Error> for KernelError {
    fn from(value: vmm::Error) -> Self {
        Self::VirtualMemory(value)
    }
}

impl From<ObjectError> for KernelError {
    fn from(value: ObjectError) -> Self {
        Self::Object(value)
    }
}

impl From<FsError> for KernelError {
    fn from(value: FsError) -> Self {
        Self::FileSystem(value)
    }
}

impl From<SectionError> for KernelError {
    fn from(value: SectionError) -> Self {
        Self::Sections(value)
    }
}

impl From<contiguous::Error> for KernelError {
    fn from(value: contiguous::Error) -> Self {
        Self::Contiguous(value)
    }
}

impl std::fmt::Display for KernelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "kernel guest memory: {error}"),
            Self::Sync(error) => write!(f, "kernel synchronization: {error}"),
            Self::Notification(error) => write!(f, "kernel shutdown notification: {error}"),
            Self::Dispatcher(error) => write!(f, "kernel dispatcher: {error}"),
            Self::Settings(error) => write!(f, "kernel settings: {error}"),
            Self::Timer(error) => write!(f, "kernel timer: {error}"),
            Self::Pool(error) => write!(f, "kernel pool: {error}"),
            Self::VirtualMemory(error) => write!(f, "kernel virtual memory: {error}"),
            Self::Object(error) => write!(f, "kernel object attributes: {error}"),
            Self::FileSystem(error) => write!(f, "kernel guest filesystem: {error}"),
            Self::Sections(error) => write!(f, "kernel XBE section loading: {error}"),
            Self::Contiguous(error) => write!(f, "kernel contiguous memory: {error}"),
            Self::UnsupportedOrdinal(ordinal) => {
                write!(f, "unimplemented Xbox kernel ordinal {ordinal}")
            }
            Self::UnsupportedIoctl(code) => write!(f, "unimplemented device I/O control {code:#x}"),
            Self::Disc(error) => write!(f, "game DVD: {error}"),
            Self::Invalid(reason) => write!(f, "invalid kernel request: {reason}"),
            Self::AddressConflict(address) => {
                write!(f, "kernel allocation conflicts at {address:#010x}")
            }
            Self::InsufficientResources => {
                f.write_str("kernel guest allocation arena or RAM budget exhausted")
            }
        }
    }
}

impl std::error::Error for KernelError {}

#[derive(serde::Serialize, serde::Deserialize)]
struct Thread {
    info: ThreadInfo,
    cpu: Cpu,
    tib: [u32; 7],
    irql: u8,
}

/// The base priority of the only process (KPROCESS.BasePriority).
const PROCESS_BASE_PRIORITY: i32 = 8;

/// The kinds of kernel object a handle can name, as the OBJECT_TYPE data a
/// title imports tells them apart (ExEventObjectType, PsThreadObjectType).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ObjectKind {
    Event,
    Thread,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum Handle {
    Thread(usize),
    File(FileId),
    /// A hard disk partition device opened with no file name: raw sectors.
    Raw(RawHandle),
    /// A DOS drive symbolic link object, by its folded drive letter.
    Link(u8),
    /// A file or directory on the game DVD, by its disc file id.
    Disc(u32),
    /// A dispatcher object created through a handle (NtCreateEvent), by its
    /// guest address.
    Object(u32),
}

/// A thread blocked in a wait.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Wait {
    objects: Vec<u32>,
    /// WaitAll rather than WaitAny.
    all: bool,
    /// Interrupt time at which the wait ends unsatisfied.
    deadline: Option<u64>,
    /// EAX when the deadline passes: STATUS_TIMEOUT, or STATUS_SUCCESS for
    /// KeDelayExecutionThread.
    expired: u32,
    /// Waits are satisfied in the order they began.
    sequence: u64,
}

/// A wait's timeout argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Timeout {
    Infinite,
    /// Zero: test the objects and return.
    Poll,
    At(u64),
}

/// A display mode as AvSetDisplayMode programs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DisplayMode {
    /// The AV mode word: output (bits 30..31), DAC disables and flags
    /// (24..29), the register, CRTC and TV encoder table indices.
    pub mode: u32,
    pub width: u32,
    pub height: u32,
    /// The scanout format, a linear Direct3D format (0x12 LIN_A8R8G8B8, ...).
    pub format: u32,
    pub bytes_per_pixel: u32,
    pub pitch: u32,
    /// Physical address of the first scanned-out pixel.
    pub frame_buffer: u32,
}

/// The visible size of the kernel's CRTC timing sets, by the AV mode's CRTC
/// index, from their CR01 and CR12/CR07 values (set 2: CR01 0x59 is 90
/// characters of 8 pixels; CR12 0xdf with CR07 bit 1 is 480 lines).
fn crtc_visible_size(index: u32) -> Option<(u32, u32)> {
    match index {
        2 => Some((720, 480)),
        _ => None,
    }
}

/// The video encoder's settings as the title last sent them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EncoderSettings {
    pub flicker_filter: u8,
    pub luma_filter: bool,
    pub blank: bool,
}

/// The CPU state and IRQL a run of DPCs interrupted.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct DpcFrame {
    cpu: Cpu,
    irql: u8,
}

/// What NtQueryInformationFile reports about an open file.
struct FileFacts {
    end_of_file: u64,
    allocation_size: u64,
    position: u64,
    attributes: u32,
    directory: bool,
    /// Creation, last access, last write and change, in FILETIME units.
    times: [u64; 4],
}

/// One entry of a directory scan, as FILE_DIRECTORY_INFORMATION reports it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct DirRecord {
    name: Vec<u8>,
    attributes: u32,
    end_of_file: u64,
    allocation_size: u64,
    /// Creation, last access, last write and change.
    times: [u64; 4],
}

/// Whose directory scan NtQueryDirectoryFile is part-way through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
enum ScanKey {
    Disc(u32),
    Volume(vfs::FileId),
}

/// An open file or directory on the DVD: its XDVDFS entry and the
/// partition-relative path relative opens extend.
#[derive(serde::Serialize, serde::Deserialize)]
struct DiscFile {
    entry: Entry,
    path: String,
    position: u64,
    synchronous: bool,
}

const CDROM: &[u8] = b"\\Device\\CdRom0";
const STATUS_MEDIA_WRITE_PROTECTED: u32 = 0xc000_00a2;
const STATUS_END_OF_FILE: u32 = 0xc000_0011;
const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xc000_0034;
const STATUS_NOT_A_DIRECTORY: u32 = 0xc000_0103;
const STATUS_NO_SUCH_FILE: u32 = 0xc000_000f;
const STATUS_THREAD_IS_TERMINATING: u32 = 0xc000_004b;
const STATUS_SUSPEND_COUNT_EXCEEDED: u32 = 0xc000_004a;
const STATUS_NO_MORE_FILES: u32 = 0x8000_0006;
const STATUS_FILE_IS_A_DIRECTORY: u32 = 0xc000_00ba;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct RawHandle {
    partition: u8,
    access: u32,
    synchronous: bool,
    position: u64,
}

fn initial_tib(stack_base: u32, stack_limit: u32) -> [u32; 7] {
    [
        u32::MAX,
        stack_base - FX_SAVE_SIZE,
        stack_limit,
        0,
        0,
        0,
        KPCR_ADDRESS,
    ]
}

/// One emulated Xbox CPU. Threads are guest contexts, not native host threads.
/// Call `schedule` after a bounded execution quantum; kernel calls may also
/// schedule when the current thread terminates.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Kernel {
    pub cpu: Cpu,
    pub settings_profile: SettingsProfile,
    /// The AV pack code the SMC reports (HalBootSMCVideoMode): 1 is HDTV.
    pub av_pack: u32,
    /// The TV encoder settings the title sends (flicker filter 0..5, luma
    /// filter, blanking), kept for the host's video output.
    pub encoder: EncoderSettings,
    /// The display mode AvSetDisplayMode set: what the TV shows from where.
    pub display: Option<DisplayMode>,
    threads: Vec<Thread>,
    handles: BTreeMap<u32, Handle>,
    current: Option<usize>,
    last: usize,
    next_allocation: u32,
    next_handle: u32,
    critical_sections: CriticalSections,
    shutdown_notifications: Option<ShutdownNotifications>,
    timers: Option<Timers>,
    timer_clocks: Clocks,
    vmm: Vmm,
    contiguous: Contiguous,
    disk: Disk,
    /// Microseconds KeStallExecutionProcessor asked for, for the machine
    /// to add to virtual time.
    stall_us: u64,
    /// The context DPCs interrupted while they run on the DPC stack.
    dpc_frame: Option<DpcFrame>,
    dpc_stack_top: Option<u32>,
    /// Interrupted contexts of running service routines, innermost last,
    /// with the stack pointer each routine must return with.
    interrupt_frames: Vec<(DpcFrame, u32)>,
    interrupt_stack_top: Option<u32>,
    /// Blocked waits, by thread index.
    waits: BTreeMap<usize, Wait>,
    wait_sequence: u64,
    /// Small kernel objects (events) carved from reserved pages: next, end.
    object_pool: (u32, u32),
    /// Kernel stacks MmCreateKernelStack made and nobody deleted yet: the
    /// address above the top (what it returned) and the size in bytes.
    kernel_stacks: BTreeMap<u32, u32>,
    /// The guest addresses of the OBJECT_TYPE structures the title imported.
    object_types: Vec<(u32, ObjectKind)>,
    /// References the title holds on kernel objects beyond their handles
    /// (ObReferenceObjectByHandle, ObfReferenceObject), by object address.
    references: BTreeMap<u32, u32>,
    /// ExAllocatePoolWithTag's blocks.
    pub pool: Pool,
    /// Connected interrupt objects (KeConnectInterrupt), by bus level.
    interrupts: BTreeMap<u32, u32>,
    /// Named device objects (IoCreateDevice), by folded name.
    devices: BTreeMap<Vec<u8>, u32>,
    #[serde(skip)]
    optical: Option<Optical<Box<dyn SectorReader>>>,
    disc_files: BTreeMap<u32, DiscFile>,
    /// Directory scans in progress: the entries that matched the pattern of
    /// the first call, and the next one to return.
    scans: BTreeMap<ScanKey, (Vec<DirRecord>, usize)>,
    next_disc: u32,
    filesystem: GuestFs,
    sections: Option<Sections>,
    boot_entry: u32,
}

fn round_page(value: u32) -> Option<u32> {
    value.checked_add(PAGE - 1).map(|v| v & !(PAGE - 1))
}

fn pointer(memory: &Memory, address: u32) -> Result<(), KernelError> {
    if address == 0 {
        return Err(KernelError::Invalid("null output pointer"));
    }
    memory.check_write(address, 4)?;
    Ok(())
}

fn output_spans(memory: &Memory, spans: &[(u32, usize)]) -> Result<(), KernelError> {
    let mut occupied = std::collections::BTreeSet::new();
    for &(address, size) in spans {
        if address == 0 {
            return Err(KernelError::Invalid("null output pointer"));
        }
        memory.check_write(address, size)?;
        for offset in 0..size {
            let physical = memory.physical_address(address + offset as u32)?;
            if !occupied.insert(physical) {
                return Err(KernelError::Invalid("overlapping kernel output buffers"));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct RawRequest {
    handle: u32,
    status_out: u32,
    buffer: u32,
    length: u32,
    byte_offset: u32,
}

/// The optional LARGE_INTEGER ByteOffset of NtReadFile/NtWriteFile.
fn io_offset(memory: &Memory, byte_offset: u32) -> Result<Option<u64>, KernelError> {
    if byte_offset == 0 {
        return Ok(None);
    }
    let mut bytes = [0; 8];
    memory.read_bytes(byte_offset, &mut bytes)?;
    let offset = i64::from_le_bytes(bytes);
    if offset < 0 {
        return Err(KernelError::Invalid("unimplemented negative file offset"));
    }
    Ok(Some(offset as u64))
}

/// Why a directory could not be listed: a status for the guest, or a stop.
enum DirectoryError {
    Status(u32),
    Kernel(KernelError),
}

impl From<KernelError> for DirectoryError {
    fn from(error: KernelError) -> Self {
        Self::Kernel(error)
    }
}

/// An XDVDFS name (Latin-1 code points) as the bytes the disc stores.
fn latin1(name: &str) -> Vec<u8> {
    name.chars().map(|c| c as u32 as u8).collect()
}

/// Whether `name` matches a directory-query pattern: `*` for any run of
/// bytes, `?` for one, other bytes equal with ASCII case folded.
fn wildcard_match(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut star = None;
    while n < name.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, n));
            p += 1;
        } else if p < pattern.len()
            && (pattern[p] == b'?' || pattern[p].eq_ignore_ascii_case(&name[n]))
        {
            p += 1;
            n += 1;
        } else if let Some((star_p, star_n)) = star {
            p = star_p + 1;
            n = star_n + 1;
            star = Some((star_p, star_n + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}

fn io_status(
    memory: &mut Memory,
    address: u32,
    status: u32,
    information: u32,
) -> Result<(), KernelError> {
    let mut bytes = [0; 8];
    bytes[..4].copy_from_slice(&status.to_le_bytes());
    bytes[4..].copy_from_slice(&information.to_le_bytes());
    memory.write_bytes(address, &bytes)?;
    Ok(())
}

fn free_range(memory: &Memory, start: u32, size: u32) -> Result<(), KernelError> {
    let end = start
        .checked_add(size)
        .ok_or(KernelError::Invalid("allocation address overflow"))?;
    let mut at = start & !(PAGE - 1);
    while at < end {
        if memory.is_ram_mapped(at) {
            return Err(KernelError::AddressConflict(at));
        }
        at = at
            .checked_add(PAGE)
            .ok_or(KernelError::Invalid("allocation address overflow"))?;
    }
    Ok(())
}

fn list(memory: &mut Memory, address: u32) -> Result<(), KernelError> {
    memory.write32(address, address)?;
    memory.write32(address + 4, address)?;
    Ok(())
}

fn link_thread(memory: &mut Memory, object: u32) -> Result<(), KernelError> {
    let head = PROCESS + 8;
    let tail = memory.read32(head + 4)?;
    let entry = object + 0x104;
    memory.write32(entry, head)?;
    memory.write32(entry + 4, tail)?;
    memory.write32(tail, entry)?;
    memory.write32(head + 4, entry)?;
    Ok(())
}

fn unlink_thread(memory: &mut Memory, object: u32) -> Result<(), KernelError> {
    let entry = object + 0x104;
    let next = memory.read32(entry)?;
    let previous = memory.read32(entry + 4)?;
    memory.write32(previous, next)?;
    memory.write32(next + 4, previous)?;
    list(memory, entry)
}

fn fx_area(memory: &mut Memory, stack_base: u32) -> Result<(), KernelError> {
    let fx = stack_base - FX_SAVE_SIZE;
    memory.write16(fx, 0x027f)?;
    memory.write32(fx + 24, 0x1f80)?;
    Ok(())
}

fn initialize_object(memory: &mut Memory, thread: &Thread, start: u32) -> Result<(), KernelError> {
    let info = thread.info;
    let object = info.object;
    memory.write8(object, 6)?; // Dispatcher ThreadObject.
    memory.write8(object + 2, 0x44)?; // sizeof(KTHREAD) / sizeof(ULONG).
    for offset in [
        8, 0x10, 0x34, 0x3c, 0x5c, 0x7c, 0x90, 0xd0, 0xf8, 0x104, 0x124, 0x134,
    ] {
        list(memory, object + offset)?;
    }
    memory.write32(object + 0x1c, info.stack_base)?;
    memory.write32(object + 0x20, info.stack_limit)?;
    memory.write32(object + 0x24, thread.cpu.regs[ESP])?;
    memory.write32(object + 0x28, info.tls_data)?;
    memory.write8(object + 0x30, 0x0a)?; // NPX state not loaded.
    memory.write8(object + 0x32, 8)?;
    memory.write32(object + 0x44, PROCESS)?;
    memory.write8(object + 0x4b, 1)?; // APC queueable.
    memory.write32(object + 0x6c, 60)?;
    memory.write8(object + 0x70, 8)?;
    memory.write8(object + 0x88, 8)?; // Embedded notification timer.
    memory.write8(object + 0x8a, 10)?;
    memory.write8(object + 0xf0, 5)?; // Embedded semaphore.
    memory.write8(object + 0xf2, 5)?;
    memory.write32(object + 0x100, 2)?;
    memory.write32(object + 0x12c, info.id)?;
    memory.write32(object + 0x130, start)?;
    write_state(memory, info)
}

fn write_state(memory: &mut Memory, info: ThreadInfo) -> Result<(), KernelError> {
    let state = match info.state {
        ThreadState::Ready => 1,
        ThreadState::Running => 2,
        ThreadState::Suspended | ThreadState::Waiting => 5,
        ThreadState::Terminated => 4,
    };
    memory.write8(info.object + 0x2c, state)?;
    memory.write8(info.object + 0x75, info.suspend_count)?;
    memory.write8(
        info.object + 0x77,
        u8::from(info.state == ThreadState::Terminated),
    )?;
    if let Some(status) = info.exit_status {
        memory.write32(info.object + 0x120, status)?;
        memory.write32(info.object + 4, 1)?; // Signal the terminated object.
    }
    Ok(())
}

impl Kernel {
    /// Set up a fresh, not-yet-executed XBE bootstrap context. Its initial
    /// stack receives a kernel return sentinel, not invented argc/argv.
    pub fn new(
        memory: &mut Memory,
        mut bootstrap: Cpu,
        stack_base: u32,
        stack_limit: u32,
    ) -> Result<Self, KernelError> {
        if stack_base & 15 != 0
            || stack_base
                .checked_sub(stack_limit)
                .is_none_or(|n| n < MIN_STACK)
        {
            return Err(KernelError::Invalid("bootstrap stack bounds"));
        }
        let tib_base = stack_base - FX_SAVE_SIZE;
        let esp = bootstrap.regs[ESP].min(tib_base - 4);
        if esp < stack_limit || esp.checked_add(4).is_none_or(|end| end > tib_base) {
            return Err(KernelError::Invalid("bootstrap stack pointer"));
        }
        free_range(memory, KPCR_ADDRESS, PAGE)?;
        free_range(memory, ARENA_BASE, PAGE)?;
        pointer(memory, esp)?;
        pointer(memory, tib_base)?;
        memory.check_write(tib_base, 28)?;
        memory.map_zeroed(KPCR_ADDRESS, PAGE)?;
        memory.map_zeroed(ARENA_BASE, PAGE)?;
        bootstrap.regs[ESP] = esp;
        bootstrap.fs_base = KPCR_ADDRESS;
        bootstrap.eflags |= IF;
        memory.write32(esp, BOOTSTRAP_RETURN)?;
        fx_area(memory, stack_base)?;
        memory.write32(KPCR_ADDRESS + 0x18, KPCR_ADDRESS)?;
        memory.write32(KPCR_ADDRESS + 0x1c, KPCR_ADDRESS)?;
        memory.write32(KPCR_ADDRESS + 0x20, KPCR_ADDRESS + 0x28)?;
        list(memory, KPCR_ADDRESS + 0x50)?;
        list(memory, PROCESS)?;
        list(memory, PROCESS + 8)?;
        memory.write32(PROCESS + 0x10, 1)?;
        memory.write32(PROCESS + 0x14, 60)?;
        memory.write8(PROCESS + 0x18, 8)?;
        let first = Thread {
            info: ThreadInfo {
                id: 4,
                object: ARENA_BASE,
                stack_base,
                stack_limit,
                tls_data: 0,
                state: ThreadState::Running,
                suspend_count: 0,
                exit_status: None,
                base_priority: PROCESS_BASE_PRIORITY,
                disable_boost: false,
            },
            cpu: bootstrap,
            tib: initial_tib(stack_base, stack_limit),
            irql: 0,
        };
        initialize_object(memory, &first, bootstrap.eip)?;
        link_thread(memory, first.info.object)?;
        let kernel = Self {
            cpu: bootstrap,
            settings_profile: SettingsProfile::emulated_retail(),
            av_pack: crate::exports::AV_PACK_HDTV,
            encoder: EncoderSettings::default(),
            display: None,
            threads: vec![first],
            handles: BTreeMap::new(),
            current: Some(0),
            last: 0,
            next_allocation: ARENA_BASE + PAGE,
            next_handle: 0x100,
            critical_sections: CriticalSections::default(),
            shutdown_notifications: None,
            timers: None,
            timer_clocks: Clocks {
                interrupt_100ns: 0,
                system_100ns: 0,
            },
            vmm: Vmm::new(),
            contiguous: Contiguous::new(),
            disk: Disk::new(),
            stall_us: 0,
            dpc_frame: None,
            dpc_stack_top: None,
            interrupt_frames: Vec::new(),
            interrupt_stack_top: None,
            waits: BTreeMap::new(),
            wait_sequence: 0,
            object_pool: (0, 0),
            kernel_stacks: BTreeMap::new(),
            object_types: Vec::new(),
            references: BTreeMap::new(),
            pool: Pool::new(),
            interrupts: BTreeMap::new(),
            devices: BTreeMap::new(),
            optical: None,
            disc_files: BTreeMap::new(),
            scans: BTreeMap::new(),
            next_disc: 1,
            // Explicit cold-boot emulated HDD, not a host/NAS disk capacity.
            filesystem: GuestFs::new(
                vfs::VolumeProfile {
                    allocation_units: 4096,
                    bytes_per_sector: 512,
                    sectors_per_allocation_unit: 32,
                },
                vfs::Limits::default(),
            )?,
            sections: None,
            boot_entry: bootstrap.eip,
        };
        kernel.activate(memory, 0)?;
        Ok(kernel)
    }

    pub fn thread_count(&self) -> usize {
        self.threads.len()
    }

    pub fn live_threads(&self) -> usize {
        self.threads
            .iter()
            .filter(|t| t.info.state != ThreadState::Terminated)
            .count()
    }

    pub fn current_thread_id(&self) -> Option<u32> {
        self.current.map(|n| self.threads[n].info.id)
    }

    /// For diagnostics: each thread's id and state, its instruction and stack pointers (the running
    /// thread's from the live CPU) and the first words of its stack, which for a thread blocked in a
    /// kernel call hold the return address into the title.
    pub fn thread_report(&self, memory: &Memory) -> Vec<(u32, ThreadState, u32, u32, Vec<u32>)> {
        self.threads
            .iter()
            .map(|thread| {
                let cpu = if Some(thread.info.id) == self.current_thread_id() {
                    &self.cpu
                } else {
                    &thread.cpu
                };
                let (eip, esp) = (cpu.eip, cpu.regs[ESP]);
                let stack = (0..6)
                    .filter_map(|i| memory.read32(esp.wrapping_add(4 * i)).ok())
                    .collect();
                (thread.info.id, thread.info.state, eip, esp, stack)
            })
            .collect()
    }

    pub fn thread_info(&self, id: u32) -> Option<ThreadInfo> {
        self.threads
            .iter()
            .find(|t| t.info.id == id)
            .map(|t| t.info)
    }

    /// Attach the source-backed XBE section manager after its preload phase,
    /// before the title executes. Runtime section APIs require this manager;
    /// no source bytes are synthesized for a missing or unloaded section.
    pub fn install_sections(&mut self, sections: Sections) -> Result<(), KernelError> {
        if self.sections.is_some()
            || self.threads.len() != 1
            || self.current != Some(0)
            || self.cpu.eip != self.boot_entry
            || !self.handles.is_empty()
        {
            return Err(KernelError::Invalid(
                "section manager installation requires cold boot, once",
            ));
        }
        if !sections.is_initialized() {
            return Err(SectionError::NotInitialized.into());
        }
        self.sections = Some(sections);
        Ok(())
    }

    /// Replace the bounded in-memory HDD profile/content before guest startup.
    /// The replacement must not contain internal open FileIds.
    pub fn configure_filesystem(&mut self, mut filesystem: GuestFs) -> Result<(), KernelError> {
        if self.threads.len() != 1
            || self.current != Some(0)
            || self.cpu.eip != self.boot_entry
            || !self.handles.is_empty()
            || self.filesystem.open_count() != 0
            || filesystem.open_count() != 0
        {
            return Err(KernelError::Invalid(
                "filesystem configuration requires cold boot without handles",
            ));
        }
        filesystem.set_system_time(self.timer_clocks.system_100ns);
        self.filesystem = filesystem;
        Ok(())
    }

    pub fn filesystem(&self) -> &GuestFs {
        &self.filesystem
    }

    /// Validate the complete per-game E: volume before installing it at boot.
    pub fn restore_data_volume(&mut self, data: &[u8]) -> Result<(), KernelError> {
        let filesystem = self.filesystem.with_data_volume(data)?;
        self.configure_filesystem(filesystem)
    }

    pub fn file_information(&self, handle: u32) -> Result<vfs::FileInfo, u32> {
        match self.handles.get(&handle) {
            Some(Handle::File(file)) => self.filesystem.info(*file).map_err(FsError::status),
            Some(
                Handle::Thread(_)
                | Handle::Raw(_)
                | Handle::Link(_)
                | Handle::Disc(_)
                | Handle::Object(_),
            ) => Err(STATUS_OBJECT_TYPE_MISMATCH),
            None => Err(STATUS_INVALID_HANDLE),
        }
    }

    fn next_handle_value(&self) -> Result<(u32, u32), KernelError> {
        let handle = self.next_handle;
        let next = handle
            .checked_add(4)
            .ok_or(KernelError::InsufficientResources)?;
        if self.handles.contains_key(&handle) {
            return Err(KernelError::Invalid("duplicate kernel handle allocation"));
        }
        Ok((handle, next))
    }

    /// Registered shutdown callbacks in delivery order. Registration does not
    /// invoke them; a shutdown execution path is still required for delivery.
    pub fn shutdown_notifications(
        &self,
        memory: &Memory,
    ) -> Result<Vec<ShutdownNotification>, KernelError> {
        match &self.shutdown_notifications {
            Some(notifications) => Ok(notifications.pending(memory)?),
            None => Ok(Vec::new()),
        }
    }

    pub fn clocks(&self) -> Clocks {
        self.timer_clocks
    }

    /// The earliest timer due time or wait timeout.
    pub fn next_timer_deadline(&self) -> Option<u64> {
        let waits = self.waits.values().filter_map(|wait| wait.deadline).min();
        [self.timers.as_ref().and_then(Timers::next_deadline), waits]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn timer_count(&self) -> usize {
        self.timers.as_ref().map_or(0, Timers::timer_count)
    }

    /// Cheap step-entry check. No guest list validation/allocation on the
    /// execution path when no DPC is pending.
    pub fn has_pending_dpcs(&self) -> bool {
        self.timers
            .as_ref()
            .is_some_and(|timers| timers.queued_dpc_count() != 0)
    }

    pub fn pending_dpcs(&self, memory: &Memory) -> Result<Vec<GuestDpc>, KernelError> {
        match &self.timers {
            Some(timers) => Ok(timers.pending_dpcs(memory)?),
            None => Ok(Vec::new()),
        }
    }

    pub fn take_dpc(&mut self, memory: &mut Memory) -> Result<Option<GuestDpc>, KernelError> {
        match &mut self.timers {
            Some(timers) => Ok(timers.take_dpc(memory)?),
            None => Ok(None),
        }
    }

    /// Advance clocks supplied by the machine's explicit virtual-time model.
    /// CPU instructions and display frames do not call or scale this clock.
    pub fn advance_time(
        &mut self,
        memory: &mut Memory,
        clocks: Clocks,
    ) -> Result<Advance, KernelError> {
        if clocks.interrupt_100ns < self.timer_clocks.interrupt_100ns {
            return Err(TimerError::NonmonotonicInterruptTime.into());
        }
        let advance = match &mut self.timers {
            Some(timers) => timers.advance_time(memory, clocks)?,
            None => Advance {
                expired: Vec::new(),
                queued_dpcs: 0,
            },
        };
        self.timer_clocks = clocks;
        self.filesystem.set_system_time(clocks.system_100ns);
        // Expired timers signal their objects; waits reach their deadlines.
        self.wake_waiters(memory)?;
        Ok(advance)
    }

    /// Allocate page-rounded, zeroed guest storage from the same bounded arena
    /// as thread objects/stacks. A failed reservation leaves the cursor intact.
    pub fn reserve(&mut self, memory: &mut Memory, size: u32) -> Result<u32, KernelError> {
        if size == 0 {
            return Err(KernelError::Invalid("zero-sized kernel reservation"));
        }
        let size =
            round_page(size).ok_or(KernelError::Invalid("kernel reservation size overflow"))?;
        let address = self.next_allocation;
        let end = address
            .checked_add(size)
            .filter(|&end| end <= ARENA_END)
            .ok_or(KernelError::InsufficientResources)?;
        free_range(memory, address, size)?;
        match memory.map_zeroed(address, size) {
            Ok(()) => {}
            Err(MemoryError::LimitExceeded) => return Err(KernelError::InsufficientResources),
            Err(error) => return Err(error.into()),
        }
        self.next_allocation = end;
        Ok(address)
    }

    /// Dynamic kernel objects share physical pages with user mappings,
    /// contiguous allocations and temporary stacks. Skip busy runs while
    /// keeping fixed bootstrap reservations strict.
    fn reserve_dynamic(&mut self, memory: &mut Memory, size: u32) -> Result<u32, KernelError> {
        let saved = self.next_allocation;
        loop {
            match self.reserve(memory, size) {
                Err(KernelError::AddressConflict(page)) => self.next_allocation = page + PAGE,
                Ok(address) => return Ok(address),
                Err(error) => {
                    self.next_allocation = saved;
                    return Err(error);
                }
            }
        }
    }

    fn activate(&self, memory: &mut Memory, index: usize) -> Result<(), KernelError> {
        let thread = &self.threads[index];
        let info = thread.info;
        for (n, &value) in thread.tib.iter().enumerate() {
            memory.write32(KPCR_ADDRESS + n as u32 * 4, value)?;
        }
        memory.write8(KPCR_ADDRESS + 0x24, thread.irql)?;
        memory.write32(KPCR_ADDRESS + 0x28, info.object)?;
        Ok(())
    }

    /// Select the highest-priority ready thread. Rotate among equal priorities,
    /// starting after the last thread that ran. No dynamic priority boosts yet.
    pub fn schedule(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        if self.dpc_frame.is_some() || !self.interrupt_frames.is_empty() {
            return Err(KernelError::Invalid(
                "a thread switch inside a DPC or interrupt service routine",
            ));
        }
        if let Some(current) = self.current.take() {
            let thread = &mut self.threads[current];
            thread.cpu = self.cpu;
            for (n, value) in thread.tib.iter_mut().enumerate() {
                *value = memory.read32(KPCR_ADDRESS + n as u32 * 4)?;
            }
            thread.irql = memory.read8(KPCR_ADDRESS + 0x24)?;
            if thread.info.state == ThreadState::Running {
                thread.info.state = ThreadState::Ready;
                write_state(memory, thread.info)?;
            }
            self.last = current;
        }
        let next = (1..=self.threads.len())
            .map(|distance| (self.last + distance) % self.threads.len())
            .filter(|&i| self.threads[i].info.state == ThreadState::Ready)
            .min_by_key(|&i| std::cmp::Reverse(self.threads[i].info.base_priority));
        if let Some(next) = next {
            self.threads[next].info.state = ThreadState::Running;
            self.cpu = self.threads[next].cpu;
            self.cpu.fs_base = KPCR_ADDRESS;
            self.current = Some(next);
            self.last = next;
            write_state(memory, self.threads[next].info)?;
            self.activate(memory, next)?;
            return Ok(KernelOutcome::Continue);
        }
        Ok(if self.live_threads() == 0 {
            KernelOutcome::Finished
        } else {
            KernelOutcome::Idle
        })
    }

    /// The index of the thread whose KTHREAD is at `object`; anything else
    /// is not a thread the kernel made.
    fn thread_by_object(&self, object: u32) -> Result<usize, KernelError> {
        self.threads
            .iter()
            .position(|thread| thread.info.object == object)
            .ok_or(KernelError::Invalid(
                "a thread service was given an address that is not a thread",
            ))
    }

    /// Records where an OBJECT_TYPE structure the title imported lives.
    pub fn register_object_type(&mut self, address: u32, kind: ObjectKind) {
        if !self.object_types.iter().any(|(a, _)| *a == address) {
            self.object_types.push((address, kind));
        }
    }

    fn arguments<const N: usize>(
        &self,
        memory: &Memory,
    ) -> Result<([u32; N], u32, u32), KernelError> {
        if self.current.is_none() && self.dpc_frame.is_none() && self.interrupt_frames.is_empty() {
            return Err(KernelError::Invalid("no running thread"));
        }
        let sp = self.cpu.regs[ESP];
        let after = sp
            .checked_add((N as u32 + 1) * 4)
            .ok_or(KernelError::Invalid("stdcall stack overflow"))?;
        let return_to = memory.read32(sp)?;
        let mut args = [0; N];
        for (n, arg) in args.iter_mut().enumerate() {
            *arg = memory.read32(sp + (n as u32 + 1) * 4)?;
        }
        Ok((args, return_to, after))
    }

    fn returned(&mut self, return_to: u32, after: u32, status: u32) -> KernelOutcome {
        self.cpu.eip = return_to;
        self.cpu.regs[ESP] = after;
        self.cpu.regs[EAX] = status;
        KernelOutcome::Continue
    }

    /// Only implemented ordinals are accepted. Unknown APIs remain observable
    /// failures so no missing service can silently manufacture progress.
    pub fn dispatch(
        &mut self,
        ordinal: u32,
        memory: &mut Memory,
    ) -> Result<KernelOutcome, KernelError> {
        match ordinal {
            327 | 328 => {
                let ([header], return_to, after) = self.arguments::<1>(memory)?;
                let sections = self.sections.as_mut().ok_or(KernelError::Invalid(
                    "XBE section manager was not installed",
                ))?;
                let result = if ordinal == 327 {
                    sections.load(memory, header)
                } else {
                    sections.unload(memory, header)
                };
                // Cxbx's XeLoadSection specifies INVALID_HANDLE for an unknown
                // section pointer. XeUnloadSection specifies INVALID_PARAMETER
                // for a real section with reference count zero; its invalid-
                // pointer behavior is not established, so it remains diagnostic.
                let status = match result {
                    Ok(_) => STATUS_SUCCESS,
                    Err(SectionError::InvalidHeader { .. }) if ordinal == 327 => {
                        STATUS_INVALID_HANDLE
                    }
                    Err(SectionError::Unloaded) if ordinal == 328 => STATUS_INVALID_PARAMETER,
                    Err(SectionError::Memory(MemoryError::LimitExceeded)) => 0xc000_0017,
                    Err(error) => return Err(error.into()),
                };
                Ok(self.returned(return_to, after, status))
            }
            279 => {
                let ([left, right, case_insensitive], return_to, after) =
                    self.arguments::<3>(memory)?;
                let equal =
                    object::equal_strings(memory, left, right, case_insensitive as u8 != 0)?;
                Ok(self.returned(return_to, after, u32::from(equal)))
            }
            289 => {
                let ([destination, source], return_to, after) = self.arguments::<2>(memory)?;
                object::initialize_ansi_string(memory, destination, source)?;
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            67 => {
                let ([name, target], return_to, after) = self.arguments::<2>(memory)?;
                let name = object::read_name(memory, name)?;
                let target = object::read_name(memory, target)?;
                let status = self
                    .filesystem
                    .create_symbolic_link(&name.bytes, &target.bytes)
                    .map_or_else(FsError::status, |()| STATUS_SUCCESS);
                Ok(self.returned(return_to, after, status))
            }
            69 => {
                let ([name], return_to, after) = self.arguments::<1>(memory)?;
                let name = object::read_name(memory, name)?;
                let status = self
                    .filesystem
                    .delete_symbolic_link(&name.bytes)
                    .map_or_else(FsError::status, |()| STATUS_SUCCESS);
                Ok(self.returned(return_to, after, status))
            }
            202 => self.open_file(memory),
            190 => self.create_file(memory),
            218 => self.query_volume(memory),
            211 => self.query_file_information(memory),
            236 => self.write_file(memory),
            219 => self.read_file(memory),
            226 => self.set_file_information(memory),
            196 | 200 => self.device_io_control(memory, ordinal == 200),
            65 => self.create_device(memory),
            // AvSetDisplayMode(RegisterBase, Step, Mode, Format, Pitch,
            // FrameBuffer) -> next step: the scanout mode and start address. The CRTC,
            // RAMDAC and encoder programming is summarised in `display`.
            3 => {
                let ([base, step, mode, format, pitch, frame_buffer], return_to, after) =
                    self.arguments::<6>(memory)?;
                if base != crate::nv2a::MMIO_BASE || step != 0 {
                    return Err(KernelError::Invalid(
                        "AvSetDisplayMode register base or step",
                    ));
                }
                if mode == 0 {
                    return Err(KernelError::Invalid("AvSetDisplayMode AV_MODE_OFF"));
                }
                let bytes_per_pixel = match format {
                    // LIN_A1R5G5B5, LIN_R5G6B5, LIN_X1R5G5B5.
                    0x10 | 0x11 | 0x1c => 2,
                    // LIN_A8R8G8B8, LIN_X8R8G8B8.
                    0x12 | 0x1e => 4,
                    _ => return Err(KernelError::Invalid("AvSetDisplayMode scanout format")),
                };
                let (width, height) = crtc_visible_size(mode >> 8 & 0xff)
                    .ok_or(KernelError::Invalid("AvSetDisplayMode CRTC timing set"))?;
                if pitch < width * bytes_per_pixel || pitch % 8 != 0 {
                    return Err(KernelError::Invalid("AvSetDisplayMode pitch"));
                }
                memory.write32(crate::nv2a::reg::PCRTC_START, frame_buffer)?;
                self.display = Some(DisplayMode {
                    mode,
                    width,
                    height,
                    format,
                    bytes_per_pixel,
                    pitch,
                    frame_buffer: frame_buffer & 0x07ff_ffff,
                });
                // The next programming step, or 0 when the mode is set (the
                // title calls again once per VBlank until then): one step here.
                Ok(self.returned(return_to, after, 0))
            }
            // AvGetSavedDataAddress: the frame buffer the boot animation or
            // the previous title left on screen. A machine started straight
            // into the title has none.
            1 => {
                let ([], return_to, after) = self.arguments::<0>(memory)?;
                Ok(self.returned(return_to, after, 0))
            }
            // AvSendTVEncoderOption(RegisterBase, Option, Parameter, Result).
            2 => {
                let ([_base, option, parameter, result], return_to, after) =
                    self.arguments::<4>(memory)?;
                match option {
                    AV_QUERY_AV_CAPABILITIES => {
                        output_spans(memory, &[(result, 4)])?;
                        memory.write32(result, self.av_capabilities())?;
                    }
                    AV_OPTION_BLANK_SCREEN => self.encoder.blank = parameter != 0,
                    AV_OPTION_FLICKER_FILTER => {
                        if parameter > 5 {
                            return Err(KernelError::Invalid("flicker filter level above 5"));
                        }
                        self.encoder.flicker_filter = parameter as u8;
                    }
                    AV_OPTION_ENABLE_LUMA_FILTER => self.encoder.luma_filter = parameter != 0,
                    // The interlaced field being scanned out: the encoder's
                    // field signal on GPIO pin 0 (bit 5), inverted, as
                    // Direct3D's VBlank handler reads it too.
                    AV_OPTION_GUESS_FIELD => {
                        output_spans(memory, &[(result, 4)])?;
                        let pin = memory
                            .ports_mut()
                            .read(crate::ports::GPIO_BASE, 1)
                            .map_err(|_| KernelError::Invalid("GPIO field pin"))?;
                        memory.write32(result, !(pin >> 5) & 1)?;
                    }
                    _ => {
                        return Err(KernelError::Invalid(
                            "unimplemented AvSendTVEncoderOption option",
                        ));
                    }
                }
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            // HalReadWritePCISpace: bus 1 device 0 is the NV2A on AGP, whose
            // configuration space PBUS mirrors at 0xfd001800. Other devices
            // are not modeled yet.
            46 => {
                let ([bus, slot, register, buffer, length, write], return_to, after) =
                    self.arguments::<6>(memory)?;
                let (device, function) = (slot & 0x1f, (slot >> 5) & 7);
                if (bus, device, function) != (1, 0, 0) {
                    return Err(KernelError::Invalid(
                        "PCI configuration of a device other than the NV2A",
                    ));
                }
                if register > 0xff || length > 0x100 - register {
                    return Err(KernelError::Invalid(
                        "PCI configuration access past 256 bytes",
                    ));
                }
                if write as u8 == 0 {
                    output_spans(memory, &[(buffer, length as usize)])?;
                    for offset in 0..length {
                        let byte = memory.read8(0xfd00_1800 + register + offset)?;
                        memory.write8(buffer + offset, byte)?;
                    }
                } else {
                    // Whole registers: read-modify-write of the DWORDs touched.
                    let mut bytes = vec![0; length as usize];
                    memory.read_bytes(buffer, &mut bytes)?;
                    let first = register & !3;
                    let last = (register + length).div_ceil(4) * 4;
                    for dword in (first..last).step_by(4) {
                        let mut value = memory.read32(0xfd00_1800 + dword)?.to_le_bytes();
                        for (index, byte) in value.iter_mut().enumerate() {
                            let at = dword + index as u32;
                            if (register..register + length).contains(&at) {
                                *byte = bytes[(at - register) as usize];
                            }
                        }
                        memory.write32(0xfd00_1800 + dword, u32::from_le_bytes(value))?;
                    }
                }
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            // MmClaimGpuInstanceMemory: Direct3D takes the top NumberOfBytes of
            // the NV2A instance memory; the result is the region's end in the
            // cached window and the padding its distance from the top of RAM
            // (64 KiB on a retail console), which is also its PRAMIN offset.
            168 => {
                let ([size, padding_out], return_to, after) = self.arguments::<2>(memory)?;
                if size > contiguous::INSTANCE_SIZE {
                    return Err(KernelError::Invalid(
                        "MmClaimGpuInstanceMemory beyond the 64 KiB instance memory",
                    ));
                }
                output_spans(memory, &[(padding_out, 4)])?;
                memory.write32(padding_out, (64 << 20) - contiguous::INSTANCE_END)?;
                Ok(self.returned(
                    return_to,
                    after,
                    contiguous::PHYSICAL_WINDOW + contiguous::INSTANCE_END,
                ))
            }
            // KeStallExecutionProcessor: the busy wait becomes virtual time.
            151 => {
                let ([microseconds], return_to, after) = self.arguments::<1>(memory)?;
                self.stall_us = self.stall_us.saturating_add(u64::from(microseconds));
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            335 => {
                let ([ctx], ret, sp) = self.arguments::<1>(memory)?;
                sha::init(memory, ctx)?;
                Ok(self.returned(ret, sp, self.cpu.regs[EAX]))
            }
            336 => {
                let ([ctx, data, len], ret, sp) = self.arguments::<3>(memory)?;
                sha::update(memory, ctx, data, len)?;
                Ok(self.returned(ret, sp, self.cpu.regs[EAX]))
            }
            337 => {
                let ([ctx, out], ret, sp) = self.arguments::<2>(memory)?;
                sha::finish(memory, ctx, out)?;
                Ok(self.returned(ret, sp, self.cpu.regs[EAX]))
            }
            340 => {
                let (args, ret, sp) = self.arguments::<7>(memory)?;
                sha::hmac(memory, args)?;
                Ok(self.returned(ret, sp, self.cpu.regs[EAX]))
            }
            // HalGetInterruptVector: vector 0x30 + level, IRQL 27 - level, as
            // the NT HAL the Xbox's derives from (levels 0..=26).
            44 => {
                let ([level, irql_out], return_to, after) = self.arguments::<2>(memory)?;
                if level > 26 {
                    return Ok(self.returned(return_to, after, 0));
                }
                if irql_out != 0 {
                    memory.check_write(irql_out, 1)?;
                    memory.write8(irql_out, (27 - level) as u8)?;
                }
                Ok(self.returned(return_to, after, 0x30 + level))
            }
            // KeInitializeInterrupt: the KINTERRUPT fields (nxdk layout); the
            // dispatch code template is not modeled, nothing jumps into it.
            109 => {
                let ([interrupt, routine, context, vector, irql, mode, share], return_to, after) =
                    self.arguments::<7>(memory)?;
                if !(0x30..=0x30 + 26).contains(&vector) {
                    return Err(KernelError::Invalid(
                        "KeInitializeInterrupt of a vector outside the bus range",
                    ));
                }
                memory.check_write(interrupt, 0x18)?;
                memory.write32(interrupt, routine)?;
                memory.write32(interrupt + 4, context)?;
                memory.write32(interrupt + 8, vector - 0x30)?;
                memory.write32(interrupt + 0x0c, irql & 0xff)?;
                memory.write8(interrupt + 0x10, 0)?;
                memory.write8(interrupt + 0x11, share as u8)?;
                memory.write8(interrupt + 0x12, mode as u8)?;
                memory.write32(interrupt + 0x14, 0)?;
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            // KeSynchronizeExecution. On the uniprocessor Xbox, raising
            // IRQL excludes this ISR. Reuse the four caller stack words
            // for the stdcall callback and its two-word continuation.
            153 => {
                let ([object, routine, context], return_to, after) = self.arguments::<3>(memory)?;
                let level = memory.read8(object.wrapping_add(0x0c))?;
                let old = memory.read8(KPCR_ADDRESS + 0x24)?;
                if level < old || level > 31 {
                    return Err(KernelError::Invalid("invalid synchronization IRQL"));
                }
                let sp = after - 16;
                memory.check_write(sp, 16)?;
                memory.write32(sp, SYNCH_RETURN)?;
                memory.write32(sp + 4, context)?;
                memory.write32(sp + 8, return_to)?;
                memory.write32(sp + 12, u32::from(old))?;
                memory.write8(KPCR_ADDRESS + 0x24, level)?;
                self.cpu.eip = routine;
                Ok(KernelOutcome::Continue)
            }
            // KeConnectInterrupt / KeDisconnectInterrupt: the level's ISR.
            98 | 100 => {
                let ([interrupt], return_to, after) = self.arguments::<1>(memory)?;
                let level = memory.read32(interrupt + 8)?;
                let connected = memory.read8(interrupt + 0x10)? != 0;
                let done = if ordinal == 98 {
                    if connected || self.interrupts.contains_key(&level) {
                        false
                    } else {
                        memory.write8(interrupt + 0x10, 1)?;
                        self.interrupts.insert(level, interrupt);
                        true
                    }
                } else if connected && self.interrupts.get(&level) == Some(&interrupt) {
                    memory.write8(interrupt + 0x10, 0)?;
                    self.interrupts.remove(&level);
                    true
                } else {
                    false
                };
                Ok(self.returned(return_to, after, u32::from(done)))
            }
            // MmLockUnlockBufferPages / MmLockUnlockPhysicalPage: guest RAM is
            // never paged out here, so a lock count would change nothing the
            // title can see; the range must still be real memory.
            175 => {
                let ([base, size, _unlock], return_to, after) = self.arguments::<3>(memory)?;
                let end = base
                    .checked_add(size)
                    .ok_or(KernelError::Invalid("locked buffer wraps"))?;
                let mut page = base & !(PAGE - 1);
                while page < end {
                    if !memory.is_ram_mapped(page) {
                        return Err(KernelError::Invalid(
                            "MmLockUnlockBufferPages of unmapped memory",
                        ));
                    }
                    page += PAGE;
                }
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            176 => {
                let ([physical, _unlock], return_to, after) = self.arguments::<2>(memory)?;
                if !memory.is_ram_mapped(0x8000_0000 | (physical & 0x03ff_ffff))
                    || physical >= 0x0400_0000
                {
                    return Err(KernelError::Invalid(
                        "MmLockUnlockPhysicalPage of unbacked memory",
                    ));
                }
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            203 => {
                let ([handle_out, attributes_address], return_to, after) =
                    self.arguments::<2>(memory)?;
                output_spans(memory, &[(handle_out, 4)])?;
                let attributes = object::read_attributes(memory, attributes_address)?;
                let name = attributes
                    .name
                    .as_ref()
                    .map_or(&[][..], |name| name.bytes.as_slice());
                if !matches!(attributes.root_directory, 0 | object::DOS_DEVICES_DIRECTORY) {
                    return Err(KernelError::Invalid(
                        "symbolic link open relative to a handle",
                    ));
                }
                let status = match self.filesystem.symbolic_link_target(name) {
                    Ok(_) => {
                        let (handle, next) = self.next_handle_value()?;
                        let letter = name[name.len() - 2].to_ascii_uppercase();
                        memory.write32(handle_out, handle)?;
                        self.handles.insert(handle, Handle::Link(letter));
                        self.next_handle = next;
                        STATUS_SUCCESS
                    }
                    Err(error) => error.status(),
                };
                Ok(self.returned(return_to, after, status))
            }
            215 => {
                let ([handle, target_address, returned_length], return_to, after) =
                    self.arguments::<3>(memory)?;
                let Some(&Handle::Link(letter)) = self.handles.get(&handle) else {
                    let status = if self.handles.contains_key(&handle) {
                        STATUS_OBJECT_TYPE_MISMATCH
                    } else {
                        STATUS_INVALID_HANDLE
                    };
                    return Ok(self.returned(return_to, after, status));
                };
                let target = self
                    .filesystem
                    .symbolic_link_target(&[letter, b':'])?
                    .to_vec();
                // LinkTarget is an OBJECT_STRING: Length, MaximumLength, Buffer.
                let mut header = [0; 8];
                memory.read_bytes(target_address, &mut header)?;
                let maximum = u16::from_le_bytes([header[2], header[3]]) as usize;
                let buffer = u32::from_le_bytes(header[4..].try_into().unwrap());
                if returned_length != 0 {
                    output_spans(memory, &[(returned_length, 4)])?;
                }
                let status = if maximum < target.len() {
                    STATUS_BUFFER_TOO_SMALL
                } else {
                    output_spans(
                        memory,
                        &[(target_address, 2), (buffer, target.len().max(1))],
                    )?;
                    memory.write_bytes(buffer, &target)?;
                    memory.write16(target_address, target.len() as u16)?;
                    STATUS_SUCCESS
                };
                if returned_length != 0 {
                    memory.write32(returned_length, target.len() as u32)?;
                }
                Ok(self.returned(return_to, after, status))
            }
            184 => {
                let ([base_out, zero_bits, size_out, allocation_type, protect], return_to, after) =
                    self.arguments::<5>(memory)?;
                pointer(memory, base_out)?;
                pointer(memory, size_out)?;
                for left in 0..4 {
                    for right in 0..4 {
                        if memory.physical_address(base_out + left)?
                            == memory.physical_address(size_out + right)?
                        {
                            return Err(KernelError::Invalid(
                                "overlapping virtual-memory output pointers",
                            ));
                        }
                    }
                }
                let base = memory.read32(base_out)?;
                let size = memory.read32(size_out)?;
                // A recommit can revoke user write permission. Reject this
                // unsupported self-modifying output case before changing VMM
                // state; cached kernel views retain their independent rights.
                if allocation_type & 0x1000 != 0
                    && matches!(protect, 1 | 2 | 0x10 | 0x20)
                    && base != 0
                    && size != 0
                {
                    let alignment = if allocation_type & 0x2000 != 0 {
                        0xffff
                    } else {
                        0xfff
                    };
                    let start = u64::from(base & !alignment);
                    let end = (u64::from(base) + u64::from(size) + 0xfff) & !0xfff;
                    if end <= 0x8000_0000
                        && [base_out, size_out].into_iter().any(|pointer| {
                            u64::from(pointer) < end && u64::from(pointer) + 4 > start
                        })
                    {
                        return Err(KernelError::Invalid(
                            "nonwritable commit would revoke a virtual-memory output pointer",
                        ));
                    }
                }
                let status =
                    match self
                        .vmm
                        .allocate(memory, base, zero_bits, size, allocation_type, protect)
                    {
                        Ok(region) => {
                            memory.write32(base_out, region.base)?;
                            memory.write32(size_out, region.size)?;
                            STATUS_SUCCESS
                        }
                        Err(vmm::Error::InvalidParameter(_)) => STATUS_INVALID_PARAMETER,
                        Err(vmm::Error::UnsupportedProtection { .. }) => 0xc000_0045,
                        Err(vmm::Error::ConflictingAddresses) => 0xc000_0018,
                        Err(
                            vmm::Error::AddressSpaceExhausted
                            | vmm::Error::LimitExceeded
                            | vmm::Error::Memory(MemoryError::LimitExceeded),
                        ) => 0xc000_0017,
                        Err(error) => return Err(error.into()),
                    };
                Ok(self.returned(return_to, after, status))
            }
            // NtFreeVirtualMemory(BaseAddress, FreeSize, FreeType): decommit or
            // release pages of an NtAllocateVirtualMemory region. A size of 0
            // with MEM_RELEASE frees the whole region the base starts. The
            // pages actually freed are written back.
            199 => {
                let ([base_out, size_out, free_type], return_to, after) =
                    self.arguments::<3>(memory)?;
                pointer(memory, base_out)?;
                pointer(memory, size_out)?;
                let base = memory.read32(base_out)?;
                let size = memory.read32(size_out)?;
                let status = match self.vmm.free(memory, base, size, free_type) {
                    Ok(region) => {
                        // The pointers cannot be in what was just freed: the
                        // write that follows would then fault.
                        memory.write32(base_out, region.base)?;
                        memory.write32(size_out, region.size)?;
                        STATUS_SUCCESS
                    }
                    Err(vmm::Error::InvalidParameter(_)) => STATUS_INVALID_PARAMETER,
                    Err(vmm::Error::NotReserved | vmm::Error::NotCommitted) => 0xc000_00a0,
                    Err(vmm::Error::ConflictingAddresses) => 0xc000_001a,
                    Err(error) => return Err(error.into()),
                };
                Ok(self.returned(return_to, after, status))
            }
            // KeSetEvent(Event, Increment, Wait): the previous state. Waiters
            // become ready; the caller keeps running.
            145 => {
                let ([event, _increment, _wait], return_to, after) = self.arguments::<3>(memory)?;
                let previous = dispatcher::set_event(memory, event)?;
                self.wake_waiters(memory)?;
                Ok(self.returned(return_to, after, previous))
            }
            // KeWaitForSingleObject(Object, WaitReason, WaitMode, Alertable,
            // Timeout). No APCs are ever queued, so alertable waits only end
            // by their objects or timeout.
            159 => {
                let ([object, _reason, _mode, _alertable, timeout], return_to, after) =
                    self.arguments::<5>(memory)?;
                let timeout = self.timeout(memory, timeout)?;
                self.wait(
                    memory,
                    vec![object],
                    false,
                    timeout,
                    STATUS_TIMEOUT,
                    return_to,
                    after,
                )
            }
            // KeWaitForMultipleObjects(Count, Object[], WaitType, WaitReason,
            // WaitMode, Alertable, Timeout, WaitBlockArray).
            158 => {
                let (
                    [
                        count,
                        array,
                        wait_type,
                        _reason,
                        _mode,
                        _alertable,
                        timeout,
                        _blocks,
                    ],
                    return_to,
                    after,
                ) = self.arguments::<8>(memory)?;
                if count == 0 || count > MAXIMUM_WAIT_OBJECTS || wait_type > 1 {
                    return Err(KernelError::Invalid(
                        "KeWaitForMultipleObjects count or wait type",
                    ));
                }
                let objects = (0..count)
                    .map(|index| memory.read32(array + index * 4))
                    .collect::<Result<Vec<_>, _>>()?;
                let timeout = self.timeout(memory, timeout)?;
                self.wait(
                    memory,
                    objects,
                    wait_type == 0,
                    timeout,
                    STATUS_TIMEOUT,
                    return_to,
                    after,
                )
            }
            // KeDelayExecutionThread(WaitMode, Alertable, Interval): a wait on
            // nothing; a zero interval yields.
            99 => {
                let ([_mode, _alertable, interval], return_to, after) =
                    self.arguments::<3>(memory)?;
                if interval == 0 {
                    return Err(KernelError::Invalid(
                        "KeDelayExecutionThread without an interval",
                    ));
                }
                match self.timeout(memory, interval)? {
                    Timeout::Poll => self.yield_thread(memory, return_to, after),
                    timeout => self.wait(
                        memory,
                        Vec::new(),
                        false,
                        timeout,
                        STATUS_SUCCESS,
                        return_to,
                        after,
                    ),
                }
            }
            // NtYieldExecution: other ready threads run first.
            238 => {
                let ([], return_to, after) = self.arguments::<0>(memory)?;
                self.yield_thread(memory, return_to, after)
            }
            // ObReferenceObjectByHandle(Handle, ObjectType, ReturnedObject):
            // the object a handle names. Objects are never freed, so no
            // reference is counted; ObjectType, when given, must be the
            // OBJECT_TYPE of the handle's kind.
            246 => {
                let ([handle, object_type, out], return_to, after) = self.arguments::<3>(memory)?;
                memory.check_write(out, 4)?;
                let expected = if object_type == 0 {
                    None
                } else {
                    let kind = self
                        .object_types
                        .iter()
                        .find(|(address, _)| *address == object_type)
                        .map(|&(_, kind)| kind);
                    Some(kind.ok_or(KernelError::Invalid(
                        "ObReferenceObjectByHandle with an object type the kernel does not model",
                    ))?)
                };
                let (object, kind) = match self.handles.get(&handle) {
                    Some(&Handle::Thread(index)) => {
                        (self.threads[index].info.object, ObjectKind::Thread)
                    }
                    // NtCreateEvent is the only source of these.
                    Some(&Handle::Object(object)) => (object, ObjectKind::Event),
                    Some(_) => {
                        return Err(KernelError::Invalid(
                            "ObReferenceObjectByHandle on a file, device or link handle",
                        ));
                    }
                    // NtCurrentThread().
                    None if handle == 0xffff_fffe => {
                        let index = self
                            .current
                            .ok_or(KernelError::Invalid("no running thread"))?;
                        (self.threads[index].info.object, ObjectKind::Thread)
                    }
                    None => return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE)),
                };
                if expected.is_some_and(|expected| expected != kind) {
                    return Ok(self.returned(return_to, after, STATUS_OBJECT_TYPE_MISMATCH));
                }
                memory.write32(out, object)?;
                *self.references.entry(object).or_insert(0) += 1;
                Ok(self.returned(return_to, after, STATUS_SUCCESS))
            }
            // The fastcall ObfDereferenceObject (250) and ObfReferenceObject
            // (251), Object in ECX. Objects are never freed, so a reference
            // only has to have been taken: dropping one that was not (the
            // handle's own) would delete the object, which the kernel does not do.
            250 | 251 => {
                let ([], return_to, after) = self.arguments::<0>(memory)?;
                let object = self.cpu.regs[ECX];
                let known = self
                    .threads
                    .iter()
                    .any(|thread| thread.info.object == object)
                    || self
                        .handles
                        .values()
                        .any(|handle| matches!(handle, Handle::Object(o) if *o == object));
                if !known {
                    return Err(KernelError::Invalid(
                        "a reference count change on an address that is not a kernel object the title holds",
                    ));
                }
                if ordinal == 251 {
                    *self.references.entry(object).or_insert(0) += 1;
                } else {
                    match self.references.get_mut(&object) {
                        Some(count) if *count > 1 => *count -= 1,
                        Some(_) => {
                            self.references.remove(&object);
                        }
                        None => {
                            return Err(KernelError::Invalid(
                                "ObfDereferenceObject of an object with no reference taken",
                            ));
                        }
                    }
                }
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            // NtCreateEvent(EventHandle, ObjectAttributes, EventType,
            // InitialState): an unnamed event behind a handle.
            189 => {
                let ([handle_out, attributes, event_type, initial], return_to, after) =
                    self.arguments::<4>(memory)?;
                if attributes != 0 && object::read_attributes(memory, attributes)?.name.is_some() {
                    return Err(KernelError::Invalid("named events are not implemented"));
                }
                if event_type > 1 {
                    return Ok(self.returned(return_to, after, STATUS_INVALID_PARAMETER));
                }
                memory.check_write(handle_out, 4)?;
                let event = self.allocate_object(memory, dispatcher::EVENT_SIZE as u32)?;
                dispatcher::initialize_event(memory, event, event_type, initial as u8 != 0)?;
                let (handle, next) = self.next_handle_value()?;
                memory.write32(handle_out, handle)?;
                self.handles.insert(handle, Handle::Object(event));
                self.next_handle = next;
                Ok(self.returned(return_to, after, STATUS_SUCCESS))
            }
            // NtSetEvent(EventHandle, PreviousState).
            225 => {
                let ([handle, previous_out], return_to, after) = self.arguments::<2>(memory)?;
                let event = match self.handles.get(&handle) {
                    Some(&Handle::Object(event)) => event,
                    Some(_) => {
                        return Ok(self.returned(return_to, after, STATUS_OBJECT_TYPE_MISMATCH));
                    }
                    None => return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE)),
                };
                if previous_out != 0 {
                    memory.check_write(previous_out, 4)?;
                }
                let previous = dispatcher::set_event(memory, event)?;
                if previous_out != 0 {
                    memory.write32(previous_out, previous)?;
                }
                self.wake_waiters(memory)?;
                Ok(self.returned(return_to, after, STATUS_SUCCESS))
            }
            // NtWaitForSingleObject(Handle, Alertable, Timeout) and
            // NtWaitForSingleObjectEx(Handle, WaitMode, Alertable, Timeout).
            233 | 234 => {
                let (handle, timeout, return_to, after) = if ordinal == 233 {
                    let ([handle, _alertable, timeout], return_to, after) =
                        self.arguments::<3>(memory)?;
                    (handle, timeout, return_to, after)
                } else {
                    let ([handle, _mode, _alertable, timeout], return_to, after) =
                        self.arguments::<4>(memory)?;
                    (handle, timeout, return_to, after)
                };
                let object = match self.handles.get(&handle) {
                    Some(&Handle::Object(object)) => object,
                    Some(&Handle::Thread(index)) => self.threads[index].info.object,
                    Some(_) => return Err(KernelError::Invalid("a wait on a file or link handle")),
                    None => return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE)),
                };
                let timeout = self.timeout(memory, timeout)?;
                self.wait(
                    memory,
                    vec![object],
                    false,
                    timeout,
                    STATUS_TIMEOUT,
                    return_to,
                    after,
                )
            }
            // ExAllocatePool(Size) and ExAllocatePoolWithTag(Size, Tag): NULL
            // when the arena is exhausted.
            14 | 15 => {
                let (size, tag, return_to, after) = if ordinal == 14 {
                    let ([size], return_to, after) = self.arguments::<1>(memory)?;
                    (size, u32::from_le_bytes(*b"None"), return_to, after)
                } else {
                    let ([size, tag], return_to, after) = self.arguments::<2>(memory)?;
                    (size, tag, return_to, after)
                };
                let address = self.pool_allocate(memory, size, tag)?;
                Ok(self.returned(return_to, after, address))
            }
            // ExFreePool(P).
            17 => {
                let ([address], return_to, after) = self.arguments::<1>(memory)?;
                self.pool.free(address)?;
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            // ExQueryPoolBlockSize(PoolBlock).
            23 => {
                let ([address], return_to, after) = self.arguments::<1>(memory)?;
                let usable = self.pool.block(address)?.usable;
                Ok(self.returned(return_to, after, usable))
            }
            // KeInsertQueueDpc: FALSE when the DPC is already queued (it keeps
            // its first arguments). Callable from a service routine.
            119 => {
                let ([dpc, argument1, argument2], return_to, after) =
                    self.arguments::<3>(memory)?;
                if self.timers.is_none() {
                    let heads = self.reserve_dynamic(memory, 16)?;
                    self.timers = Some(Timers::new(memory, heads, heads + 8, self.timer_clocks)?);
                }
                let inserted = self
                    .timers
                    .as_mut()
                    .ok_or(KernelError::Invalid("DPC queue was not initialized"))?
                    .queue_dpc(memory, dpc, argument1, argument2)?;
                Ok(self.returned(return_to, after, u32::from(inserted)))
            }
            // KeCancelTimer: remove only a pending timer. A DPC queued
            // before cancellation still runs.
            97 => {
                let ([timer], return_to, after) = self.arguments::<1>(memory)?;
                let cancelled = match &mut self.timers {
                    Some(timers) => timers.cancel(memory, timer)?,
                    None => {
                        timers::validate_unqueued_timer(memory, timer)?;
                        false
                    }
                };
                Ok(self.returned(return_to, after, u32::from(cancelled)))
            }
            149 => {
                let ([timer, low, high, dpc], return_to, after) = self.arguments::<4>(memory)?;
                let due = (u64::from(low) | (u64::from(high) << 32)) as i64;
                let inserted =
                    timers::validate_set_request(memory, self.timer_clocks, timer, due, 0, dpc)?;
                if self.timers.is_none() {
                    if inserted {
                        return Err(TimerError::CorruptState(timer).into());
                    }
                    let heads = self.reserve_dynamic(memory, 16)?;
                    self.timers = Some(Timers::new(memory, heads, heads + 8, self.timer_clocks)?);
                }
                let old = self
                    .timers
                    .as_mut()
                    .ok_or(KernelError::Invalid("timer queues were not initialized"))?
                    .set_timer(memory, timer, due, 0, dpc)?;
                Ok(self.returned(return_to, after, u32::from(old)))
            }
            // KeSetDisableBoostThread(Thread, Disable): the previous flag.
            144 => {
                let ([thread, disable], return_to, after) = self.arguments::<2>(memory)?;
                let index = self.thread_by_object(thread)?;
                let old = self.threads[index].info.disable_boost;
                self.threads[index].info.disable_boost = disable != 0;
                Ok(self.returned(return_to, after, u32::from(old)))
            }
            207 => self.query_directory_file(memory),
            // MmCreateKernelStack(NumberOfBytes, DebuggerThread): a zeroed,
            // page-rounded stack from the kernel arena, returned as the
            // address above its top. Temporary stacks use free runs in
            // the arena, including holes left by earlier deletions.
            169 => {
                let ([bytes, debugger], return_to, after) = self.arguments::<2>(memory)?;
                if bytes == 0 || bytes > MAX_STACK {
                    return Err(KernelError::Invalid(
                        "MmCreateKernelStack with a size outside 1..=MAX_STACK",
                    ));
                }
                if debugger & 0xff != 0 {
                    return Err(KernelError::Invalid(
                        "MmCreateKernelStack for a debugger thread",
                    ));
                }
                let size =
                    round_page(bytes).ok_or(KernelError::Invalid("kernel stack size overflow"))?;
                let Some(page) = memory.find_free_physical_run(
                    size / PAGE,
                    1,
                    Memory::physical_alias(ARENA_BASE) / PAGE,
                    Memory::physical_alias(ARENA_END) / PAGE,
                    false,
                ) else {
                    return Ok(self.returned(return_to, after, 0));
                };
                let base = 0x8000_0000 | page * PAGE;
                match memory.map_zeroed(base, size) {
                    Ok(()) => {}
                    Err(MemoryError::LimitExceeded) => {
                        return Ok(self.returned(return_to, after, 0));
                    }
                    Err(error) => return Err(error.into()),
                }
                self.kernel_stacks.insert(base + size, size);
                Ok(self.returned(return_to, after, base + size))
            }
            // MmDeleteKernelStack(EndAddress, BaseAddress): ends a stack
            // MmCreateKernelStack made. EndAddress is what that returned;
            // BaseAddress is the top or the bottom of the same stack.
            170 => {
                let ([end, base], return_to, after) = self.arguments::<2>(memory)?;
                let &size = self.kernel_stacks.get(&end).ok_or(KernelError::Invalid(
                    "MmDeleteKernelStack of an address MmCreateKernelStack did not return",
                ))?;
                if base != end && base != end - size {
                    return Err(KernelError::Invalid(
                        "MmDeleteKernelStack with a base that is neither the stack's top nor its bottom",
                    ));
                }
                memory.release_physical_pages(
                    Memory::physical_alias(end - size) / PAGE,
                    size / PAGE,
                )?;
                self.kernel_stacks.remove(&end);
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            // KeQueryBasePriorityThread(Thread): the thread's priority
            // increment, its base priority less the process's 8.
            124 => {
                let ([thread], return_to, after) = self.arguments::<1>(memory)?;
                let index = self.thread_by_object(thread)?;
                let increment = self.threads[index].info.base_priority - PROCESS_BASE_PRIORITY;
                Ok(self.returned(return_to, after, increment as u32))
            }
            // KeSetBasePriorityThread(Thread, Increment): the previous
            // increment (as KeQueryBasePriorityThread returns it). The new base
            // priority is the process's 8 plus Increment: -2..2 for
            // THREAD_PRIORITY_LOWEST..HIGHEST, and 16 and -16 (what XAPI's
            // SetThreadPriority passes for TIME_CRITICAL and IDLE) saturate at
            // the ends of the variable range, 15 and 1.
            143 => {
                let ([thread, increment], return_to, after) = self.arguments::<2>(memory)?;
                let increment = increment as i32;
                if !(-16..=16).contains(&increment) {
                    return Err(KernelError::Invalid(
                        "KeSetBasePriorityThread with an increment outside -16..16",
                    ));
                }
                let index = self.thread_by_object(thread)?;
                let old = self.threads[index].info.base_priority - PROCESS_BASE_PRIORITY;
                self.threads[index].info.base_priority =
                    (PROCESS_BASE_PRIORITY + increment).clamp(1, 15);
                Ok(self.returned(return_to, after, old as u32))
            }
            301 => {
                let ([status], return_to, after) = self.arguments::<1>(memory)?;
                Ok(self.returned(return_to, after, status::ntstatus_to_dos_error(status)))
            }
            24 => {
                let (
                    [
                        index,
                        type_address,
                        value_address,
                        value_length,
                        result_length_address,
                    ],
                    return_to,
                    after,
                ) = self.arguments::<5>(memory)?;
                let status = settings::query(
                    memory,
                    &self.settings_profile,
                    SettingsQuery {
                        index,
                        type_address,
                        value_address,
                        value_length,
                        result_length_address,
                    },
                )?;
                Ok(self.returned(return_to, after, status))
            }
            47 => self.register_shutdown_notification(memory),
            107 => {
                let ([address, routine, context], return_to, after) =
                    self.arguments::<3>(memory)?;
                dispatcher::initialize_dpc(memory, address, routine, context)?;
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            113 => {
                let ([address, timer_type], return_to, after) = self.arguments::<2>(memory)?;
                dispatcher::initialize_timer(memory, address, timer_type)?;
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            165 | 166 => {
                let (size, lowest, highest, alignment, protect, return_to, after) =
                    if ordinal == 165 {
                        let ([size], return_to, after) = self.arguments::<1>(memory)?;
                        (size, 0, u32::MAX, 0, PAGE_READWRITE, return_to, after)
                    } else {
                        let ([size, lowest, highest, alignment, protect], return_to, after) =
                            self.arguments::<5>(memory)?;
                        (size, lowest, highest, alignment, protect, return_to, after)
                    };
                let base = self
                    .contiguous
                    .allocate(memory, size, lowest, highest, alignment, protect)?;
                Ok(self.returned(return_to, after, base.unwrap_or(0)))
            }
            171 => {
                let ([base], return_to, after) = self.arguments::<1>(memory)?;
                self.contiguous.free(memory, base)?;
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            173 => {
                let ([address], return_to, after) = self.arguments::<1>(memory)?;
                let physical = memory.physical_address(address)?;
                Ok(self.returned(return_to, after, physical))
            }
            178 => {
                let ([base, size, persist], return_to, after) = self.arguments::<3>(memory)?;
                self.contiguous.persist(base, size, persist as u8 != 0)?;
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            179 => {
                let ([address], return_to, after) = self.arguments::<1>(memory)?;
                let protect = match self.contiguous.protect(address) {
                    Some(protect) => protect,
                    None => {
                        let info = self.vmm.query(memory, address)?;
                        if info.state != vmm::MEM_COMMIT {
                            return Err(KernelError::Invalid(
                                "MmQueryAddressProtect of memory that is not committed",
                            ));
                        }
                        info.protect
                    }
                };
                Ok(self.returned(return_to, after, protect))
            }
            180 => {
                let ([address], return_to, after) = self.arguments::<1>(memory)?;
                let size = self.contiguous.size(address).ok_or(KernelError::Invalid(
                    "MmQueryAllocationSize outside contiguous memory",
                ))?;
                Ok(self.returned(return_to, after, size))
            }
            182 => {
                let ([base, size, protect], return_to, after) = self.arguments::<3>(memory)?;
                self.contiguous.set_protect(base, size, protect)?;
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            // KeQueryPerformanceCounter: the time-stamp counter, which the
            // Xbox kernel reads with RDTSC; KeQueryPerformanceFrequency is
            // the Pentium III's 733.33 MHz (Cxbx XBOX_PERFORMANCE_FREQUENCY).
            126 | 127 => {
                let ([], return_to, after) = self.arguments::<0>(memory)?;
                let value = if ordinal == 126 {
                    self.cpu.tsc
                } else {
                    PERFORMANCE_FREQUENCY
                };
                self.cpu.regs[EDX] = (value >> 32) as u32;
                Ok(self.returned(return_to, after, value as u32))
            }
            128 => {
                let ([time], return_to, after) = self.arguments::<1>(memory)?;
                output_spans(memory, &[(time, 8)])?;
                memory.write_bytes(time, &self.timer_clocks.system_100ns.to_le_bytes())?;
                Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
            }
            // KeRaiseIrqlToDpcLevel (stdcall) and the fastcall KfRaiseIrql /
            // KfLowerIrql, NewIrql in CL. The old IRQL returns in AL.
            129 | 160 | 161 => {
                let ([], return_to, after) = self.arguments::<0>(memory)?;
                let old = memory.read8(KPCR_ADDRESS + 0x24)?;
                let new = if ordinal == 129 {
                    2
                } else {
                    self.cpu.regs[ECX] as u8
                };
                let valid = if ordinal == 161 {
                    new <= old
                } else {
                    new >= old
                };
                if !valid || new > 31 {
                    return Err(KernelError::Invalid("IRQL change in the wrong direction"));
                }
                memory.write8(KPCR_ADDRESS + 0x24, new)?;
                let eax = if ordinal == 161 {
                    self.cpu.regs[EAX]
                } else {
                    (self.cpu.regs[EAX] & !0xff) | u32::from(old)
                };
                Ok(self.returned(return_to, after, eax))
            }
            255 => self.create_thread(memory),
            258 => {
                let ([status], _, _) = self.arguments::<1>(memory)?;
                self.terminate(memory, status)
            }
            224 => self.resume_thread(memory),
            231 => self.suspend_thread(memory),
            187 => self.close(memory),
            277 => self.enter_critical_section(memory),
            291 => self.initialize_critical_section(memory),
            294 => self.leave_critical_section(memory),
            306 => self.try_critical_section(memory),
            _ => Err(KernelError::UnsupportedOrdinal(ordinal)),
        }
    }

    fn open_file(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let (
            [
                handle_out,
                desired_access,
                attributes_address,
                status_out,
                share_access,
                options,
            ],
            return_to,
            after,
        ) = self.arguments::<6>(memory)?;
        self.open_file_args(
            memory,
            [
                handle_out,
                desired_access,
                attributes_address,
                status_out,
                share_access,
                options,
                1,
                0,
            ],
            return_to,
            after,
        )
    }

    fn create_file(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let (
            [
                handle_out,
                desired_access,
                attributes_address,
                status_out,
                allocation_size,
                file_attributes,
                share_access,
                disposition,
                options,
            ],
            return_to,
            after,
        ) = self.arguments::<9>(memory)?;
        // FILE_ATTRIBUTE_NORMAL means no additional metadata flags. Directory
        // type is represented by FILE_DIRECTORY_FILE and the GuestFs node.
        // Read-only, hidden, system and archive are kept by the filesystem;
        // initial preallocation is not modeled and stays an explicit stop.
        if !vfs::attributes_supported(file_attributes) {
            return Err(KernelError::Invalid(
                "unimplemented file attribute metadata",
            ));
        }
        if allocation_size != 0 {
            let mut bytes = [0; 8];
            memory.read_bytes(allocation_size, &mut bytes)?;
            if i64::from_le_bytes(bytes) != 0 {
                return Err(KernelError::Invalid(
                    "unimplemented initial file allocation size",
                ));
            }
        }
        self.open_file_args(
            memory,
            [
                handle_out,
                desired_access,
                attributes_address,
                status_out,
                share_access,
                options,
                disposition,
                file_attributes,
            ],
            return_to,
            after,
        )
    }

    fn open_file_args(
        &mut self,
        memory: &mut Memory,
        args: [u32; 8],
        return_to: u32,
        after: u32,
    ) -> Result<KernelOutcome, KernelError> {
        let [
            handle_out,
            desired_access,
            attributes_address,
            status_out,
            share_access,
            options,
            disposition,
            file_attributes,
        ] = args;
        output_spans(memory, &[(handle_out, 4), (status_out, 8)])?;
        let attributes = object::read_attributes(memory, attributes_address)?;
        if attributes.attributes & !object::OBJ_CASE_INSENSITIVE != 0 {
            return Err(KernelError::Invalid("unsupported object attribute flags"));
        }
        let disposition = match vfs::Disposition::try_from(disposition) {
            Ok(disposition) => disposition,
            Err(error) => {
                io_status(memory, status_out, error.status(), 0)?;
                return Ok(self.returned(return_to, after, error.status()));
            }
        };
        let root = match attributes.root_directory {
            0 => Root::Namespace,
            object::DOS_DEVICES_DIRECTORY => Root::DosDevices,
            handle => match self.handles.get(&handle) {
                Some(Handle::File(file)) => Root::Directory(*file),
                // Resolved against the disc below; GuestFs never sees it.
                Some(Handle::Disc(_)) => Root::Directory(FileId::DISC),
                Some(Handle::Thread(_) | Handle::Raw(_) | Handle::Link(_) | Handle::Object(_)) => {
                    io_status(memory, status_out, STATUS_OBJECT_TYPE_MISMATCH, 0)?;
                    return Ok(self.returned(return_to, after, STATUS_OBJECT_TYPE_MISMATCH));
                }
                None => {
                    io_status(memory, status_out, STATUS_INVALID_HANDLE, 0)?;
                    return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE));
                }
            },
        };
        let (handle, next) = match self.next_handle_value() {
            Ok(pair) => pair,
            Err(KernelError::InsufficientResources) => {
                io_status(memory, status_out, STATUS_INSUFFICIENT_RESOURCES, 0)?;
                return Ok(self.returned(return_to, after, STATUS_INSUFFICIENT_RESOURCES));
            }
            Err(error) => return Err(error),
        };
        let path = attributes
            .name
            .as_ref()
            .map_or(&[][..], |name| name.bytes.as_slice());
        // The DVD: \Device\CdRom0 and the drive links leading to it, or a
        // name relative to a directory opened on it.
        let disc_path = match root {
            Root::Directory(_) => None,
            _ => self
                .filesystem
                .expand_links(root, path)
                .ok()
                .and_then(|absolute| {
                    let device = absolute.get(..CDROM.len())?;
                    let rest = &absolute[CDROM.len()..];
                    (device.eq_ignore_ascii_case(CDROM) && (rest.is_empty() || rest[0] == b'\\'))
                        .then(|| rest.to_vec())
                }),
        };
        let relative = match self.handles.get(&attributes.root_directory) {
            Some(&Handle::Disc(id)) if root == Root::Directory(FileId::DISC) => {
                let mut joined = self.disc_files[&id].path.clone().into_bytes();
                joined.push(b'\\');
                joined.extend_from_slice(path);
                Some(joined)
            }
            _ => None,
        };
        if let Some(disc_path) = disc_path.or(relative) {
            let status = self.open_disc(
                &disc_path,
                desired_access,
                disposition,
                options,
                handle,
                next,
            )?;
            if status != STATUS_SUCCESS {
                io_status(memory, status_out, status, 0)?;
            } else {
                memory.write32(handle_out, handle)?;
                io_status(memory, status_out, STATUS_SUCCESS, vfs::FILE_OPENED)?;
            }
            return Ok(self.returned(return_to, after, status));
        }
        // The device itself, not its root directory (FILE_DIRECTORY_FILE)
        // or a file on its volume: sector access, as XAPI uses to format.
        if root == Root::Namespace
            && options & vfs::FILE_DIRECTORY_FILE == 0
            && let Some(partition) = disk::raw_device(path)
        {
            if !matches!(
                disposition,
                vfs::Disposition::Open | vfs::Disposition::OpenIf
            ) {
                return Err(KernelError::Invalid(
                    "unimplemented create disposition of a raw partition",
                ));
            }
            memory.write32(handle_out, handle)?;
            io_status(memory, status_out, STATUS_SUCCESS, vfs::FILE_OPENED)?;
            let synchronous =
                options & (vfs::FILE_SYNCHRONOUS_IO_ALERT | vfs::FILE_SYNCHRONOUS_IO_NONALERT) != 0;
            let raw = RawHandle {
                partition,
                access: desired_access,
                synchronous,
                position: 0,
            };
            self.handles.insert(handle, Handle::Raw(raw));
            self.next_handle = next;
            return Ok(self.returned(return_to, after, STATUS_SUCCESS));
        }
        let request = OpenRequest {
            root,
            path,
            case_insensitive: attributes.attributes & object::OBJ_CASE_INSENSITIVE != 0,
            desired_access,
            share_access,
            options,
            disposition,
            file_attributes,
        };
        match self.filesystem.open(request) {
            Ok(opened) => {
                memory.write32(handle_out, handle)?;
                io_status(memory, status_out, STATUS_SUCCESS, opened.information)?;
                self.handles.insert(handle, Handle::File(opened.id));
                self.next_handle = next;
                Ok(self.returned(return_to, after, STATUS_SUCCESS))
            }
            Err(error) => {
                let status = error.status();
                io_status(memory, status_out, status, 0)?;
                Ok(self.returned(return_to, after, status))
            }
        }
    }

    fn query_volume(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let ([handle, status_out, information, length, information_class], return_to, after) =
            self.arguments::<5>(memory)?;
        if information_class != 3 {
            return Err(KernelError::Invalid(
                "unimplemented volume information class",
            ));
        }
        // Cxbx's Xbox I/O-manager contract validates this fixed class before
        // object lookup. An undersized FILE_FS_SIZE_INFORMATION is not copied.
        if length < 24 {
            return Ok(self.returned(return_to, after, STATUS_INFO_LENGTH_MISMATCH));
        }
        output_spans(memory, &[(status_out, 8), (information, 24)])?;
        let file = match self.handles.get(&handle) {
            Some(Handle::File(file)) => *file,
            Some(
                Handle::Thread(_)
                | Handle::Raw(_)
                | Handle::Link(_)
                | Handle::Disc(_)
                | Handle::Object(_),
            ) => {
                io_status(memory, status_out, STATUS_OBJECT_TYPE_MISMATCH, 0)?;
                return Ok(self.returned(return_to, after, STATUS_OBJECT_TYPE_MISMATCH));
            }
            None => {
                io_status(memory, status_out, STATUS_INVALID_HANDLE, 0)?;
                return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE));
            }
        };
        match self.filesystem.query_size(file) {
            Ok(size) => {
                memory.write_bytes(information, &size.to_le_bytes())?;
                io_status(memory, status_out, STATUS_SUCCESS, 24)?;
                Ok(self.returned(return_to, after, STATUS_SUCCESS))
            }
            Err(error) => {
                io_status(memory, status_out, error.status(), 0)?;
                Ok(self.returned(return_to, after, error.status()))
            }
        }
    }

    /// Size, position and attributes of a file on a volume or the DVD.
    fn file_facts(&self, handle: u32) -> Result<FileFacts, u32> {
        match self.handles.get(&handle) {
            Some(&Handle::Disc(id)) => {
                let file = &self.disc_files[&id];
                let size = u64::from(file.entry.size);
                Ok(FileFacts {
                    end_of_file: if file.entry.is_dir() { 0 } else { size },
                    allocation_size: size.div_ceil(2048) * 2048,
                    position: file.position,
                    // XDVDFS stores FAT attributes; everything on the disc is read-only.
                    attributes: u32::from(file.entry.attributes) | 1,
                    directory: file.entry.is_dir(),
                    times: [0; 4],
                })
            }
            _ => self.file_information(handle).map(|info| FileFacts {
                end_of_file: info.end_of_file,
                allocation_size: info.allocation_size,
                position: info.position,
                attributes: info.attributes,
                directory: info.kind == vfs::NodeKind::Directory,
                times: [
                    info.creation_time,
                    info.last_access_time,
                    info.last_write_time,
                    info.change_time,
                ],
            }),
        }
    }

    /// NtQueryInformationFile: standard (5), position (14) and network
    /// open (34) information; other classes stop.
    fn query_file_information(
        &mut self,
        memory: &mut Memory,
    ) -> Result<KernelOutcome, KernelError> {
        let ([handle, status_out, information, length, information_class], return_to, after) =
            self.arguments::<5>(memory)?;
        let size = match information_class {
            5 => 24,
            14 => 8,
            34 => 56,
            _ => return Err(KernelError::Invalid("unimplemented file information class")),
        };
        if length < size {
            return Ok(self.returned(return_to, after, STATUS_INFO_LENGTH_MISMATCH));
        }
        output_spans(memory, &[(status_out, 8), (information, size as usize)])?;
        let facts = match self.file_facts(handle) {
            Ok(facts) => facts,
            Err(status) => {
                io_status(memory, status_out, status, 0)?;
                return Ok(self.returned(return_to, after, status));
            }
        };
        let mut bytes = Vec::with_capacity(size as usize);
        match information_class {
            5 => {
                bytes.extend_from_slice(&facts.allocation_size.to_le_bytes());
                bytes.extend_from_slice(&facts.end_of_file.to_le_bytes());
                bytes.extend_from_slice(&1u32.to_le_bytes());
                bytes.extend_from_slice(&[0, u8::from(facts.directory), 0, 0]);
            }
            14 => bytes.extend_from_slice(&facts.position.to_le_bytes()),
            _ => {
                for value in facts
                    .times
                    .into_iter()
                    .chain([facts.allocation_size, facts.end_of_file])
                {
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
                bytes.extend_from_slice(&facts.attributes.to_le_bytes());
                bytes.extend_from_slice(&[0; 4]);
            }
        }
        memory.write_bytes(information, &bytes)?;
        io_status(memory, status_out, STATUS_SUCCESS, size)?;
        Ok(self.returned(return_to, after, STATUS_SUCCESS))
    }

    /// NtQueryDirectoryFile(Handle, Event, ApcRoutine, ApcContext,
    /// IoStatusBlock, FileInformation, Length, FileInformationClass, FileName,
    /// RestartScan) on a DVD or hard disk directory: one
    /// FILE_DIRECTORY_INFORMATION (class 1) entry per call among those
    /// matching the pattern of the first call (`*` and `?`, ASCII case
    /// folded; no pattern means all). The DVD lists in name order, a volume
    /// in the order its entries were created, as FATX keeps them. RestartScan
    /// starts over, with the pattern then given. STATUS_NO_SUCH_FILE says
    /// nothing matched, STATUS_NO_MORE_FILES that the list is done. XDVDFS
    /// keeps no times, so a disc's are zero, as in the file queries.
    fn query_directory_file(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let (
            [
                handle,
                event,
                apc_routine,
                apc_context,
                status_out,
                information,
                length,
                class,
                pattern,
                restart,
            ],
            return_to,
            after,
        ) = self.arguments::<10>(memory)?;
        if class != 1 {
            return Err(KernelError::Invalid(
                "unimplemented directory information class",
            ));
        }
        if event != 0 || apc_routine != 0 || apc_context != 0 {
            return Err(KernelError::Invalid("asynchronous directory query"));
        }
        output_spans(memory, &[(status_out, 8)])?;
        let key = match self.handles.get(&handle) {
            Some(&Handle::Disc(id)) => ScanKey::Disc(id),
            Some(&Handle::File(file)) => ScanKey::Volume(file),
            Some(_) => {
                io_status(memory, status_out, STATUS_OBJECT_TYPE_MISMATCH, 0)?;
                return Ok(self.returned(return_to, after, STATUS_OBJECT_TYPE_MISMATCH));
            }
            None => {
                io_status(memory, status_out, STATUS_INVALID_HANDLE, 0)?;
                return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE));
            }
        };
        let pattern = if pattern == 0 {
            None
        } else {
            Some(object::read_name(memory, pattern)?.bytes)
        };
        let first = !self.scans.contains_key(&key) || restart & 0xff != 0;
        if first {
            let mut records = match self.directory_records(key) {
                Ok(records) => records,
                Err(DirectoryError::Status(status)) => {
                    io_status(memory, status_out, status, 0)?;
                    return Ok(self.returned(return_to, after, status));
                }
                Err(DirectoryError::Kernel(error)) => return Err(error),
            };
            let pattern = pattern.unwrap_or_else(|| b"*".to_vec());
            records.retain(|record| wildcard_match(&pattern, &record.name));
            self.scans.insert(key, (records, 0));
        }
        let (record, cursor) = {
            let (records, cursor) = &self.scans[&key];
            match records.get(*cursor) {
                Some(record) => (record.clone(), *cursor),
                None => {
                    let status = if records.is_empty() {
                        STATUS_NO_SUCH_FILE
                    } else {
                        STATUS_NO_MORE_FILES
                    };
                    io_status(memory, status_out, status, 0)?;
                    return Ok(self.returned(return_to, after, status));
                }
            }
        };
        const HEADER: usize = 64;
        let total = HEADER + record.name.len();
        if (length as usize) < HEADER {
            io_status(memory, status_out, STATUS_INFO_LENGTH_MISMATCH, 0)?;
            return Ok(self.returned(return_to, after, STATUS_INFO_LENGTH_MISMATCH));
        }
        if (length as usize) < total {
            return Err(KernelError::Invalid(
                "a directory entry that does not fit the caller's buffer",
            ));
        }
        output_spans(memory, &[(status_out, 8), (information, total)])?;
        let mut bytes = Vec::with_capacity(total);
        // NextEntryOffset, FileIndex, four times, EndOfFile, AllocationSize,
        // FileAttributes, FileNameLength, FileName.
        bytes.extend_from_slice(&[0; 8]);
        for time in record.times {
            bytes.extend_from_slice(&time.to_le_bytes());
        }
        bytes.extend_from_slice(&record.end_of_file.to_le_bytes());
        bytes.extend_from_slice(&record.allocation_size.to_le_bytes());
        bytes.extend_from_slice(&record.attributes.to_le_bytes());
        bytes.extend_from_slice(&(record.name.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&record.name);
        memory.write_bytes(information, &bytes)?;
        io_status(memory, status_out, STATUS_SUCCESS, total as u32)?;
        if let Some((_, next)) = self.scans.get_mut(&key) {
            *next = cursor + 1;
        }
        Ok(self.returned(return_to, after, STATUS_SUCCESS))
    }

    /// Every entry of the directory a scan is over, before the pattern.
    fn directory_records(&mut self, key: ScanKey) -> Result<Vec<DirRecord>, DirectoryError> {
        match key {
            ScanKey::Disc(id) => {
                let (entry, synchronous) = {
                    let file = &self.disc_files[&id];
                    (file.entry.clone(), file.synchronous)
                };
                if !entry.is_dir() {
                    return Err(DirectoryError::Status(STATUS_INVALID_PARAMETER));
                }
                if !synchronous {
                    return Err(KernelError::Invalid("asynchronous directory query").into());
                }
                let optical = self.optical.as_mut().ok_or(KernelError::Invalid(
                    "the game DVD is not attached (run with the disc image)",
                ))?;
                let mut entries = optical.read_dir(&entry).map_err(KernelError::Disc)?;
                entries.sort_by_key(|entry| latin1(&entry.name).to_ascii_uppercase());
                Ok(entries
                    .into_iter()
                    .map(|entry| {
                        let size = u64::from(entry.size);
                        DirRecord {
                            name: latin1(&entry.name),
                            attributes: u32::from(entry.attributes) | 1,
                            end_of_file: if entry.is_dir() { 0 } else { size },
                            allocation_size: size.div_ceil(2048) * 2048,
                            times: [0; 4],
                        }
                    })
                    .collect())
            }
            ScanKey::Volume(file) => {
                let info = self.filesystem.info(file).map_err(KernelError::from)?;
                if info.kind != vfs::NodeKind::Directory {
                    return Err(DirectoryError::Status(STATUS_INVALID_PARAMETER));
                }
                if info.options
                    & (vfs::FILE_SYNCHRONOUS_IO_ALERT | vfs::FILE_SYNCHRONOUS_IO_NONALERT)
                    == 0
                {
                    return Err(KernelError::Invalid("asynchronous directory query").into());
                }
                match self.filesystem.list_directory(file) {
                    Ok(entries) => Ok(entries
                        .into_iter()
                        .map(|entry| DirRecord {
                            name: entry.name,
                            attributes: entry.attributes,
                            end_of_file: entry.end_of_file,
                            allocation_size: entry.allocation_size,
                            times: [
                                entry.creation_time,
                                entry.last_access_time,
                                entry.last_write_time,
                                entry.change_time,
                            ],
                        })
                        .collect()),
                    Err(error) => Err(DirectoryError::Status(error.status())),
                }
            }
        }
    }

    /// NtSetInformationFile: handle position (14), allocation (19) or EOF (20).
    fn set_file_information(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let ([handle, status_out, information, length, information_class], return_to, after) =
            self.arguments::<5>(memory)?;
        if !matches!(information_class, 14 | 19 | 20) {
            return Err(KernelError::Invalid(
                "unimplemented file information class to set",
            ));
        }
        if length < 8 {
            return Ok(self.returned(return_to, after, STATUS_INFO_LENGTH_MISMATCH));
        }
        output_spans(memory, &[(status_out, 8)])?;
        let mut bytes = [0; 8];
        memory.read_bytes(information, &mut bytes)?;
        let position = i64::from_le_bytes(bytes);
        if position < 0 {
            io_status(memory, status_out, STATUS_INVALID_PARAMETER, 0)?;
            return Ok(self.returned(return_to, after, STATUS_INVALID_PARAMETER));
        }
        let status = match self.handles.get(&handle) {
            Some(Handle::Disc(_)) if information_class != 14 => STATUS_MEDIA_WRITE_PROTECTED,
            Some(&Handle::File(file)) if information_class == 19 => self
                .filesystem
                .set_allocation(file, position as u64)
                .map_or_else(FsError::status, |()| STATUS_SUCCESS),
            Some(&Handle::File(file)) if information_class == 20 => self
                .filesystem
                .set_end_of_file(file, position as u64)
                .map_or_else(FsError::status, |()| STATUS_SUCCESS),
            Some(&Handle::Disc(id)) => {
                if let Some(file) = self.disc_files.get_mut(&id) {
                    file.position = position as u64;
                }
                STATUS_SUCCESS
            }
            Some(&Handle::File(file)) => self
                .filesystem
                .set_position(file, position as u64)
                .map_or_else(FsError::status, |()| STATUS_SUCCESS),
            Some(_) => STATUS_OBJECT_TYPE_MISMATCH,
            None => STATUS_INVALID_HANDLE,
        };
        io_status(memory, status_out, status, 0)?;
        Ok(self.returned(return_to, after, status))
    }

    fn write_file(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let (
            [
                handle,
                event,
                apc_routine,
                apc_context,
                status_out,
                buffer,
                length,
                byte_offset,
            ],
            return_to,
            after,
        ) = self.arguments::<8>(memory)?;
        output_spans(memory, &[(status_out, 8)])?;
        if event != 0 || apc_routine != 0 || apc_context != 0 {
            return Err(KernelError::Invalid(
                "unimplemented file event/APC completion",
            ));
        }
        if let Some(Handle::Raw(_)) = self.handles.get(&handle) {
            let request = RawRequest {
                handle,
                status_out,
                buffer,
                length,
                byte_offset,
            };
            let status = self.raw_transfer(memory, request, true)?;
            return Ok(self.returned(return_to, after, status));
        }
        let file = match self.handles.get(&handle) {
            Some(Handle::File(file)) => *file,
            Some(
                Handle::Thread(_)
                | Handle::Raw(_)
                | Handle::Link(_)
                | Handle::Disc(_)
                | Handle::Object(_),
            ) => {
                io_status(memory, status_out, STATUS_OBJECT_TYPE_MISMATCH, 0)?;
                return Ok(self.returned(return_to, after, STATUS_OBJECT_TYPE_MISMATCH));
            }
            None => {
                io_status(memory, status_out, STATUS_INVALID_HANDLE, 0)?;
                return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE));
            }
        };
        let info = self.filesystem.info(file)?;
        if info.options & (vfs::FILE_SYNCHRONOUS_IO_ALERT | vfs::FILE_SYNCHRONOUS_IO_NONALERT) == 0
        {
            return Err(KernelError::Invalid(
                "unimplemented asynchronous file write",
            ));
        }
        if length as usize > self.filesystem.max_io_bytes() || length as usize > MAX_FILE_IO_STAGING
        {
            let status = FsError::LimitExceeded.status();
            io_status(memory, status_out, status, 0)?;
            return Ok(self.returned(return_to, after, status));
        }
        let offset = if byte_offset == 0 {
            None
        } else {
            let mut bytes = [0; 8];
            memory.read_bytes(byte_offset, &mut bytes)?;
            let offset = i64::from_le_bytes(bytes);
            if offset < 0 {
                return Err(KernelError::Invalid(
                    "unimplemented negative file write offset",
                ));
            }
            Some(offset as u64)
        };
        if length != 0 && buffer == 0 {
            return Err(KernelError::Invalid("null nonempty file write buffer"));
        }
        // Capture the complete bounded input before any filesystem mutation.
        // Even a source that aliases IOSB observes its original input bytes.
        let mut payload = vec![0; length as usize];
        memory.read_bytes(buffer, &mut payload)?;
        match self.filesystem.write(file, offset, &payload) {
            Ok(written) => {
                io_status(memory, status_out, STATUS_SUCCESS, written as u32)?;
                Ok(self.returned(return_to, after, STATUS_SUCCESS))
            }
            Err(error) => {
                io_status(memory, status_out, error.status(), 0)?;
                Ok(self.returned(return_to, after, error.status()))
            }
        }
    }

    /// NtReadFile: synchronous on a volume or raw sectors; a DVD file may be
    /// opened for overlapped I/O and signal an event.
    fn read_file(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let (
            [
                handle,
                event,
                apc_routine,
                apc_context,
                status_out,
                buffer,
                length,
                byte_offset,
            ],
            return_to,
            after,
        ) = self.arguments::<8>(memory)?;
        output_spans(memory, &[(status_out, 8)])?;
        if apc_routine != 0 {
            return Err(KernelError::Invalid("unimplemented file APC completion"));
        }
        let on_disc = matches!(self.handles.get(&handle), Some(Handle::Disc(_)));
        if (event != 0 || apc_context != 0) && !on_disc {
            return Err(KernelError::Invalid(
                "unimplemented file event completion outside the game DVD",
            ));
        }
        // The event a DVD request signals when it completes.
        let completion = if event == 0 {
            None
        } else {
            match self.handles.get(&event) {
                Some(&Handle::Object(object)) => Some(object),
                Some(_) => {
                    io_status(memory, status_out, STATUS_OBJECT_TYPE_MISMATCH, 0)?;
                    return Ok(self.returned(return_to, after, STATUS_OBJECT_TYPE_MISMATCH));
                }
                None => {
                    io_status(memory, status_out, STATUS_INVALID_HANDLE, 0)?;
                    return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE));
                }
            }
        };
        if let Some(Handle::Raw(_)) = self.handles.get(&handle) {
            let request = RawRequest {
                handle,
                status_out,
                buffer,
                length,
                byte_offset,
            };
            let status = self.raw_transfer(memory, request, false)?;
            return Ok(self.returned(return_to, after, status));
        }
        if let Some(&Handle::Disc(id)) = self.handles.get(&handle) {
            let request = RawRequest {
                handle: id,
                status_out,
                buffer,
                length,
                byte_offset,
            };
            let status = self.read_disc(memory, request)?;
            // A request that reached the device completes with whatever
            // status it ended with, and its event is signalled either way: a
            // streaming read past the end is STATUS_END_OF_FILE, and the
            // title waits on the event. Argument errors never built a request.
            if matches!(status, STATUS_SUCCESS | STATUS_END_OF_FILE)
                && let Some(object) = completion
            {
                dispatcher::set_event(memory, object)?;
                self.wake_waiters(memory)?;
            }
            return Ok(self.returned(return_to, after, status));
        }
        let file = match self.handles.get(&handle) {
            Some(Handle::File(file)) => *file,
            Some(
                Handle::Thread(_)
                | Handle::Raw(_)
                | Handle::Link(_)
                | Handle::Disc(_)
                | Handle::Object(_),
            ) => {
                io_status(memory, status_out, STATUS_OBJECT_TYPE_MISMATCH, 0)?;
                return Ok(self.returned(return_to, after, STATUS_OBJECT_TYPE_MISMATCH));
            }
            None => {
                io_status(memory, status_out, STATUS_INVALID_HANDLE, 0)?;
                return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE));
            }
        };
        let info = self.filesystem.info(file)?;
        if info.options & (vfs::FILE_SYNCHRONOUS_IO_ALERT | vfs::FILE_SYNCHRONOUS_IO_NONALERT) == 0
        {
            return Err(KernelError::Invalid("unimplemented asynchronous file read"));
        }
        if length as usize > self.filesystem.max_io_bytes() || length as usize > MAX_FILE_IO_STAGING
        {
            let status = FsError::LimitExceeded.status();
            io_status(memory, status_out, status, 0)?;
            return Ok(self.returned(return_to, after, status));
        }
        let offset = io_offset(memory, byte_offset)?;
        if length != 0 {
            if buffer == 0 {
                return Err(KernelError::Invalid("null nonempty file read buffer"));
            }
            output_spans(memory, &[(status_out, 8), (buffer, length as usize)])?;
        }
        let mut data = vec![0; length as usize];
        match self.filesystem.read(file, offset, &mut data) {
            Ok(read) => {
                memory.write_bytes(buffer, &data[..read])?;
                io_status(memory, status_out, STATUS_SUCCESS, read as u32)?;
                Ok(self.returned(return_to, after, STATUS_SUCCESS))
            }
            Err(error) => {
                io_status(memory, status_out, error.status(), 0)?;
                Ok(self.returned(return_to, after, error.status()))
            }
        }
    }

    /// IoCreateDevice: a DEVICE_OBJECT (0x48 bytes, nxdk layout) followed by
    /// its extension, initialised as the Xbox I/O manager does (Cxbx
    /// EmuKrnlIo.cpp): zeroed, Type 3, StackSize 1, DO_DEVICE_INITIALIZING,
    /// the device queue empty and, for storage devices, DeviceLock a
    /// signalled synchronization event. A name makes it findable later.
    fn create_device(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let (
            [
                driver,
                extension_size,
                name_address,
                device_type,
                exclusive,
                device_out,
            ],
            return_to,
            after,
        ) = self.arguments::<6>(memory)?;
        output_spans(memory, &[(device_out, 4)])?;
        let name = if name_address == 0 {
            None
        } else {
            Some(object::read_name(memory, name_address)?)
        };
        let key = name
            .as_ref()
            .filter(|n| !n.bytes.is_empty())
            .map(|n| n.bytes.to_ascii_lowercase());
        if key
            .as_ref()
            .is_some_and(|key| self.devices.contains_key(key))
        {
            memory.write32(device_out, 0)?;
            return Ok(self.returned(return_to, after, 0xc000_0035));
        }
        if extension_size > 0x10_0000 {
            return Err(KernelError::Invalid("device extension larger than 1 MiB"));
        }
        let size = (DEVICE_OBJECT_SIZE + extension_size).div_ceil(8) * 8;
        let device = self.reserve_dynamic(memory, size)?;
        memory.write16(device, 3)?;
        memory.write16(device + 2, (DEVICE_OBJECT_SIZE + extension_size) as u16)?;
        memory.write32(device + 8, driver)?;
        let storage = matches!(device_type as u8, 0x02 | 0x3a | 0x34 | 0x37);
        let mut flags = DO_DEVICE_INITIALIZING;
        if exclusive as u8 != 0 {
            flags |= DO_EXCLUSIVE;
        }
        if key.is_some() {
            flags |= DO_DEVICE_HAS_NAME;
        }
        memory.write32(device + 0x0c, if storage { 0 } else { device })?;
        memory.write32(device + 0x14, flags)?;
        if extension_size != 0 {
            let extension = device + DEVICE_OBJECT_SIZE;
            memory.write32(device + 0x18, extension)?;
            if extension_size >= 4 {
                memory.write32(extension, device)?;
            }
        }
        memory.write8(device + 0x1c, device_type as u8)?;
        memory.write8(device + 0x1e, 1)?;
        // KDEVICE_QUEUE: Type 0x14 (DeviceQueueObject), Size, Busy, empty list.
        memory.write16(device + 0x28, 0x14)?;
        memory.write8(device + 0x2a, 12)?;
        list(memory, device + 0x2c)?;
        if storage {
            // KEVENT DeviceLock: SynchronizationEvent (1), Size 4 dwords, signalled.
            memory.write8(device + 0x34, 1)?;
            memory.write8(device + 0x36, 4)?;
            memory.write32(device + 0x38, 1)?;
            list(memory, device + 0x3c)?;
        }
        if let Some(key) = key {
            self.devices.insert(key, device);
        }
        memory.write32(device_out, device)?;
        Ok(self.returned(return_to, after, STATUS_SUCCESS))
    }

    /// The host supplies the game DVD; the kernel reads it through XDVDFS.
    pub fn attach_disc(
        &mut self,
        reader: Box<dyn SectorReader>,
        partition_offset: u64,
    ) -> Result<(), DiscError> {
        self.optical = Some(Optical::open(reader, partition_offset)?);
        Ok(())
    }

    /// AV_QUERY_AV_CAPABILITIES: the AV pack (SMC code mapped to the AV_PACK
    /// numbering), the factory TV standard and the user's video flags, the
    /// HDTV modes only with the HDTV pack (nxdk av.h layout).
    fn av_capabilities(&self) -> u32 {
        // SMC codes 0 SCART, 1 HDTV, 2 VGA, 3 RFU, 4 S-Video, 6 standard, 7 none.
        let (pack, hdtv) = match self.av_pack {
            0 => (3, false),
            1 => (4, true),
            2 => (5, false),
            3 => (2, false),
            4 => (6, false),
            6 => (1, false),
            _ => (0, false),
        };
        let settings = &self.settings_profile;
        let mut flags = settings.video_flags
            & (settings::VIDEO_WIDESCREEN | 0x0010_0000 | settings::VIDEO_60HZ);
        if hdtv {
            flags |= settings.video_flags
                & (settings::VIDEO_480P | settings::VIDEO_720P | settings::VIDEO_1080I);
        }
        // A 50 Hz standard without the user's 60 Hz choice runs at 50 Hz.
        if flags & settings::VIDEO_60HZ == 0 {
            flags |= settings.av_region & 0x00c0_0000;
        }
        pack | (settings.av_region & 0xff00) | flags
    }

    /// The interrupt object connected at a bus level (1 is USB0).
    pub fn interrupt_object(&self, level: u32) -> Option<u32> {
        self.interrupts.get(&level).copied()
    }

    pub fn disc_attached(&self) -> bool {
        self.optical.is_some()
    }

    /// Opens a partition-relative DVD path: read-only, existing files only.
    fn open_disc(
        &mut self,
        path: &[u8],
        access: u32,
        disposition: vfs::Disposition,
        options: u32,
        handle: u32,
        next: u32,
    ) -> Result<u32, KernelError> {
        let Some(optical) = self.optical.as_mut() else {
            return Err(KernelError::Invalid(
                "the game DVD is not attached (run with the disc image)",
            ));
        };
        let writes = vfs::GENERIC_WRITE
            | vfs::GENERIC_ALL
            | vfs::FILE_WRITE_DATA
            | vfs::FILE_APPEND_DATA
            | vfs::DELETE;
        if access & writes != 0
            || !matches!(
                disposition,
                vfs::Disposition::Open | vfs::Disposition::OpenIf
            )
        {
            return Ok(STATUS_MEDIA_WRITE_PROTECTED);
        }
        let text: String = path.iter().map(|&byte| char::from(byte)).collect();
        let entry = match optical.lookup(&text) {
            Ok(entry) => entry,
            Err(DiscError::NotFound) => return Ok(STATUS_OBJECT_NAME_NOT_FOUND),
            Err(DiscError::Invalid("path component is not a directory")) => return Ok(0xc000_003a),
            Err(error) => return Err(KernelError::Disc(error)),
        };
        if options & vfs::FILE_DIRECTORY_FILE != 0 && !entry.is_dir() {
            return Ok(STATUS_NOT_A_DIRECTORY);
        }
        if options & vfs::FILE_NON_DIRECTORY_FILE != 0 && entry.is_dir() {
            return Ok(STATUS_FILE_IS_A_DIRECTORY);
        }
        let id = self.next_disc;
        self.next_disc = self
            .next_disc
            .checked_add(1)
            .ok_or(KernelError::InsufficientResources)?;
        let synchronous =
            options & (vfs::FILE_SYNCHRONOUS_IO_ALERT | vfs::FILE_SYNCHRONOUS_IO_NONALERT) != 0;
        let path = text.trim_matches('\\').to_string();
        self.disc_files.insert(
            id,
            DiscFile {
                entry,
                path,
                position: 0,
                synchronous,
            },
        );
        self.handles.insert(handle, Handle::Disc(id));
        self.next_handle = next;
        Ok(STATUS_SUCCESS)
    }

    /// A synchronous read of a DVD file, staged before guest RAM changes.
    fn read_disc(&mut self, memory: &mut Memory, request: RawRequest) -> Result<u32, KernelError> {
        let file = &self.disc_files[&request.handle];
        // A handle opened for overlapped I/O has no current position: every
        // request names its own offset. The read completes at once, which the
        // I/O manager may always do; the caller signals the request's event.
        if !file.synchronous && request.byte_offset == 0 {
            io_status(memory, request.status_out, STATUS_INVALID_PARAMETER, 0)?;
            return Ok(STATUS_INVALID_PARAMETER);
        }
        if file.entry.is_dir() {
            io_status(memory, request.status_out, STATUS_INVALID_PARAMETER, 0)?;
            return Ok(STATUS_INVALID_PARAMETER);
        }
        let offset = io_offset(memory, request.byte_offset)?.unwrap_or(file.position);
        let length = request.length as usize;
        if length > MAX_FILE_IO_STAGING {
            return Err(KernelError::Invalid(
                "DVD read larger than the 1 MiB staging bound",
            ));
        }
        if length != 0 {
            if request.buffer == 0 {
                return Err(KernelError::Invalid("null nonempty DVD read buffer"));
            }
            output_spans(memory, &[(request.status_out, 8), (request.buffer, length)])?;
        }
        if offset >= u64::from(file.entry.size) && length != 0 {
            io_status(memory, request.status_out, STATUS_END_OF_FILE, 0)?;
            return Ok(STATUS_END_OF_FILE);
        }
        let mut data = vec![0; length];
        let entry = file.entry.clone();
        let optical = self
            .optical
            .as_mut()
            .ok_or(KernelError::Invalid("the game DVD is not attached"))?;
        let read = optical
            .read_at(&entry, offset, &mut data)
            .map_err(KernelError::Disc)?;
        memory.write_bytes(request.buffer, &data[..read])?;
        if let Some(file) = self.disc_files.get_mut(&request.handle)
            && file.synchronous
        {
            file.position = offset + read as u64;
        }
        io_status(memory, request.status_out, STATUS_SUCCESS, read as u32)?;
        Ok(STATUS_SUCCESS)
    }

    /// Whole-sector reads and writes of a raw partition handle. A FATX
    /// superblock written to a cache partition gives it an empty volume.
    fn raw_transfer(
        &mut self,
        memory: &mut Memory,
        request: RawRequest,
        write: bool,
    ) -> Result<u32, KernelError> {
        let Some(Handle::Raw(raw)) = self.handles.get(&request.handle).copied() else {
            return Err(KernelError::Invalid("raw transfer without a raw handle"));
        };
        if !raw.synchronous {
            return Err(KernelError::Invalid(
                "unimplemented asynchronous raw disk I/O",
            ));
        }
        let wanted = if write {
            vfs::GENERIC_WRITE | vfs::GENERIC_ALL | vfs::FILE_WRITE_DATA
        } else {
            vfs::GENERIC_READ | vfs::GENERIC_ALL | vfs::FILE_READ_DATA
        };
        let status_out = request.status_out;
        if raw.access & wanted == 0 {
            io_status(memory, status_out, FsError::AccessDenied.status(), 0)?;
            return Ok(FsError::AccessDenied.status());
        }
        if request.length > disk::MAX_TRANSFER {
            io_status(memory, status_out, FsError::LimitExceeded.status(), 0)?;
            return Ok(FsError::LimitExceeded.status());
        }
        let offset = io_offset(memory, request.byte_offset)?.unwrap_or(raw.position);
        let length = request.length as usize;
        if length != 0 && request.buffer == 0 {
            return Err(KernelError::Invalid("null nonempty raw disk buffer"));
        }
        let result = if write {
            let mut data = vec![0; length];
            memory.read_bytes(request.buffer, &mut data)?;
            let superblock =
                (3..=5).contains(&raw.partition) && offset == 0 && data.starts_with(b"FATX");
            if superblock && self.filesystem.volume_in_use(raw.partition) {
                return Err(KernelError::Invalid(
                    "FATX format of a cache partition with open files",
                ));
            }
            match self.disk.write(raw.partition, offset, &data) {
                Ok(Some(format)) => {
                    let profile = vfs::VolumeProfile {
                        allocation_units: format.clusters,
                        bytes_per_sector: 512,
                        sectors_per_allocation_unit: format.sectors_per_cluster,
                    };
                    // A cluster size other than 16 KiB is outside GuestFs.
                    self.filesystem.format_volume(format.partition, profile)?;
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(error) => Err(error),
            }
        } else {
            output_spans(memory, &[(status_out, 8), (request.buffer, length)])?;
            let mut data = vec![0; length];
            let result = self.disk.read(raw.partition, offset, &mut data);
            if result.is_ok() {
                memory.write_bytes(request.buffer, &data)?;
            }
            result
        };
        match result {
            Ok(()) => {
                if let Some(Handle::Raw(handle)) = self.handles.get_mut(&request.handle) {
                    handle.position = offset + length as u64;
                }
                io_status(memory, status_out, STATUS_SUCCESS, length as u32)?;
                Ok(STATUS_SUCCESS)
            }
            Err(error) => {
                io_status(memory, status_out, error.status(), 0)?;
                Ok(error.status())
            }
        }
    }

    /// NtDeviceIoControlFile for the disk IOCTLs a title's XAPI issues on
    /// partition devices, and NtFsControlFile (same arguments) for a volume
    /// dismount; anything else stops with its control code.
    fn device_io_control(
        &mut self,
        memory: &mut Memory,
        file_system: bool,
    ) -> Result<KernelOutcome, KernelError> {
        let (
            [
                handle,
                event,
                apc_routine,
                apc_context,
                status_out,
                code,
                input,
                input_length,
                output,
                output_length,
            ],
            return_to,
            after,
        ) = self.arguments::<10>(memory)?;
        if event != 0 || apc_routine != 0 || apc_context != 0 {
            return Err(KernelError::Invalid(
                "unimplemented IOCTL event/APC completion",
            ));
        }
        let _ = (input, input_length);
        let raw = match self.handles.get(&handle) {
            Some(Handle::Raw(raw)) => *raw,
            Some(_) => return Err(KernelError::UnsupportedIoctl(code)),
            None => {
                output_spans(memory, &[(status_out, 8)])?;
                io_status(memory, status_out, STATUS_INVALID_HANDLE, 0)?;
                return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE));
            }
        };
        let reply: Vec<u8> = match (file_system, code) {
            // The volume is GuestFs state, already empty after a format: the
            // next open mounts it. Open files would need invalidating.
            (true, FSCTL_DISMOUNT_VOLUME) => {
                if self.filesystem.volume_in_use(raw.partition) {
                    return Err(KernelError::Invalid("dismount of a volume with open files"));
                }
                Vec::new()
            }
            (true, _) => return Err(KernelError::UnsupportedIoctl(code)),
            (false, IOCTL_DISK_GET_DRIVE_GEOMETRY) => disk::geometry().to_vec(),
            (false, IOCTL_DISK_GET_PARTITION_INFO) => disk::partition_information(raw.partition)
                .map_err(|_| KernelError::Invalid("partition information of an unknown partition"))?
                .to_vec(),
            _ => return Err(KernelError::UnsupportedIoctl(code)),
        };
        if (output_length as usize) < reply.len() {
            output_spans(memory, &[(status_out, 8)])?;
            io_status(memory, status_out, STATUS_BUFFER_TOO_SMALL, 0)?;
            return Ok(self.returned(return_to, after, STATUS_BUFFER_TOO_SMALL));
        }
        if reply.is_empty() {
            output_spans(memory, &[(status_out, 8)])?;
        } else {
            output_spans(memory, &[(status_out, 8), (output, reply.len())])?;
            memory.write_bytes(output, &reply)?;
        }
        io_status(memory, status_out, STATUS_SUCCESS, reply.len() as u32)?;
        Ok(self.returned(return_to, after, STATUS_SUCCESS))
    }

    fn register_shutdown_notification(
        &mut self,
        memory: &mut Memory,
    ) -> Result<KernelOutcome, KernelError> {
        let ([registration, register], return_to, after) = self.arguments::<2>(memory)?;
        // HAL's Register is BOOLEAN (one byte), carried in a stdcall DWORD
        // slot. Validate the entire object before reserving kernel list storage.
        notifications::inspect(memory, registration)?;
        let register = register as u8 != 0;
        if register {
            memory.check_write(registration + 8, 8)?;
        }
        if register && self.shutdown_notifications.is_none() {
            let head = self.reserve_dynamic(memory, 8)?;
            self.shutdown_notifications = Some(ShutdownNotifications::new(memory, head)?);
        }
        if let Some(notifications) = &mut self.shutdown_notifications {
            notifications.set_registered(memory, registration, register)?;
        }
        // VOID: retain EAX, remove return address and both argument slots.
        Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
    }

    fn current_object(&self) -> Result<u32, KernelError> {
        self.current
            .map(|index| self.threads[index].info.object)
            .ok_or(KernelError::Invalid("no running thread"))
    }

    fn validate_critical_owner(&self, owner: u32) -> Result<(), KernelError> {
        if owner == 0 {
            return Ok(());
        }
        let thread = self
            .threads
            .iter()
            .find(|thread| thread.info.object == owner)
            .ok_or(KernelError::Invalid(
                "critical section owned by an unknown KTHREAD",
            ))?;
        if thread.info.state == ThreadState::Terminated {
            return Err(KernelError::Invalid(
                "critical section owned by a terminated KTHREAD",
            ));
        }
        Ok(())
    }

    fn initialize_critical_section(
        &mut self,
        memory: &mut Memory,
    ) -> Result<KernelOutcome, KernelError> {
        let ([address], return_to, after) = self.arguments::<1>(memory)?;
        self.critical_sections.initialize(memory, address)?;
        // These three RTL operations return VOID, not an invented NTSTATUS.
        Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
    }

    fn enter_critical_section(
        &mut self,
        memory: &mut Memory,
    ) -> Result<KernelOutcome, KernelError> {
        let ([address], return_to, after) = self.arguments::<1>(memory)?;
        self.validate_critical_owner(sync::inspect(memory, address)?.owning_thread)?;
        let object = self.current_object()?;
        let result = self.critical_sections.enter(memory, address, object)?;
        self.returned(return_to, after, self.cpu.regs[EAX]);
        match result {
            EnterOutcome::Acquired => Ok(KernelOutcome::Continue),
            EnterOutcome::Blocked { .. } => {
                let current = self
                    .current
                    .ok_or(KernelError::Invalid("no running thread"))?;
                self.threads[current].info.state = ThreadState::Waiting;
                write_state(memory, self.threads[current].info)?;
                self.schedule(memory)
            }
        }
    }

    fn try_critical_section(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let ([address], return_to, after) = self.arguments::<1>(memory)?;
        self.validate_critical_owner(sync::inspect(memory, address)?.owning_thread)?;
        let object = self.current_object()?;
        let acquired = self.critical_sections.try_enter(memory, address, object)?;
        Ok(self.returned(return_to, after, u32::from(acquired)))
    }

    fn leave_critical_section(
        &mut self,
        memory: &mut Memory,
    ) -> Result<KernelOutcome, KernelError> {
        let ([address], return_to, after) = self.arguments::<1>(memory)?;
        let state = sync::inspect(memory, address)?;
        // Validate the pending handoff before the synchronization module changes
        // ownership. No terminated/unknown/non-waiting thread can be revived.
        if state.recursion_count == 1
            && let Some(next) = self.critical_sections.next_waiter(memory, address)?
        {
            let waiter = self
                .threads
                .iter()
                .find(|thread| thread.info.object == next)
                .ok_or(KernelError::Invalid(
                    "critical-section waiter is an unknown KTHREAD",
                ))?;
            if waiter.info.state != ThreadState::Waiting
                || self.critical_sections.waiting_on(next)
                    != Some(memory.physical_address(address)?)
            {
                return Err(KernelError::Invalid(
                    "critical-section waiter is not waiting on this object",
                ));
            }
        }
        let object = self.current_object()?;
        if let Some(next) = self.critical_sections.leave(memory, address, object)? {
            let waiter = self
                .threads
                .iter_mut()
                .find(|thread| thread.info.object == next)
                .ok_or(KernelError::Invalid(
                    "critical-section handoff lost its KTHREAD",
                ))?;
            waiter.info.state = if waiter.info.suspend_count == 0 {
                ThreadState::Ready
            } else {
                ThreadState::Suspended
            };
            write_state(memory, waiter.info)?;
        }
        Ok(self.returned(return_to, after, self.cpu.regs[EAX]))
    }

    fn create_thread(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let (args, return_to, after) = self.arguments::<10>(memory)?;
        let [
            out_handle,
            extension,
            requested_stack,
            tls_size,
            out_id,
            start,
            context,
            suspended,
            _debug,
            system,
        ] = args;
        pointer(memory, out_handle)?;
        if out_id != 0 {
            pointer(memory, out_id)?;
        }
        if extension > MAX_EXTENSION
            || requested_stack > MAX_STACK
            || tls_size > MAX_STACK
            || start == 0
        {
            return Ok(self.returned(return_to, after, STATUS_INVALID_PARAMETER));
        }
        // Both are guest function addresses; read before changing kernel state.
        memory.read8(start)?;
        if system != 0 {
            memory.read8(system)?;
        }
        let stack_size = round_page(requested_stack.max(MIN_STACK))
            .ok_or(KernelError::Invalid("stack size overflow"))?;
        let tls_size = tls_size
            .checked_add(3)
            .ok_or(KernelError::Invalid("TLS size overflow"))?
            & !3;
        if tls_size
            .checked_add(FX_SAVE_SIZE + 12)
            .is_none_or(|used| used >= stack_size)
        {
            return Ok(self.returned(return_to, after, STATUS_INVALID_PARAMETER));
        }
        if self.threads.len() == MAX_THREADS {
            return Ok(self.returned(return_to, after, STATUS_INSUFFICIENT_RESOURCES));
        }
        let (handle, next_handle) = match self.next_handle_value() {
            Ok(pair) => pair,
            Err(KernelError::InsufficientResources) => {
                return Ok(self.returned(return_to, after, STATUS_INSUFFICIENT_RESOURCES));
            }
            Err(error) => return Err(error),
        };
        let object_size = round_page(ETHREAD_SIZE + extension)
            .ok_or(KernelError::Invalid("thread object overflow"))?;
        let allocation_size = object_size + stack_size;
        let object = match self.reserve_dynamic(memory, allocation_size) {
            Ok(address) => address,
            Err(KernelError::InsufficientResources) => {
                return Ok(self.returned(return_to, after, STATUS_INSUFFICIENT_RESOURCES));
            }
            Err(error) => return Err(error),
        };
        let allocation_end = object + allocation_size;
        let stack_limit = object + object_size;
        let stack_base = allocation_end;
        let tib_base = stack_base - FX_SAVE_SIZE;
        let tls_data = if tls_size == 0 {
            0
        } else {
            tib_base - tls_size
        };
        let usable_top = tib_base - tls_size;
        let (entry, esp) = if system == 0 {
            let esp = usable_top - 8;
            memory.write32(esp, THREAD_RETURN)?;
            memory.write32(esp + 4, context)?;
            (start, esp)
        } else {
            let esp = usable_top - 12;
            memory.write32(esp, THREAD_RETURN)?;
            memory.write32(esp + 4, start)?;
            memory.write32(esp + 8, context)?;
            (system, esp)
        };
        let mut cpu = Cpu::new(entry, esp);
        cpu.fs_base = KPCR_ADDRESS;
        cpu.eflags |= IF;
        let id = (self.threads.len() as u32 + 1) * 4;
        let thread = Thread {
            info: ThreadInfo {
                id,
                object,
                stack_base,
                stack_limit,
                tls_data,
                state: if suspended as u8 == 0 {
                    ThreadState::Ready
                } else {
                    ThreadState::Suspended
                },
                suspend_count: u8::from(suspended as u8 != 0),
                exit_status: None,
                base_priority: PROCESS_BASE_PRIORITY,
                disable_boost: false,
            },
            cpu,
            tib: initial_tib(stack_base, stack_limit),
            irql: 0,
        };
        fx_area(memory, stack_base)?;
        initialize_object(memory, &thread, start)?;
        link_thread(memory, thread.info.object)?;
        memory.write32(out_handle, handle)?;
        if out_id != 0 {
            memory.write32(out_id, id)?;
        }
        self.handles
            .insert(handle, Handle::Thread(self.threads.len()));
        self.threads.push(thread);
        self.next_handle = next_handle;
        memory.write32(PROCESS + 0x10, self.live_threads() as u32)?;
        Ok(self.returned(return_to, after, STATUS_SUCCESS))
    }

    /// NtSuspendThread(ThreadHandle, PreviousSuspendCount): the thread's
    /// suspend count goes up by one (to 127). A ready thread stops being
    /// scheduled until NtResumeThread brings the count back to zero, and a
    /// waiting one is not made ready when its wait ends. A thread suspending
    /// itself stops here and returns when another resumes it.
    fn suspend_thread(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let ([handle, previous], return_to, after) = self.arguments::<2>(memory)?;
        if previous != 0 {
            pointer(memory, previous)?;
        }
        let index = match self.handles.get(&handle) {
            Some(Handle::Thread(index)) => *index,
            Some(_) => return Ok(self.returned(return_to, after, STATUS_OBJECT_TYPE_MISMATCH)),
            None => return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE)),
        };
        let itself = self.current == Some(index);
        if itself && (self.dpc_frame.is_some() || !self.interrupt_frames.is_empty()) {
            return Err(KernelError::Invalid(
                "a suspension inside a DPC or interrupt service routine",
            ));
        }
        let thread = &mut self.threads[index];
        if thread.info.state == ThreadState::Terminated {
            return Ok(self.returned(return_to, after, STATUS_THREAD_IS_TERMINATING));
        }
        let count = thread.info.suspend_count;
        if count >= 127 {
            return Ok(self.returned(return_to, after, STATUS_SUSPEND_COUNT_EXCEEDED));
        }
        thread.info.suspend_count += 1;
        if itself || thread.info.state == ThreadState::Ready {
            thread.info.state = ThreadState::Suspended;
        }
        write_state(memory, thread.info)?;
        if previous != 0 {
            memory.write32(previous, u32::from(count))?;
        }
        let outcome = self.returned(return_to, after, STATUS_SUCCESS);
        if itself {
            // It resumes after the call, with STATUS_SUCCESS in EAX.
            return self.schedule(memory);
        }
        Ok(outcome)
    }

    fn resume_thread(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let ([handle, previous], return_to, after) = self.arguments::<2>(memory)?;
        if previous != 0 {
            pointer(memory, previous)?;
        }
        let index = match self.handles.get(&handle) {
            Some(Handle::Thread(index)) => *index,
            Some(
                Handle::File(_)
                | Handle::Raw(_)
                | Handle::Link(_)
                | Handle::Disc(_)
                | Handle::Object(_),
            ) => {
                return Ok(self.returned(return_to, after, STATUS_OBJECT_TYPE_MISMATCH));
            }
            None => return Ok(self.returned(return_to, after, STATUS_INVALID_HANDLE)),
        };
        let thread = &mut self.threads[index];
        let count = thread.info.suspend_count;
        if count != 0 {
            thread.info.suspend_count -= 1;
            if thread.info.suspend_count == 0 && thread.info.state == ThreadState::Suspended {
                thread.info.state = ThreadState::Ready;
            }
            write_state(memory, thread.info)?;
        }
        if previous != 0 {
            memory.write32(previous, u32::from(count))?;
        }
        Ok(self.returned(return_to, after, STATUS_SUCCESS))
    }

    fn close(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let ([handle], return_to, after) = self.arguments::<1>(memory)?;
        let status = match self.handles.get(&handle).copied() {
            Some(Handle::Disc(id)) => {
                self.disc_files.remove(&id);
                self.scans.remove(&ScanKey::Disc(id));
                self.handles.remove(&handle);
                STATUS_SUCCESS
            }
            Some(Handle::Thread(_) | Handle::Raw(_) | Handle::Link(_) | Handle::Object(_)) => {
                self.handles.remove(&handle);
                STATUS_SUCCESS
            }
            Some(Handle::File(file)) => match self.filesystem.close(file) {
                Ok(()) => {
                    self.scans.remove(&ScanKey::Volume(file));
                    self.handles.remove(&handle);
                    STATUS_SUCCESS
                }
                Err(error) => error.status(),
            },
            None => STATUS_INVALID_HANDLE,
        };
        Ok(self.returned(return_to, after, status))
    }

    fn terminate(
        &mut self,
        memory: &mut Memory,
        status: u32,
    ) -> Result<KernelOutcome, KernelError> {
        let current = self
            .current
            .take()
            .ok_or(KernelError::Invalid("no running thread"))?;
        let thread = &mut self.threads[current];
        thread.cpu = self.cpu;
        thread.info.state = ThreadState::Terminated;
        thread.info.exit_status = Some(status);
        write_state(memory, thread.info)?;
        unlink_thread(memory, thread.info.object)?;
        self.last = current;
        memory.write32(PROCESS + 0x10, self.live_threads() as u32)?;
        self.wake_waiters(memory)?;
        self.schedule(memory)
    }

    /// A wait's LARGE_INTEGER timeout: none, zero, relative (negative, in
    /// 100 ns) or absolute system time (positive).
    fn timeout(&self, memory: &Memory, address: u32) -> Result<Timeout, KernelError> {
        if address == 0 {
            return Ok(Timeout::Infinite);
        }
        let value = (u64::from(memory.read32(address)?)
            | u64::from(memory.read32(address + 4)?) << 32) as i64;
        let now = self.timer_clocks.interrupt_100ns;
        Ok(match value {
            0 => Timeout::Poll,
            relative if relative < 0 => Timeout::At(now.saturating_add(relative.unsigned_abs())),
            absolute => match (absolute as u64).checked_sub(self.timer_clocks.system_100ns) {
                Some(0) | None => Timeout::Poll,
                Some(remaining) => Timeout::At(now.saturating_add(remaining)),
            },
        })
    }

    /// The status a wait completes with now, taking its objects: WaitAny the
    /// first signaled object's index, WaitAll 0 once all are signaled.
    fn try_satisfy(
        memory: &mut Memory,
        objects: &[u32],
        all: bool,
    ) -> Result<Option<u32>, KernelError> {
        if all {
            for &object in objects {
                if !dispatcher::signaled(memory, object)? {
                    return Ok(None);
                }
            }
            for &object in objects {
                dispatcher::acquire(memory, object)?;
            }
            return Ok(Some(0));
        }
        for (index, &object) in objects.iter().enumerate() {
            if dispatcher::signaled(memory, object)? {
                dispatcher::acquire(memory, object)?;
                return Ok(Some(index as u32));
            }
        }
        Ok(None)
    }

    /// Completes the wait at once when it can; otherwise the thread blocks
    /// until an object is signaled or the deadline passes. Only a poll may
    /// run inside a DPC or service routine.
    #[allow(clippy::too_many_arguments)]
    fn wait(
        &mut self,
        memory: &mut Memory,
        objects: Vec<u32>,
        all: bool,
        timeout: Timeout,
        expired: u32,
        return_to: u32,
        after: u32,
    ) -> Result<KernelOutcome, KernelError> {
        for &object in &objects {
            dispatcher::waitable(memory, object)?;
        }
        if let Some(status) = Self::try_satisfy(memory, &objects, all)? {
            return Ok(self.returned(return_to, after, status));
        }
        let deadline = match timeout {
            Timeout::Poll => return Ok(self.returned(return_to, after, expired)),
            Timeout::Infinite => None,
            Timeout::At(deadline) => Some(deadline),
        };
        if self.dpc_frame.is_some() || !self.interrupt_frames.is_empty() {
            return Err(KernelError::Invalid(
                "a blocking wait inside a DPC or interrupt service routine",
            ));
        }
        let current = self
            .current
            .ok_or(KernelError::Invalid("no running thread"))?;
        // The thread resumes after the call; EAX is set when it wakes.
        self.returned(return_to, after, 0);
        self.wait_sequence += 1;
        self.waits.insert(
            current,
            Wait {
                objects,
                all,
                deadline,
                expired,
                sequence: self.wait_sequence,
            },
        );
        self.threads[current].info.state = ThreadState::Waiting;
        write_state(memory, self.threads[current].info)?;
        self.schedule(memory)
    }

    /// Readies every blocked thread whose wait is now satisfied (taking its
    /// objects, oldest wait first) or past its deadline.
    fn wake_waiters(&mut self, memory: &mut Memory) -> Result<(), KernelError> {
        if self.waits.is_empty() {
            return Ok(());
        }
        let now = self.timer_clocks.interrupt_100ns;
        let mut order: Vec<(u64, usize)> = self
            .waits
            .iter()
            .map(|(&thread, wait)| (wait.sequence, thread))
            .collect();
        order.sort_unstable();
        for (_, index) in order {
            let wait = &self.waits[&index];
            let status = match Self::try_satisfy(memory, &wait.objects, wait.all)? {
                Some(status) => status,
                None if wait.deadline.is_some_and(|deadline| deadline <= now) => wait.expired,
                None => continue,
            };
            self.waits.remove(&index);
            let thread = &mut self.threads[index];
            thread.cpu.regs[EAX] = status;
            thread.info.state = if thread.info.suspend_count == 0 {
                ThreadState::Ready
            } else {
                ThreadState::Suspended
            };
            write_state(memory, thread.info)?;
        }
        Ok(())
    }

    /// Returns from the call and lets the other ready threads run first.
    fn yield_thread(
        &mut self,
        memory: &mut Memory,
        return_to: u32,
        after: u32,
    ) -> Result<KernelOutcome, KernelError> {
        self.returned(return_to, after, STATUS_SUCCESS);
        if self.dpc_frame.is_some() || !self.interrupt_frames.is_empty() {
            return Err(KernelError::Invalid(
                "a yield inside a DPC or interrupt service routine",
            ));
        }
        self.schedule(memory)
    }

    /// A pool block of `size` bytes, growing the pool from the arena when no
    /// chunk has room; 0 when the arena is exhausted.
    fn pool_allocate(
        &mut self,
        memory: &mut Memory,
        size: u32,
        tag: u32,
    ) -> Result<u32, KernelError> {
        let found = match self.pool.allocate(size, tag) {
            Some(found) => found,
            None => {
                let Some(length) = Pool::chunk_for(size) else {
                    return Ok(0);
                };
                match self.reserve_dynamic(memory, length) {
                    Ok(start) => self.pool.add_chunk(start, length),
                    Err(KernelError::InsufficientResources) => return Ok(0),
                    Err(error) => return Err(error),
                }
                self.pool.allocate(size, tag).ok_or(KernelError::Invalid(
                    "a new pool chunk is too small for its request",
                ))?
            }
        };
        let (address, block) = found;
        if block.start < address {
            memory.write32(address - 8, (block.span / 8) << 16)?;
            memory.write32(address - 4, tag)?;
        }
        Ok(address)
    }

    /// Guest storage for a small kernel object, 16-byte aligned, from pages
    /// the kernel reserves as needed.
    fn allocate_object(&mut self, memory: &mut Memory, size: u32) -> Result<u32, KernelError> {
        let size = size.next_multiple_of(16);
        let (next, end) = self.object_pool;
        if next == 0 || end - next < size {
            let page = self.reserve_dynamic(memory, 0x1000)?;
            self.object_pool = (page, page + 0x1000);
        }
        let address = self.object_pool.0;
        self.object_pool.0 += size;
        Ok(address)
    }

    /// A guest routine returned into a kernel-owned sentinel. Neither return
    /// completes the process while another guest thread can still run.
    /// The stall time requested since the last call, in microseconds.
    pub fn take_stall(&mut self) -> u64 {
        std::mem::take(&mut self.stall_us)
    }

    pub fn in_dpc(&self) -> bool {
        self.dpc_frame.is_some()
    }

    /// A service routine is running (any nesting depth).
    pub fn in_interrupt(&self) -> bool {
        !self.interrupt_frames.is_empty()
    }

    /// The interrupt object connected at a bus level: its IRQL and whether
    /// it is latched (edge-triggered) rather than level-sensitive.
    pub fn interrupt_connection(
        &self,
        memory: &Memory,
        level: u32,
    ) -> Result<Option<(u8, bool)>, KernelError> {
        match self.interrupts.get(&level) {
            Some(&object) => Ok(Some((
                memory.read32(object + 0x0c)? as u8,
                memory.read8(object + 0x12)? == 1,
            ))),
            None => Ok(None),
        }
    }

    /// Runs the service routine connected at `level`: ServiceRoutine(Interrupt,
    /// ServiceContext) stdcall at the object's IRQL, on the interrupt stack
    /// (or below the running routine when nested). The caller checks that
    /// interrupts are enabled and the IRQL is lower. False when nothing is
    /// connected at that level.
    pub fn deliver_interrupt(
        &mut self,
        memory: &mut Memory,
        level: u32,
    ) -> Result<bool, KernelError> {
        let Some(&object) = self.interrupts.get(&level) else {
            return Ok(false);
        };
        let routine = memory.read32(object)?;
        let context = memory.read32(object + 4)?;
        let irql = memory.read32(object + 0x0c)? as u8;
        let top = match self.interrupt_frames.last() {
            Some(_) => self.cpu.regs[ESP],
            None => match self.interrupt_stack_top {
                Some(top) => top,
                None => {
                    let top =
                        self.reserve_dynamic(memory, INTERRUPT_STACK_SIZE)? + INTERRUPT_STACK_SIZE;
                    self.interrupt_stack_top = Some(top);
                    top
                }
            },
        };
        let sp = top - 12;
        for (index, value) in [INTERRUPT_RETURN, object, context].into_iter().enumerate() {
            memory.write32(sp + index as u32 * 4, value)?;
        }
        let interrupted_irql = memory.read8(KPCR_ADDRESS + 0x24)?;
        self.interrupt_frames.push((
            DpcFrame {
                cpu: self.cpu,
                irql: interrupted_irql,
            },
            sp + 12,
        ));
        let count = memory.read32(object + 0x14)?;
        memory.write32(object + 0x14, count.wrapping_add(1))?;
        self.cpu.regs[ESP] = sp;
        self.cpu.eip = routine;
        // The HAL raises the IRQL and enables interrupts again before the
        // routine runs, so a higher level can nest.
        self.cpu.eflags |= IF;
        memory.write8(KPCR_ADDRESS + 0x24, irql)?;
        Ok(true)
    }

    /// A service routine returned: resume what it interrupted.
    fn interrupt_returned(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let Some(&(frame, sp)) = self.interrupt_frames.last() else {
            return Err(KernelError::Invalid(
                "interrupt return outside a service routine",
            ));
        };
        if self.cpu.regs[ESP] != sp {
            return Err(KernelError::Invalid(
                "service routine returned without removing its two stdcall arguments",
            ));
        }
        self.interrupt_frames.pop();
        self.cpu = frame.cpu;
        memory.write8(KPCR_ADDRESS + 0x24, frame.irql)?;
        Ok(KernelOutcome::Continue)
    }

    /// Starts the queued DPCs: routine(Dpc, Context, Argument1, Argument2)
    /// runs stdcall on the DPC stack at DISPATCH_LEVEL with interrupts on,
    /// the interrupted context saved. False when none is queued.
    pub fn deliver_dpc(&mut self, memory: &mut Memory) -> Result<bool, KernelError> {
        if self.dpc_frame.is_some() || !self.has_pending_dpcs() {
            return Ok(false);
        }
        let top = match self.dpc_stack_top {
            Some(top) => top,
            None => {
                let top = self.reserve_dynamic(memory, DPC_STACK_SIZE)? + DPC_STACK_SIZE;
                self.dpc_stack_top = Some(top);
                top
            }
        };
        let Some(call) = self.take_dpc(memory)? else {
            return Ok(false);
        };
        let irql = memory.read8(KPCR_ADDRESS + 0x24)?;
        self.dpc_frame = Some(DpcFrame {
            cpu: self.cpu,
            irql,
        });
        self.enter_dpc(memory, call, top)?;
        Ok(true)
    }

    fn enter_dpc(
        &mut self,
        memory: &mut Memory,
        call: GuestDpc,
        top: u32,
    ) -> Result<(), KernelError> {
        let sp = top - 20;
        for (index, value) in [
            DPC_RETURN,
            call.dpc,
            call.context,
            call.argument1,
            call.argument2,
        ]
        .into_iter()
        .enumerate()
        {
            memory.write32(sp + index as u32 * 4, value)?;
        }
        self.cpu.regs[ESP] = sp;
        self.cpu.eip = call.routine;
        self.cpu.eflags |= IF;
        memory.write8(KPCR_ADDRESS + 0x24, 2)?;
        Ok(())
    }

    /// A DPC returned: run the next one, or resume the interrupted context.
    fn dpc_returned(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        let (Some(frame), Some(top)) = (self.dpc_frame, self.dpc_stack_top) else {
            return Err(KernelError::Invalid("DPC return outside a DPC"));
        };
        if self.cpu.regs[ESP] != top {
            return Err(KernelError::Invalid(
                "DPC routine returned without removing its four stdcall arguments",
            ));
        }
        if memory.read8(KPCR_ADDRESS + 0x24)? != 2 {
            return Err(KernelError::Invalid(
                "DPC routine returned at an IRQL other than DISPATCH_LEVEL",
            ));
        }
        if let Some(call) = self.take_dpc(memory)? {
            self.enter_dpc(memory, call, top)?;
        } else {
            self.cpu = frame.cpu;
            memory.write8(KPCR_ADDRESS + 0x24, frame.irql)?;
            self.dpc_frame = None;
        }
        Ok(KernelOutcome::Continue)
    }

    pub fn dispatch_return(&mut self, memory: &mut Memory) -> Result<KernelOutcome, KernelError> {
        match self.cpu.eip {
            SYNCH_RETURN => {
                let ([old], return_to, after) = self.arguments::<1>(memory)?;
                if old > 31 {
                    return Err(KernelError::Invalid("invalid saved synchronization IRQL"));
                }
                memory.write8(KPCR_ADDRESS + 0x24, old as u8)?;
                Ok(self.returned(return_to, after, self.cpu.regs[EAX] & 0xff))
            }
            DPC_RETURN => self.dpc_returned(memory),
            INTERRUPT_RETURN => self.interrupt_returned(memory),
            BOOTSTRAP_RETURN if self.current == Some(0) => self.terminate(memory, 0),
            THREAD_RETURN if self.current.is_some_and(|n| n != 0) => self.terminate(memory, 0),
            _ => Err(KernelError::Invalid("unexpected thread return address")),
        }
    }
}

impl Kernel {
    pub(crate) fn media_id(&self) -> (Option<u32>, Option<crate::xiso::Volume>) {
        let xbe = self.sections.as_ref().map(Sections::source_id);
        let dvd = self.optical.as_ref().map(|disc| disc.volume().clone());
        (xbe, dvd)
    }

    /// Reuse the read-only reader after validating the scheduler and media.
    pub(crate) fn reconnect(&mut self, boot: &mut Self) -> Result<(), String> {
        let threads = self.threads.len();
        if self.last >= threads || self.current.is_some_and(|n| n >= threads)
            || self.waits.keys().any(|&n| n >= threads)
            || self.handles.values().any(|handle| matches!(handle, Handle::Thread(n) if *n >= threads))
            || (boot.optical.is_none() && !self.disc_files.is_empty())
        {
            return Err("invalid Xbox thread or file handle".into());
        }
        match (&mut self.sections, &mut boot.sections) {
            (Some(sections), Some(source)) => sections.reconnect(source)?,
            (None, None) => {}
            _ => return Err("missing Xbox program sections".into()),
        }
        self.optical = boot.optical.take();
        Ok(())
    }
}
