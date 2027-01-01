//! Native IOP command/RPC service for direct-ELF HLE boot.
//!
//! The native BIOS runs guest module jobs on our R3000A. Its command receiver
//! and replies use the real IOP DMA10/9 controllers and shared SIF FIFOs; it never
//! edits EE RPC-client/semaphore state on the guest's behalf. Unknown RPC SIDs
//! bind to null, and unsupported calls fail diagnostically rather than returning
//! a fabricated device result. Wire ABI: ps2sdk sifcmd/sifrpc and fileio.c.
use crate::disc_fs::{Disc, DiscError, DiscFs, SharedDisc};
use crate::iop::Bus;
use crate::iop_heap::SharedSysmem;
use crate::sif_rpc::{self as wire, CommandHeader, RpcBind, RpcCall, RpcOther};
use crate::{Memory, MemoryError};
use std::collections::{BTreeMap, VecDeque};

pub const COMMAND_BUFFER: u32 = 0x0001_0000;
pub const SREG_BUFFER: u32 = 0x0001_0100;
pub const PACKET_POOLS: u32 = 0x0001_0200;
const SERVER_BASE: u32 = 0x0001_1a00;
const QUEUE_BASE: u32 = 0x0001_2a00;
const TX_TAG: u32 = 0x0001_2b00;
const TX_DATA: u32 = 0x0001_3000;
const TX_CAPACITY: usize = 0x4000;
const SERVER_BUFFERS: u32 = 0x0001_8000;
const SERVER_CAPACITY: u32 = 0x1000;
const MAX_SERVERS: usize = 32;
const QUEUE_CAPACITY: usize = 32;
const MAX_PENDING_BYTES: usize = 8 * 1024 * 1024;
pub const HEAP_START: u32 = 0x0004_0000;
pub const HEAP_END: u32 = 0x0020_0000;
pub const IOP_HEAP_SID: u32 = 0x8000_0003;
pub const SIF_INITIALIZED: u32 = 0x0001_0000;
pub const COMMAND_INITIALIZED: u32 = 0x0002_0000;
const START: u32 = 1 << 24;
const DICR2: u32 = 0x1f80_1574;
const RX_EVENT: u32 = 1 << 27;
const TX_EVENT: u32 = 1 << 26;
pub const BOOT_END: u32 = 0x0004_0000;
pub const POST_BOOT_CODE: u32 = 0x0000_c000;

#[derive(Debug)]
pub enum HleError {
    Memory(MemoryError),
    Wire(wire::WireError),
    Disc(DiscError),
    Bios(crate::iop_bios::Error),
    Rpc(crate::iop_rpc::Error),
    Reboot(crate::iop_reboot::RebootError),
    Invalid {
        command: u32,
        reason: &'static str,
    },
    UnknownServer {
        address: u32,
        client: u32,
        function: u32,
    },
    UnsupportedCall {
        server: u32,
        function: u32,
    },
    /// A call whose argument or result is bigger than the service takes.
    CallTooLarge {
        server: u32,
        function: u32,
        send: u32,
        receive: u32,
        capacity: u32,
    },
    UnsupportedReset {
        mode: u32,
        arguments: Vec<u8>,
    },
    UnavailableModule {
        path: String,
    },
    Capacity(&'static str),
}
impl std::fmt::Display for HleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(e) => e.fmt(f),
            Self::Wire(e) => e.fmt(f),
            Self::Disc(e) => e.fmt(f),
            Self::Bios(e) => e.fmt(f),
            Self::Rpc(e) => e.fmt(f),
            Self::Reboot(e) => e.fmt(f),
            Self::Invalid { command, reason } => write!(f, "SIF {command:08x}: {reason}"),
            Self::UnknownServer {
                address,
                client,
                function,
            } => {
                write!(
                    f,
                    "unregistered IOP RPC handle {address:08x} (client {client:08x}, function {function})"
                )
            }
            Self::CallTooLarge {
                server,
                function,
                send,
                receive,
                capacity,
            } => write!(
                f,
                "IOP RPC {server:08x} function {function}: {send} bytes sent and {receive} received do not fit the service (it takes {capacity} and {TX_CAPACITY})"
            ),
            Self::UnsupportedCall { server, function } => {
                write!(f, "unsupported IOP RPC {server:08x} function {function}")
            }
            Self::UnsupportedReset { mode, arguments } => write!(
                f,
                "IOP reboot loader is not implemented: mode {mode}, arguments {:?}",
                String::from_utf8_lossy(arguments)
            ),
            Self::UnavailableModule { path } => write!(f, "IOP module is not available: {path}"),
            Self::Capacity(reason) => write!(f, "IOP HLE capacity: {reason}"),
        }
    }
}
impl std::error::Error for HleError {}
impl From<MemoryError> for HleError {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}
impl From<wire::WireError> for HleError {
    fn from(value: wire::WireError) -> Self {
        Self::Wire(value)
    }
}
impl From<DiscError> for HleError {
    fn from(value: DiscError) -> Self {
        Self::Disc(value)
    }
}
impl From<crate::iop_bios::Error> for HleError {
    fn from(value: crate::iop_bios::Error) -> Self {
        Self::Bios(value)
    }
}
impl From<crate::iop_rpc::Error> for HleError {
    fn from(value: crate::iop_rpc::Error) -> Self {
        Self::Rpc(value)
    }
}
impl From<crate::iop_reboot::RebootError> for HleError {
    fn from(value: crate::iop_reboot::RebootError) -> Self {
        Self::Reboot(value)
    }
}
fn invalid(command: u32, reason: &'static str) -> HleError {
    HleError::Invalid { command, reason }
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn mapped_iop(address: u32, size: usize) -> Result<u32, HleError> {
    let physical = match address {
        0..=0x007f_ffff => address,
        0x8000_0000..=0x807f_ffff | 0xa000_0000..=0xa07f_ffff => address & 0x1fff_ffff,
        _ => return Err(invalid(0, "IOP service address is outside RAM")),
    };
    let offset = physical & 0x001f_ffff;
    if size > 0x0020_0000 - offset as usize {
        return Err(invalid(
            0,
            "IOP service range crosses a RAM mirror boundary",
        ));
    }
    Ok(0x1c00_0000 | offset)
}
fn ee_destination(memory: &Memory, address: u32, size: usize) -> Result<u32, HleError> {
    // IOP SIFMAN strips the EE segment prefix before building a destination
    // tag. Bit31 in that tag means scratchpad, not the caller's KSEG0 alias.
    let target = (address & 0x1fff_ffff) & !15;
    let rounded = size.next_multiple_of(16);
    if crate::memory::ram_offset(target, rounded).is_none() {
        return Err(invalid(0, "RPC DMA destination is outside writable EE RAM"));
    }
    memory.check_range(target, rounded)?;
    Ok(target)
}

/// One bounded service invocation, whose input resides in actual IOP RAM.
#[derive(Clone, Copy, Debug)]
pub struct ServiceCall {
    pub function: u32,
    pub buffer: u32,
    pub size: u32,
    pub reply_buffer: u32,
}
pub struct ServiceContext<'a> {
    pub memory: &'a mut Memory,
    pub disc: &'a mut Option<DiscFs>,
    pub bios: &'a mut crate::iop_bios::Bios,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RpcOutcome {
    Pending,
    Ready(Option<u32>),
}
/// A native service backend. Ready names actual IOP result RAM, or a null
/// result. The transport performs real DMA before END/raw completion. Pending
/// denotes an actual backend job; it never means a fabricated successful call.
pub trait RpcService {
    /// Start once. A pending job retains its server until poll returns Ready;
    /// it is never restarted because a FIFO is full or a guest thread sleeps.
    fn begin(
        &mut self,
        call: ServiceCall,
        context: ServiceContext<'_>,
    ) -> Result<RpcOutcome, HleError> {
        self.call(
            call.function,
            call.buffer,
            call.size,
            call.reply_buffer,
            context.memory,
            context.disc,
        )
        .map(RpcOutcome::Ready)
    }
    fn poll(&mut self, _context: ServiceContext<'_>) -> Result<RpcOutcome, HleError> {
        Err(invalid(
            0,
            "RPC backend has no pending-job poll implementation",
        ))
    }
    fn max_extra_dma(&self) -> usize {
        0
    }
    fn take_extra_dma(&mut self) -> Vec<ServiceDma> {
        Vec::new()
    }
    /// SIF commands the service sends to the EE besides the call's own end, after its data and
    /// before the end (FILEIO's 2200 replies). They share the extra-DMA reservation.
    fn take_commands(&mut self) -> Vec<Vec<u8>> {
        Vec::new()
    }
    /// Called only after the final reply DMA was accepted by the SIF link.
    fn transfer_complete(&mut self) {}
    fn call(
        &mut self,
        function: u32,
        buffer: u32,
        size: u32,
        reply_buffer: u32,
        memory: &mut Memory,
        disc: &mut Option<DiscFs>,
    ) -> Result<Option<u32>, HleError>;
}

/// Additional real data emitted by a native RPC service before its result and
/// completion. Disc ranges remain streaming plans rather than full RAM copies.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum DmaSource {
    Bytes(Vec<u8>),
    DiscRange { offset: u64, length: u32 },
}
impl DmaSource {
    fn size(&self) -> usize {
        match self {
            Self::Bytes(data) => data.len(),
            Self::DiscRange { length, .. } => *length as usize,
        }
    }
    fn resident_bytes(&self) -> usize {
        match self {
            Self::Bytes(data) => data.len(),
            Self::DiscRange { .. } => 0,
        }
    }
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ServiceDma {
    pub destination: u32,
    pub source: DmaSource,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HeapService {
    #[serde(skip)]
    heap: SharedSysmem,
}
impl RpcService for HeapService {
    fn call(
        &mut self,
        function: u32,
        buffer: u32,
        size: u32,
        reply_buffer: u32,
        memory: &mut Memory,
        disc: &mut Option<DiscFs>,
    ) -> Result<Option<u32>, HleError> {
        if !matches!(function, 1..=7) {
            return Err(HleError::UnsupportedCall {
                server: IOP_HEAP_SID,
                function,
            });
        }
        // Functions 1 to 3 take a word (the load a path after it), 4 takes the three words of
        // AllocSysMemory, and the queries 5 to 7 take nothing.
        let needed = match function {
            1..=3 => 4,
            4 => 12,
            _ => 0,
        };
        if size < needed {
            return Err(invalid(
                wire::CMD_RPC_CALL,
                "IOPHEAP call is missing arguments",
            ));
        }
        let argument = if needed != 0 {
            memory.read_u32(mapped_iop(buffer, 4)?)?
        } else {
            0
        };
        let result = match function {
            1 => self.heap.allocate(argument).unwrap_or(0),
            2 => self.heap.free(argument) as u32,
            // sceSifAllocSysMemory, AllocSysMemory's arguments with the size first (as Katamari
            // Damacy sends them: 266 KiB, mode 0, no address), and the size of IOP RAM, the
            // largest free block and the free total, as SYSMEM's own calls answer them.
            4 => {
                let [bytes, mode, address] = std::array::from_fn(|i| {
                    memory
                        .read_u32(mapped_iop(buffer + 4 * i as u32, 4).unwrap_or(0))
                        .unwrap_or(0)
                });
                self.heap
                    .allocate_raw(mode, bytes, address)
                    .map_or(0, |block| block.address)
            }
            5 => self.heap.query_mem_size(),
            6 => self.heap.query_max_free_mem_size(),
            7 => self.heap.query_total_free_mem_size(),
            _ => {
                let available = (size as usize).min(256);
                if available <= 4 {
                    return Err(invalid(wire::CMD_RPC_CALL, "IOPHEAP load needs a path"));
                }
                let bytes = memory.read(mapped_iop(buffer + 4, available - 4)?, available - 4)?;
                let end = bytes
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or_else(|| invalid(wire::CMD_RPC_CALL, "IOPHEAP path is not terminated"))?;
                let path = std::str::from_utf8(&bytes[..end])
                    .map_err(|_| invalid(wire::CMD_RPC_CALL, "non-UTF8 IOPHEAP path"))?;
                if let Some(fs) = disc.as_mut() {
                    match fs.find(path) {
                        Ok(entry) if !entry.is_directory => {
                            let destination = mapped_iop(argument, entry.size as usize)?;
                            let physical = destination & 0x001f_ffff;
                            if entry.size != 0
                                && physical < HEAP_START
                                && u64::from(physical) + u64::from(entry.size)
                                    > u64::from(COMMAND_BUFFER)
                            {
                                return Err(invalid(
                                    wire::CMD_RPC_CALL,
                                    "load would overwrite reserved IOP services",
                                ));
                            }
                            let data = fs.read_file(path, (HEAP_END - physical) as usize)?;
                            memory.load(destination, &data)?;
                            0
                        }
                        Ok(_) | Err(DiscError::NotFound(_)) => u32::MAX,
                        Err(error) => return Err(error.into()),
                    }
                } else {
                    u32::MAX
                } // An absent disc cannot open cdrom files.
            }
        };
        memory.write_u32(mapped_iop(reply_buffer, 4)?, result)?;
        Ok(Some(reply_buffer))
    }
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Server {
    sid: u32,
    address: u32,
    buffer: u32,
    capacity: u32,
    backend: Backend,
}

/// Native RPC servers may hold in-flight jobs at any field boundary. Only
/// user-supplied diagnostic services lack a portable snapshot format.
#[derive(serde::Serialize, serde::Deserialize)]
enum Backend {
    Heap(HeapService),
    Drive(crate::cdvd_hle::Service),
    Loadfile(crate::loadfile_hle::Loadfile),
    Fileio(crate::iop_fileio::Fileio),
    #[serde(skip)]
    Custom(Box<dyn RpcService>),
}

impl std::ops::Deref for Backend {
    type Target = dyn RpcService;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Heap(s) => s,
            Self::Drive(s) => s,
            Self::Loadfile(s) => s,
            Self::Fileio(s) => s,
            Self::Custom(s) => s.as_ref(),
        }
    }
}

impl std::ops::DerefMut for Backend {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Heap(s) => s,
            Self::Drive(s) => s,
            Self::Loadfile(s) => s,
            Self::Fileio(s) => s,
            Self::Custom(s) => s.as_mut(),
        }
    }
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Outbound {
    destination: u32,
    source: DmaSource,
    cursor: usize,
    interrupt: bool,
    complete_service: Option<usize>,
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
enum Request {
    Bind(RpcBind),
    Call(RpcCall),
    Other(RpcOther),
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct PendingCall {
    server: usize,
    call: RpcCall,
    maximum_extra: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RebootPhase {
    TerminateEi,
    TerminateDi,
    Quiesce,
    AwaitPeerAck,
    StartFirmware,
    PostBoot(u32),
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct RebootState {
    phase: RebootPhase,
    firmware: Option<crate::iop_reboot::NativeFirmwareProfile>,
    bootend_published: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub generation: u64,
    pub reboots_completed: u64,
    pub reboot_phase: Option<RebootPhase>,
    pub firmware_profile: Option<crate::iop_reboot::NativeFirmwareProfile>,
    pub transfers_cancelled: u64,
    pub calls_cancelled: u64,
    pub ingress_words_discarded: u64,
    pub command_buffer: u32,
    pub ee_buffer: Option<u32>,
    pub command_initialized: bool,
    pub rpc_initialized: bool,
    pub peer_rpc_initialized: bool,
    pub system_events: u32,
    pub commands_received: u64,
    pub calls_executed: u64,
    pub transfers_started: u64,
    pub transfers_completed: u64,
    pub requests_pending: usize,
    pub replies_pending: usize,
    pub last_command: Option<u32>,
    pub last_bind: Option<u32>,
    /// The latest binds (at most [`BIND_HISTORY`]) as (service ID, whether a server answered).
    pub binds: Vec<(u32, bool)>,
    /// The latest calls (at most [`BIND_HISTORY`]) as (service ID, function).
    pub calls: Vec<(u32, u32)>,
    pub last_call: Option<(u32, u32)>,
    pub servers: Vec<(u32, u32, u32)>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct IopHle {
    generation: u64,
    reboots_completed: u64,
    reboot: Option<RebootState>,
    firmware_profile: Option<crate::iop_reboot::NativeFirmwareProfile>,
    transfers_cancelled: u64,
    calls_cancelled: u64,
    ingress_words_discarded: u64,
    bound_clients: BTreeMap<u32, u32>,
    bios: crate::iop_bios::Bios,
    drive: Option<crate::cdvd_hle::Drive>,
    console_profile: Option<crate::cdvd_hle::DriveProfile>,
    ee_buffer: Option<u32>,
    command_initialized: bool,
    rpc_initialized: bool,
    peer_rpc_initialized: bool,
    rpc_notification_sent: bool,
    sregs: [u32; 32],
    servers: Vec<Server>,
    #[serde(skip)]
    disc: SharedDisc,
    requests: VecDeque<Request>,
    pending_calls: VecDeque<PendingCall>,
    guest_sources: VecDeque<(crate::iop_rpc::Token, u32)>,
    replies: VecDeque<Outbound>,
    tx_active: bool,
    prefer_native_dma: bool,
    tx_completion: Option<usize>,
    tx_retained: bool,
    tx_end: u32,
    commands_received: u64,
    calls_executed: u64,
    transfers_started: u64,
    transfers_completed: u64,
    last_command: Option<u32>,
    last_bind: Option<u32>,
    binds: std::collections::VecDeque<(u32, bool)>,
    calls: std::collections::VecDeque<(u32, u32)>,
    last_call: Option<(u32, u32)>,
}
/// How many binds the status keeps.
pub const BIND_HISTORY: usize = 16;
impl IopHle {
    /// Install actual command buffers, handlers, RPC pools and native backends,
    /// then arm DMA10 before advertising the command receiver through SMFLAG.
    pub fn boot(memory: &mut Memory) -> Result<Self, HleError> {
        let heap = SharedSysmem::new(HEAP_START)
            .map_err(|_| invalid(0, "invalid reserved IOP heap range"))?;
        let bios = crate::iop_bios::Bios::new(memory, heap.clone())?;
        let mut service = Self {
            generation: 0,
            reboots_completed: 0,
            reboot: None,
            firmware_profile: None,
            transfers_cancelled: 0,
            calls_cancelled: 0,
            ingress_words_discarded: 0,
            bound_clients: BTreeMap::new(),
            bios,
            drive: None,
            console_profile: None,
            ee_buffer: None,
            command_initialized: false,
            rpc_initialized: false,
            peer_rpc_initialized: false,
            rpc_notification_sent: false,
            sregs: [0; 32],
            servers: Vec::new(),
            disc: SharedDisc::default(),
            requests: VecDeque::new(),
            pending_calls: VecDeque::new(),
            guest_sources: VecDeque::new(),
            replies: VecDeque::new(),
            tx_active: false,
            prefer_native_dma: false,
            tx_completion: None,
            tx_retained: false,
            tx_end: 0,
            commands_received: 0,
            calls_executed: 0,
            transfers_started: 0,
            transfers_completed: 0,
            last_command: None,
            last_bind: None,
            binds: Default::default(),
            calls: Default::default(),
            last_call: None,
        };
        memory.load(
            0x1c00_0000 | COMMAND_BUFFER,
            &vec![0; (HEAP_START - COMMAND_BUFFER) as usize],
        )?;
        service.register_backend(memory, IOP_HEAP_SID, 256, Backend::Heap(HeapService { heap }))?;
        // SIFMAN/SIFCMD receiver state, independent of the EE controller enable.
        Bus::write32(memory, 0x1f80_1570, (8 << 8) | (8 << 12))?;
        Bus::write32(memory, 0x1f80_1578, 1)?;
        Bus::write32(memory, 0x1f80_157c, 1)?;
        Bus::write32(memory, 0x1f80_10f4, 1 << 23)?;
        Bus::write32(memory, DICR2, (1 << 10) | (1 << 18) | (1 << 19))?;
        let mask = Bus::read32(memory, 0x1f80_1074)?;
        Bus::write32(memory, 0x1f80_1074, mask | (1 << 3))?;
        Bus::write32(memory, 0x1f80_1078, 1)?;
        Self::arm_receiver(memory)?;
        service.bios.complete_sif_init()?;
        // SMCOM is the IOP receive buffer. Software SYSREGs and EE SREG0 are
        // intentionally untouched; the guest must perform its own handshake.
        memory
            .hardware
            .sif_iop_write(1, COMMAND_BUFFER)
            .map_err(|reason| invalid(0, reason))?;
        memory
            .hardware
            .sif_iop_write(3, SIF_INITIALIZED | COMMAND_INITIALIZED)
            .map_err(|reason| invalid(0, reason))?;
        service.bios.set_disc(service.disc.clone());
        Ok(service)
    }

    /// Our complete current native firmware environment. Low-level `boot`
    /// remains useful for transport tests with explicitly registered services.
    pub fn boot_console(
        memory: &mut Memory,
        profile: crate::cdvd_hle::DriveProfile,
    ) -> Result<Self, HleError> {
        Self::boot_console_using(memory, profile, None, None)
    }
    fn boot_console_using(
        memory: &mut Memory,
        profile: crate::cdvd_hle::DriveProfile,
        old_drive: Option<crate::cdvd_hle::Drive>,
        firmware: Option<crate::iop_reboot::NativeFirmwareProfile>,
    ) -> Result<Self, HleError> {
        let mut service = Self::boot(memory)?;
        let (drive, backends) = match old_drive {
            Some(drive) => {
                let backends = crate::cdvd_hle::reboot_services(&drive);
                (drive, backends)
            }
            None => crate::cdvd_hle::native_services(profile.clone()),
        };
        for (sid, capacity, backend) in backends {
            service.register_backend(memory, sid, capacity, Backend::Drive(backend))?;
        }
        let loadfile_profile = firmware
            .map(crate::loadfile_hle::NativeLoadfileProfile::for_firmware)
            .unwrap_or_default();
        service.register_backend(
            memory, crate::loadfile_hle::SID, crate::loadfile_hle::CAPACITY,
            Backend::Loadfile(crate::loadfile_hle::Loadfile::with_profile(loadfile_profile)),
        )?;
        let fileio = crate::iop_fileio::Fileio::with_version(
            firmware
                .map(|profile| profile.loadfile_version())
                .unwrap_or(crate::iop_reboot::DEFAULT_LOADFILE_VERSION),
        );
        service.register_backend(memory, crate::iop_fileio::SID, crate::iop_fileio::CAPACITY, Backend::Fileio(fileio))?;
        service.bios.set_drive(Some(drive.clone()));
        service.bios.set_drive_clock(profile.rtc);
        service.drive = Some(drive);
        service.console_profile = Some(profile);
        Ok(service)
    }
    /// Rc identity matters here. Firmware, DMA and high-level services must
    /// see one heap, one drive and the same host-mounted read-only media.
    pub(crate) fn reconnect(&mut self, current: &Self) -> Result<(), String> {
        self.disc = current.disc.clone();
        self.bios.set_disc(self.disc.clone());
        self.bios.reconnect_sysmem();
        self.bios.set_drive(self.drive.clone());
        let count = self.servers.len();
        if count > MAX_SERVERS || self.pending_calls.iter().any(|p| p.server >= count)
            || self.tx_completion.is_some_and(|i| i >= count)
            || self.replies.iter().any(|r| r.complete_service.is_some_and(|i| i >= count))
        {
            return Err("invalid PS2 RPC queue".into());
        }
        for server in &mut self.servers {
            match &mut server.backend {
                Backend::Heap(heap) if server.sid == IOP_HEAP_SID => heap.heap = self.bios.sysmem(),
                Backend::Drive(service) if server.sid == service.sid => {
                    service.drive = self.drive.clone().ok_or("missing PS2 drive")?;
                }
                Backend::Fileio(_) if server.sid == crate::iop_fileio::SID => {}
                Backend::Loadfile(_) if server.sid == crate::loadfile_hle::SID => {}
                _ => return Err("invalid PS2 RPC service".into()),
            }
        }
        Ok(())
    }

    pub(crate) fn volume_id(&self) -> Option<u32> {
        self.disc.borrow().as_ref().map(|fs| fs.volume_id)
    }

    pub fn cdvd_drive(&self) -> Option<&crate::cdvd_hle::Drive> {
        self.drive.as_ref()
    }

    fn prepare_reboot(&mut self, packet: &[u8]) -> Result<(), HleError> {
        use crate::iop_reboot::{BootRequest, ResetRequest, RomImage};
        let request = ResetRequest::decode(packet)?;
        if self.console_profile.is_none() {
            return Err(HleError::UnsupportedReset {
                mode: request.mode,
                arguments: request.arguments,
            });
        }
        if self.reboot.is_some() {
            return Err(invalid(wire::CMD_RESET, "IOP reboot is already active"));
        }
        self.generation
            .checked_add(1)
            .ok_or(HleError::Capacity("IOP generation space exhausted"))?;
        let images = match request.plan()? {
            BootRequest::NativeDefault => Vec::new(),
            BootRequest::Udnl { images } => images,
        };
        // The two recognized standard bundles select our own native firmware.
        // Arbitrary updater executables, merged images and custom code need
        // actual execution support, and never become success by file name.
        if images.len() > 1 {
            return Err(invalid(
                wire::CMD_RESET,
                "multiple firmware overlays are not implemented",
            ));
        }
        let firmware = if let Some(path) = images.first() {
            if path.starts_with("rom0:") {
                return Err(HleError::UnavailableModule { path: path.clone() });
            }
            let mut disc = self.disc.borrow_mut();
            let fs = disc
                .as_mut()
                .ok_or_else(|| HleError::UnavailableModule { path: path.clone() })?;
            let image = fs.read_file(path, 2 * 1024 * 1024)?;
            drop(disc);
            Some(RomImage::parse(&image)?.recognize_native_profile()?)
        } else {
            None
        };
        self.reboot = Some(RebootState {
            phase: if self.bios.has_library_exits() {
                RebootPhase::TerminateEi
            } else {
                RebootPhase::Quiesce
            },
            firmware,
            bootend_published: false,
        });
        Ok(())
    }

    /// Each transition performs actual teardown/initialization. PostBoot is a
    /// real R3000A thread whose SW publishes BOOTEND through the SIF MMIO port.
    /// No flag is asserted because an image parser or a timeout finished.
    fn advance_reboot(&mut self, memory: &mut Memory) -> Result<(), HleError> {
        let mut state = self.reboot.unwrap();
        if state.phase == RebootPhase::TerminateEi {
            if !self
                .bios
                .library_exit_progress(memory, crate::iop_library_lifecycle::Phase::Ei)?
            {
                self.bios.advance_ticks(1)?;
                self.bios.step(memory)?;
                return Ok(());
            }
            // EI-only exits have actually returned. The second pass executes
            // real guest code with hardware interrupt delivery disabled.
            Bus::write32(memory, 0x1f80_1078, 0)?;
            state.phase = RebootPhase::TerminateDi;
            self.reboot = Some(state);
        }
        if state.phase == RebootPhase::TerminateDi {
            if !self
                .bios
                .library_exit_progress(memory, crate::iop_library_lifecycle::Phase::Di)?
            {
                self.bios.advance_ticks(1)?;
                self.bios.step(memory)?;
                return Ok(());
            }
            state.phase = RebootPhase::Quiesce;
            self.reboot = Some(state);
        }
        match state.phase {
            RebootPhase::TerminateEi | RebootPhase::TerminateDi => {
                return Err(invalid(
                    wire::CMD_RESET,
                    "library exit phase did not advance",
                ));
            }
            RebootPhase::Quiesce => {
                let guest_calls = self.bios.rpc().pending_calls();
                self.bios.cancel_sif_dma(memory)?;
                self.generation += 1;
                self.transfers_cancelled += u64::from(self.tx_active);
                self.calls_cancelled += (self.pending_calls.len() + guest_calls) as u64;
                self.bios.sysmem().invalidate();
                self.requests.clear();
                self.pending_calls.clear();
                // Reset cancellation drops these tokens without publishing
                // source completion or running an old-generation callback.
                self.guest_sources.clear();
                self.replies.clear();
                self.bound_clients.clear();
                self.servers.clear();
                self.tx_active = false;
                self.tx_completion = None;
                self.tx_retained = false;
                self.command_initialized = false;
                self.rpc_initialized = false;
                self.peer_rpc_initialized = false;
                self.rpc_notification_sent = false;
                self.ee_buffer = None;
                self.sregs = [0; 32];
                // Own firmware reset of the IOP, not the EE: no fabricated EE
                // DMA completion or SYSREG/client/semaphore edits occur here.
                // The USB bus master owns RAM references independently of
                // the IOP CPU. Our firmware explicitly resets it before that
                // RAM can be reused; replacing the kernel alone cannot do so.
                Bus::write32(memory, crate::ohci::BASE + 8, 1)?;
                Bus::write32(memory, crate::ohci::BASE + 0x80, 0)?;
                // Resetting DMAC disconnects its jobs, not SPU2's sound RAM,
                // voices or clock. Accepted words remain accepted; cancelled
                // jobs publish neither DMA completion nor an old callback.
                memory.spu2.cancel_dma(0);
                memory.spu2.cancel_dma(1);
                let pads = memory.iop_hardware.sio2.pads();
                let cards = memory.iop_hardware.sio2.cards();
                memory.iop_hardware = crate::iop_bus::IopHardware::default();
                memory.iop_hardware.sio2.restore_pads(pads);
                memory.iop_hardware.sio2.restore_cards(cards);
                memory.sif.fifo[0].clear();
                self.ingress_words_discarded += memory.sif.fifo[1].len() as u64;
                memory.sif.fifo[1].clear();
                memory
                    .hardware
                    .sif_iop_write(1, 0)
                    .map_err(|s| invalid(wire::CMD_RESET, s))?;
                memory.load(0x1c00_0000, &vec![0; HEAP_END as usize])?;
                self.reboot = Some(RebootState {
                    phase: RebootPhase::AwaitPeerAck,
                    ..state
                });
            }
            RebootPhase::AwaitPeerAck => {
                // Cancelled-generation input can follow RESET in the same EE
                // source chain. Consume only already transmitted FIFO words;
                // the real EE DMA engine still retires every remaining QW.
                // Otherwise a stopped IOP receiver would deadlock EE STR at a
                // full FIFO forever. No cancelled payload is written to RAM.
                self.ingress_words_discarded += memory.sif.fifo[1].len() as u64;
                memory.sif.fifo[1].clear();
                // The EE reset sender ACK-clears its old SIFINIT/CMDINIT after
                // enqueueing RESET. Wait for that real write before publishing
                // the new receiver, so its late ACK cannot erase new readiness.
                if memory.read_u32(0x1000_f230)?
                    & (SIF_INITIALIZED | COMMAND_INITIALIZED | BOOT_END)
                    == 0
                    && memory.hardware.dma[6].chcr & 0x100 == 0
                {
                    self.reboot = Some(RebootState {
                        phase: RebootPhase::StartFirmware,
                        ..state
                    });
                }
            }
            RebootPhase::StartFirmware => {
                if memory.hardware.dma[6].chcr & 0x100 != 0 || !memory.sif.fifo[1].is_empty() {
                    self.reboot = Some(RebootState {
                        phase: RebootPhase::AwaitPeerAck,
                        ..state
                    });
                    return Ok(());
                }
                let profile = self.console_profile.clone().unwrap();
                let mut fresh =
                    Self::boot_console_using(memory, profile, self.drive.clone(), state.firmware)?;
                fresh.disc = self.disc.clone();
                fresh.bios.set_disc(fresh.disc.clone());
                fresh.generation = self.generation;
                fresh.reboots_completed = self.reboots_completed;
                fresh.transfers_cancelled = self.transfers_cancelled;
                fresh.calls_cancelled = self.calls_cancelled;
                fresh.ingress_words_discarded = self.ingress_words_discarded;
                fresh.commands_received = self.commands_received;
                fresh.calls_executed = self.calls_executed;
                fresh.transfers_started = self.transfers_started;
                fresh.transfers_completed = self.transfers_completed;
                fresh.last_command = self.last_command;
                fresh.last_bind = self.last_bind;
                fresh.binds = std::mem::take(&mut self.binds);
                fresh.calls = std::mem::take(&mut self.calls);
                fresh.last_call = self.last_call;
                fresh.firmware_profile = state.firmware;
                // Our independently written post-boot callback: SIF SMFLAG is
                // reached by a guest SW, with a real stack and thread return.
                let words = [0x3c08_1d00u32, 0x3c09_0004, 0xad09_0030, 0x03e0_0008, 0];
                for (i, word) in words.into_iter().enumerate() {
                    memory.write_u32(0x1c00_0000 | (POST_BOOT_CODE + i as u32 * 4), word)?;
                }
                let thread = fresh.bios.create_thread(
                    memory,
                    crate::iop_kernel::ThreadConfig {
                        entry: POST_BOOT_CODE,
                        gp: 0,
                        stack_base: 0,
                        stack_size: 512,
                        priority: 10,
                        attr: crate::iop_kernel::TH_C,
                        option: 0,
                    },
                )?;
                fresh.bios.start_thread(thread, 0)?;
                fresh.reboot = Some(RebootState {
                    phase: RebootPhase::PostBoot(thread),
                    ..state
                });
                *self = fresh;
            }
            RebootPhase::PostBoot(thread) => {
                self.bios.advance_ticks(1)?;
                self.bios.step(memory)?;
                // The peer may immediately ACK BOOTEND to request another
                // reboot while this callback is still returning. Retain proof
                // of its real SW, never require an ACK-cleared flag to persist.
                let published =
                    state.bootend_published || memory.read_u32(0x1000_f230)? & BOOT_END != 0;
                self.reboot = Some(RebootState {
                    bootend_published: published,
                    ..state
                });
                if self.bios.kernel().thread_status(thread).is_err() {
                    if !published {
                        return Err(invalid(
                            wire::CMD_RESET,
                            "post-boot callback exited without publishing BOOTEND",
                        ));
                    }
                    self.reboots_completed += 1;
                    self.reboot = None;
                }
            }
        }
        Ok(())
    }

    pub fn register_service(
        &mut self,
        memory: &mut Memory,
        sid: u32,
        capacity: u32,
        backend: Box<dyn RpcService>,
    ) -> Result<u32, HleError> {
        self.register_backend(memory, sid, capacity, Backend::Custom(backend))
    }

    fn register_backend(
        &mut self,
        memory: &mut Memory,
        sid: u32,
        capacity: u32,
        backend: Backend,
    ) -> Result<u32, HleError> {
        if self.reboot.is_some() {
            return Err(HleError::Capacity("IOP firmware is rebooting"));
        }
        if self.servers.iter().any(|s| s.sid == sid) {
            return Err(invalid(wire::CMD_RPC_BIND, "duplicate server SID"));
        }
        if self.servers.len() == MAX_SERVERS {
            return Err(HleError::Capacity("RPC server registry full"));
        }
        if capacity == 0 || capacity > SERVER_CAPACITY {
            return Err(invalid(wire::CMD_RPC_BIND, "invalid RPC input capacity"));
        }
        self.bios.rpc_mut().reserve_native_sid(sid)?;
        let index = self.servers.len() as u32;
        let address = SERVER_BASE + index * 128;
        let buffer = SERVER_BUFFERS + index * SERVER_CAPACITY;
        // 68-byte SifRpcServerData. func is zero: this service executes native
        // Rust, never a fabricated executable IOP callback pointer.
        let values = [(0, sid), (8, buffer), (12, capacity), (64, QUEUE_BASE)];
        for (offset, value) in values {
            memory.write_u32(mapped_iop(address + offset, 4)?, value)?;
        }
        self.servers.push(Server {
            sid,
            address,
            buffer,
            capacity,
            backend,
        });
        Ok(address)
    }
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            generation: self.generation,
            reboots_completed: self.reboots_completed,
            reboot_phase: self.reboot.map(|s| s.phase),
            firmware_profile: self.firmware_profile,
            transfers_cancelled: self.transfers_cancelled,
            calls_cancelled: self.calls_cancelled,
            ingress_words_discarded: self.ingress_words_discarded,
            command_buffer: COMMAND_BUFFER,
            ee_buffer: self.ee_buffer,
            command_initialized: self.command_initialized,
            rpc_initialized: self.rpc_initialized,
            peer_rpc_initialized: self.peer_rpc_initialized,
            system_events: self.bios.system_status_bits(),
            commands_received: self.commands_received,
            calls_executed: self.calls_executed,
            transfers_started: self.transfers_started,
            transfers_completed: self.transfers_completed,
            requests_pending: self.requests.len()
                + self.pending_calls.len()
                + self.bios.rpc().pending_calls(),
            replies_pending: self.replies.len()
                + usize::from(self.tx_active && !self.tx_retained)
                + self.bios.rpc().outbound_pending(),
            last_command: self.last_command,
            last_bind: self.last_bind,
            binds: self.binds.iter().copied().collect(),
            calls: self.calls.iter().copied().collect(),
            last_call: self.last_call,
            servers: self
                .servers
                .iter()
                .map(|s| (s.sid, s.address, s.buffer))
                .chain(
                    self.bios
                        .rpc()
                        .servers()
                        .map(|s| (s.sid, s.address, s.buffer)),
                )
                .collect(),
        }
    }
    pub fn attach_disc(&mut self, disc: Box<dyn Disc>) -> Result<(), HleError> {
        if self.reboot.is_some()
            || self.tx_active
            || !self.replies.is_empty()
            || !self.requests.is_empty()
            || !self.pending_calls.is_empty()
            || self.bios.rpc().work_pending()
        {
            return Err(HleError::Capacity(
                "cannot replace disc while RPC or DMA work is pending",
            ));
        }
        let filesystem = DiscFs::new(disc)?;
        *self.disc.borrow_mut() = Some(filesystem);
        Ok(())
    }
    pub fn sreg(&self, index: usize) -> Option<u32> {
        self.sregs.get(index).copied()
    }
    pub fn bios(&self) -> &crate::iop_bios::Bios {
        &self.bios
    }
    pub fn load_module(&mut self, memory: &mut Memory, bytes: &[u8]) -> Result<u32, HleError> {
        if self.reboot.is_some() {
            return Err(HleError::Capacity("IOP firmware is rebooting"));
        }
        Ok(self.bios.load_module(memory, bytes)?)
    }
    pub fn start_module(
        &mut self,
        memory: &mut Memory,
        id: u32,
        args: &[&[u8]],
    ) -> Result<u32, HleError> {
        if self.reboot.is_some() {
            return Err(HleError::Capacity("IOP firmware is rebooting"));
        }
        Ok(self.bios.start_module(memory, id, args)?)
    }
    /// Maximum idle IOP ticks, excluding the first wake-up tick. The machine
    /// must additionally stop at any intervening device event or bus access.
    pub fn idle_ticks(&self, memory: &Memory) -> u64 {
        if !self.transport_idle(memory)
            || memory.hardware.dma[6].chcr & 0x100 != 0
            || memory.iop_hardware.dma.remaining(10) != 0
            || !memory.sif.fifo[0].is_empty()
            || !memory.sif.fifo[1].is_empty()
        {
            return 0;
        }
        self.bios.idle_ticks(memory)
    }
    /// Charge only the prefix proven idle by idle_ticks. The final tick
    /// must see newly asserted device IRQs via the normal advance_bios path.
    pub(crate) fn advance_idle_bios(&mut self, ticks: u64) -> Result<(), HleError> {
        self.bios.advance_ticks(ticks)?;
        Ok(())
    }
    /// One instruction opportunity per explicit IOP clock tick. Idle and
    /// blocked threads still observe the clock; no host wall clock is used.
    pub fn advance_bios(&mut self, memory: &mut Memory, mut ticks: u64) -> Result<(), HleError> {
        while ticks != 0 {
            if self.reboot.is_some() {
                self.advance_reboot(memory)?;
            } else {
                if ticks > 1 {
                    let idle = self.bios.idle_ticks(memory).min(ticks);
                    if idle != 0 {
                        self.advance_idle_bios(idle)?;
                        ticks -= idle;
                        continue;
                    }
                }
                self.bios.advance_ticks(1)?;
                self.bios.step(memory)?;
            }
            ticks -= 1;
        }
        Ok(())
    }
    pub fn next_event_ee(&self) -> Option<u64> {
        let now = self.bios.kernel().now();
        let deadline = self.bios.kernel().next_deadline();
        let alarm = self.bios.next_alarm();
        let earliest = match (deadline, alarm) {
            (Some(d), Some(a)) => Some(d.min(a)),
            (Some(d), None) => Some(d),
            (None, Some(a)) => Some(a),
            (None, None) => None,
        }?;
        let iop_ticks = earliest.saturating_sub(now);
        Some(iop_ticks.saturating_mul(8).max(1))
    }
    pub fn work_pending(&self, memory: &Memory) -> bool {
        self.reboot.is_some()
            || self.bios.work_pending()
            || self.bios.interrupt_pending(memory)
            || self.bios.sif_dma().has_pending()
            || self.bios.sif_dma().owns_channel()
            || self.bios.rpc().outbound_pending() != 0
            || self.tx_active
            || !self.replies.is_empty()
            || !self.pending_calls.is_empty()
            || self.rpc_initialized && self.peer_rpc_initialized && !self.requests.is_empty()
            || memory.hardware.dma[6].chcr & 0x100 != 0
            || memory.iop_hardware.dma.remaining(10) != 0
            || !memory.sif.fifo[0].is_empty()
            || !memory.sif.fifo[1].is_empty()
            || memory.iop_hardware.dma.read(DICR2).unwrap_or(0) & RX_EVENT != 0
    }
    pub fn shutdown(self, memory: &mut Memory) {
        self.bios.sysmem().invalidate();
        memory.iop_hardware.dma.channels[9].chcr &= !START;
        memory.iop_hardware.dma.channels[10].chcr &= !START;
        let _ = memory
            .hardware
            .write(0x1000_f230, SIF_INITIALIZED | COMMAND_INITIALIZED);
        let _ = memory.hardware.sif_iop_write(1, 0);
    }
    fn arm_receiver(memory: &mut Memory) -> Result<(), HleError> {
        Bus::write32(memory, 0x1f80_1538, 0x4100_0300)?;
        Ok(())
    }
    fn free_replies(&self) -> usize {
        QUEUE_CAPACITY - self.replies.len()
    }
    fn queue(
        &mut self,
        memory: &Memory,
        destination: u32,
        bytes: Vec<u8>,
        interrupt: bool,
    ) -> Result<(), HleError> {
        let reply = self.prepare(
            memory,
            destination,
            DmaSource::Bytes(bytes),
            interrupt,
            None,
        )?;
        self.publish(vec![reply])
    }
    fn prepare(
        &self,
        memory: &Memory,
        destination: u32,
        source: DmaSource,
        interrupt: bool,
        complete_service: Option<usize>,
    ) -> Result<Outbound, HleError> {
        let size = source.size();
        if size == 0 || size > 32 * 1024 * 1024 {
            return Err(invalid(0, "invalid outbound transfer length"));
        }
        let destination = ee_destination(memory, destination, size)?;
        if let DmaSource::DiscRange { offset, length } = &source {
            let disc = self.disc.borrow();
            let disc = disc
                .as_ref()
                .ok_or_else(|| invalid(0, "disc transfer has no mounted source"))?;
            if offset
                .checked_add(u64::from(*length))
                .is_none_or(|end| end > u64::from(disc.volume_sectors()) * 2048)
            {
                return Err(invalid(
                    0,
                    "disc transfer range is outside the mounted volume",
                ));
            }
        }
        Ok(Outbound {
            destination,
            source,
            cursor: 0,
            interrupt,
            complete_service,
        })
    }
    fn publish(&mut self, replies: Vec<Outbound>) -> Result<(), HleError> {
        if replies.len() > self.free_replies() {
            return Err(HleError::Capacity("outbound queue full"));
        }
        let bytes = self
            .replies
            .iter()
            .chain(replies.iter())
            .try_fold(0usize, |sum, r| sum.checked_add(r.source.resident_bytes()))
            .filter(|&sum| sum <= MAX_PENDING_BYTES)
            .ok_or(HleError::Capacity("outbound resident bytes exceed 8 MiB"))?;
        let _ = bytes;
        self.replies.extend(replies);
        Ok(())
    }
    fn queue_command(&mut self, memory: &Memory, bytes: Vec<u8>) -> Result<(), HleError> {
        let destination = self
            .ee_buffer
            .ok_or_else(|| invalid(0, "EE command receive address is not initialized"))?;
        self.queue(memory, destination, bytes, true)
    }
    fn notify_rpc(&mut self, memory: &Memory) -> Result<(), HleError> {
        if !self.rpc_notification_sent {
            let mut packet = vec![0; 24];
            CommandHeader {
                packet_size: 24,
                data_size: 0,
                destination: 0,
                command: wire::CMD_SET_SREG,
                option: 0,
            }
            .encode_into(&mut packet)?;
            packet[16..20].copy_from_slice(&0u32.to_le_bytes());
            packet[20..24].copy_from_slice(&1u32.to_le_bytes());
            self.queue_command(memory, packet)?;
            self.rpc_notification_sent = true;
        }
        Ok(())
    }
    fn accept(&mut self, memory: &mut Memory, packet: &[u8]) -> Result<bool, HleError> {
        let header = CommandHeader::decode(packet)?;
        let command = header.command;
        match command {
            wire::CMD_CHANGE_SADDR | wire::CMD_INIT if header.option == 0 => {
                if header.packet_size < 20 {
                    return Err(invalid(command, "missing EE receive address"));
                }
                let address = word(packet, 16);
                ee_destination(memory, address, 128)?;
                if command == wire::CMD_INIT
                    && !self.rpc_notification_sent
                    && self.free_replies() == 0
                {
                    return Ok(false);
                }
                self.ee_buffer = Some(address);
                if command == wire::CMD_INIT {
                    self.command_initialized = true;
                    self.bios.set_system_status(0x100)?;
                    memory
                        .hardware
                        .sif_iop_write(2, COMMAND_INITIALIZED)
                        .map_err(|r| invalid(command, r))?;
                    self.rpc_initialized = true;
                    self.notify_rpc(memory)?;
                }
            }
            wire::CMD_INIT => {
                self.peer_rpc_initialized = true;
                self.bios.set_system_status(0x800)?;
            }
            wire::CMD_CHANGE_SADDR => {
                // opt is user-defined for CHANGE_SADDR, not an init mode.
                if header.packet_size < 20 {
                    return Err(invalid(command, "missing EE receive address"));
                }
                let address = word(packet, 16);
                ee_destination(memory, address, 128)?;
                self.ee_buffer = Some(address);
            }
            wire::CMD_SET_SREG => {
                if header.packet_size < 24 {
                    return Err(invalid(command, "missing SREG index/value"));
                }
                let index = word(packet, 16) as usize;
                if index >= 32 {
                    return Err(invalid(command, "SREG index outside 0..31"));
                }
                let value = word(packet, 20);
                memory.write_u32(mapped_iop(SREG_BUFFER + index as u32 * 4, 4)?, value)?;
                self.sregs[index] = value;
            }
            wire::CMD_RPC_BIND | wire::CMD_RPC_CALL | wire::CMD_RPC_RDATA => {
                let request = match command {
                    wire::CMD_RPC_BIND => Request::Bind(RpcBind::decode(packet)?),
                    wire::CMD_RPC_CALL => Request::Call(RpcCall::decode(packet)?),
                    _ => Request::Other(RpcOther::decode(packet)?),
                };
                if self.requests.len() == QUEUE_CAPACITY {
                    return Ok(false);
                }
                self.requests.push_back(request);
            }
            wire::CMD_RPC_END => self.bios.accept_rpc_end(memory, packet)?,
            wire::CMD_RESET => {
                self.prepare_reboot(packet)?;
            }
            _ => {} // An unregistered command is discarded by the SDK handler.
        }
        if matches!(command, wire::CMD_INIT | wire::CMD_CHANGE_SADDR)
            && let Some(address) = self.ee_buffer
        {
            let wake = self
                .bios
                .rpc_mut()
                .set_peer(address, self.rpc_initialized && self.peer_rpc_initialized)?;
            self.bios.wake_rpc_threads(wake)?;
        }
        self.commands_received = self.commands_received.wrapping_add(1);
        self.last_command = Some(command);
        Ok(true)
    }
    fn note_call(&mut self, sid: u32, function: u32) {
        self.last_call = Some((sid, function));
        if self.calls.len() == BIND_HISTORY {
            self.calls.pop_front();
        }
        self.calls.push_back((sid, function));
    }
    fn execute_request(&mut self, memory: &mut Memory, request: Request) -> Result<bool, HleError> {
        match request {
            Request::Bind(bind) => {
                let server = self.servers.iter().find(|s| s.sid == bind.server_id);
                let (address, buffer) = if let Some(server) = server {
                    (server.address, server.buffer)
                } else {
                    self.bios
                        .rpc()
                        .server(bind.server_id)
                        .map_or((0, 0), |s| (s.address, s.buffer))
                };
                if address == 0 {
                    self.bound_clients.remove(&bind.client);
                } else {
                    self.bound_clients.insert(bind.client, address);
                }
                let reply = wire::bind_end(&bind, address, buffer, 0);
                self.queue_command(memory, reply.to_vec())?;
                self.last_bind = Some(bind.server_id);
                if self.binds.len() == BIND_HISTORY {
                    self.binds.pop_front();
                }
                self.binds.push_back((bind.server_id, address != 0));
            }
            Request::Call(call) => {
                if self.bound_clients.get(&call.client) != Some(&call.server) {
                    return Err(invalid(
                        wire::CMD_RPC_CALL,
                        "RPC client has no matching bind in this IOP generation",
                    ));
                }
                let Some(index) = self.servers.iter().position(|s| s.address == call.server) else {
                    let server = self.bios.rpc().server_by_address(call.server).ok_or(
                        HleError::UnknownServer {
                            address: call.server,
                            client: call.client,
                            function: call.function,
                        },
                    )?;
                    // The physical EE extra-data transfer already reached the
                    // registered guest buffer. Dispatch only records this
                    // actual request and wakes the real queue's IOP thread.
                    if call.receive_size != 0 {
                        ee_destination(memory, call.receive_buffer, call.receive_size as usize)?;
                    }
                    if call.response_mode == 0 {
                        ee_destination(memory, call.header.pkt_addr, 64)?;
                    }
                    if matches!(
                        self.bios.accept_rpc_call(memory, &call)?,
                        crate::iop_rpc::Accept::Backpressure
                    ) {
                        return Ok(false);
                    }
                    self.calls_executed = self.calls_executed.wrapping_add(1);
                    self.note_call(server.sid, call.function);
                    return Ok(true);
                };
                let server = &self.servers[index];
                if call.send_size > server.capacity || call.receive_size > TX_CAPACITY as u32 {
                    return Err(HleError::CallTooLarge {
                        server: server.sid,
                        function: call.function,
                        send: call.send_size,
                        receive: call.receive_size,
                        capacity: server.capacity,
                    });
                }
                if call.receive_size != 0 {
                    ee_destination(memory, call.receive_buffer, call.receive_size as usize)?;
                }
                if call.response_mode == 0 {
                    ee_destination(memory, call.header.pkt_addr, 64)?;
                }
                let sid = server.sid;
                let address = server.address;
                let buffer = server.buffer;
                let maximum_extra = server.backend.max_extra_dma();
                let reply_buffer = address + 80;
                let metadata = [
                    (28, call.client),
                    (32, call.header.pkt_addr),
                    (36, call.function),
                    (40, call.receive_buffer),
                    (44, call.receive_size),
                    (48, call.response_mode),
                    (52, call.header.rec_id),
                ];
                for (offset, value) in metadata {
                    memory.write_u32(mapped_iop(address + offset, 4)?, value)?;
                }
                memory.write_u32(
                    mapped_iop(QUEUE_BASE + 4, 4)?,
                    self.pending_calls.len() as u32 + 1,
                )?;
                let outcome = self.servers[index].backend.begin(
                    ServiceCall {
                        function: call.function,
                        buffer,
                        size: call.send_size,
                        reply_buffer,
                    },
                    ServiceContext {
                        memory,
                        disc: &mut self.disc.borrow_mut(),
                        bios: &mut self.bios,
                    },
                )?;
                match outcome {
                    RpcOutcome::Ready(result) => {
                        self.complete_call(memory, index, call, maximum_extra, result)?
                    }
                    RpcOutcome::Pending => self.pending_calls.push_back(PendingCall {
                        server: index,
                        call,
                        maximum_extra,
                    }),
                }
                self.calls_executed = self.calls_executed.wrapping_add(1);
                self.note_call(sid, call.function);
            }
            Request::Other(other) => {
                if other.size as usize > TX_CAPACITY {
                    return Err(invalid(
                        wire::CMD_RPC_RDATA,
                        "remote copy exceeds bounded staging",
                    ));
                }
                if other.size != 0 {
                    ee_destination(memory, other.destination, other.size as usize)?;
                    let data = memory
                        .read(
                            mapped_iop(other.source, other.size as usize)?,
                            other.size as usize,
                        )?
                        .to_vec();
                    self.queue(memory, other.destination, data, false)?;
                }
                let mut end = wire::other_end(&other);
                let mut header = CommandHeader::decode(&end)?;
                header.data_size = other.size;
                header.destination = if other.size == 0 {
                    0
                } else {
                    other.destination
                };
                header.encode_into(&mut end)?;
                self.queue_command(memory, end.to_vec())?;
            }
        }
        Ok(true)
    }
    fn complete_call(
        &mut self,
        memory: &mut Memory,
        index: usize,
        call: RpcCall,
        maximum_extra: usize,
        result: Option<u32>,
    ) -> Result<(), HleError> {
        let extras = self.servers[index].backend.take_extra_dma();
        let commands = self.servers[index].backend.take_commands();
        if extras.len() + commands.len() > maximum_extra {
            return Err(invalid(
                wire::CMD_RPC_CALL,
                "backend exceeded its extra DMA reservation",
            ));
        }
        let mut outgoing = Vec::with_capacity(extras.len() + 2);
        for extra in extras {
            outgoing.push(self.prepare(memory, extra.destination, extra.source, false, None)?);
        }
        if !commands.is_empty() {
            let peer = self
                .ee_buffer
                .ok_or_else(|| invalid(0, "EE command receive address is not initialized"))?;
            for command in commands {
                outgoing.push(self.prepare(memory, peer, DmaSource::Bytes(command), true, None)?);
            }
        }
        let payload = if let Some(source) = result.filter(|_| call.receive_size != 0) {
            Some(
                memory
                    .read(
                        mapped_iop(source, call.receive_size as usize)?,
                        call.receive_size as usize,
                    )?
                    .to_vec(),
            )
        } else {
            None
        };
        let transferred = payload.as_ref().map_or(0, Vec::len) as u32;
        if let Some(payload) = payload {
            outgoing.push(self.prepare(
                memory,
                call.receive_buffer,
                DmaSource::Bytes(payload),
                false,
                None,
            )?);
        }
        if call.response_mode != 0 {
            let mut end = wire::call_end(&call);
            let mut header = CommandHeader::decode(&end)?;
            header.data_size = transferred;
            header.destination = if transferred == 0 {
                0
            } else {
                call.receive_buffer
            };
            header.encode_into(&mut end)?;
            let peer = self
                .ee_buffer
                .ok_or_else(|| invalid(0, "EE command receive address is not initialized"))?;
            outgoing.push(self.prepare(
                memory,
                peer,
                DmaSource::Bytes(end.to_vec()),
                true,
                Some(index),
            )?);
        } else {
            outgoing.push(self.prepare(
                memory,
                call.header.pkt_addr,
                DmaSource::Bytes(wire::completion(&call).to_vec()),
                false,
                Some(index),
            )?);
        }
        self.publish(outgoing)?;
        memory.write_u32(
            mapped_iop(QUEUE_BASE + 4, 4)?,
            self.pending_calls.len() as u32,
        )?;
        Ok(())
    }
    fn poll_calls(&mut self, memory: &mut Memory, budget: usize) -> Result<(), HleError> {
        let count = self.pending_calls.len().min(budget);
        for _ in 0..count {
            let pending = *self.pending_calls.front().unwrap();
            if self.free_replies() < pending.maximum_extra + 2 {
                break;
            }
            let outcome = self.servers[pending.server].backend.poll(ServiceContext {
                memory,
                disc: &mut self.disc.borrow_mut(),
                bios: &mut self.bios,
            })?;
            self.pending_calls.pop_front();
            match outcome {
                RpcOutcome::Pending => self.pending_calls.push_back(pending),
                RpcOutcome::Ready(result) => self.complete_call(
                    memory,
                    pending.server,
                    pending.call,
                    pending.maximum_extra,
                    result,
                )?,
            }
        }
        Ok(())
    }
    fn start_reply(&mut self, memory: &mut Memory) -> Result<bool, HleError> {
        if self.tx_active
            || self.bios.sif_dma().owns_channel()
            || self.bios.sif_dma().callbacks_pending()
            || memory.iop_hardware.dma.channels[9].chcr & START != 0
        {
            return Ok(false);
        }
        let Some(reply) = self.replies.front() else {
            return Ok(false);
        };
        let remaining = reply.source.size() - reply.cursor;
        let count = remaining.min(TX_CAPACITY);
        let last = count == remaining;
        let bytes = match &reply.source {
            DmaSource::Bytes(bytes) => bytes[reply.cursor..reply.cursor + count].to_vec(),
            DmaSource::DiscRange { offset, .. } => {
                let mut disc = self.disc.borrow_mut();
                let disc = disc
                    .as_mut()
                    .ok_or_else(|| invalid(0, "disc stream lost its source"))?;
                let mut data = vec![0; count];
                let mut position = *offset + reply.cursor as u64;
                let mut written = 0;
                while written < count {
                    let lba = u32::try_from(position / 2048)
                        .map_err(|_| invalid(0, "disc stream LBA overflows"))?;
                    let offset = (position % 2048) as usize;
                    let n = (2048 - offset).min(count - written);
                    let mut sector = [0; 2048];
                    disc.read_sector(lba, &mut sector)?;
                    data[written..written + n].copy_from_slice(&sector[offset..offset + n]);
                    written += n;
                    position += n as u64;
                }
                data
            }
        };
        let destination = reply.destination + reply.cursor as u32;
        let interrupt = last && reply.interrupt;
        let completion = if last { reply.complete_service } else { None };
        let words = bytes.len().div_ceil(4) as u32;
        let qwc = words.div_ceil(4);
        memory.load(
            mapped_iop(TX_DATA, words as usize * 4)?,
            &vec![0; words as usize * 4],
        )?;
        memory.load(mapped_iop(TX_DATA, bytes.len())?, &bytes)?;
        let tags = [
            TX_DATA | 0x8000_0000,
            words,
            0x1000_0000 | qwc | (u32::from(interrupt) << 31),
            destination,
            0,
            0,
        ];
        for (index, value) in tags.into_iter().enumerate() {
            memory.write_u32(mapped_iop(TX_TAG + index as u32 * 4, 4)?, value)?;
        }
        Bus::write32(memory, 0x1f80_152c, TX_TAG)?;
        Bus::write32(memory, 0x1f80_1528, 0x0100_0701)?;
        if last {
            self.replies.pop_front();
        } else {
            self.replies.front_mut().unwrap().cursor += count;
        }
        self.tx_active = true;
        self.tx_completion = completion;
        self.tx_retained = !last;
        self.tx_end = TX_DATA + words * 4;
        self.transfers_started = self.transfers_started.wrapping_add(1);
        Ok(true)
    }
    /// Bounded native work after real device transfers. Only a completed IOP
    /// receive IRQ can dispatch the command buffer; nonzero psize alone cannot.
    fn old_transport_live(&self) -> bool {
        self.reboot
            .is_none_or(|r| matches!(r.phase, RebootPhase::TerminateEi | RebootPhase::TerminateDi))
    }

    // A runnable BIOS thread still gets every IOP clock. Between those
    // clocks only transport work or a receive/transmit IRQ needs a pump.
    pub(crate) fn transport_idle(&self, memory: &Memory) -> bool {
        self.reboot.is_none()
            && !self.tx_active
            && self.guest_sources.is_empty()
            && self.requests.is_empty()
            && self.pending_calls.is_empty()
            && self.replies.is_empty()
            && !self.bios.sif_dma().owns_channel()
            && !self.bios.sif_dma().has_pending()
            && !self.bios.rpc().polling_clients()
            && self.bios.rpc().outbound_pending() == 0
            && memory.iop_hardware.dma.read(DICR2).unwrap_or(0) & (RX_EVENT | TX_EVENT) == 0
    }

    pub fn pump(&mut self, memory: &mut Memory, budget: usize) -> Result<(), HleError> {
        if !self.old_transport_live() || self.transport_idle(memory) {
            return Ok(());
        }
        // Observe a native source completion before RPC may reuse channel 9
        // or acknowledge its transport IRQ. STR alone is not an owner token.
        self.bios.observe_sif_dma(memory)?;
        // Guest response/client packets use the same live-source broker as
        // guest SIFMAN imports. A source token retires only after that broker
        // proved the final hardware MADR/TADR/remaining state.
        let active = self.guest_sources.len();
        for _ in 0..active {
            let (token, id) = self.guest_sources.pop_front().unwrap();
            if self.bios.sif_dma().dma_stat(id) < 0 {
                let wake = self.bios.rpc_mut().source_complete(token)?;
                self.bios.wake_rpc_threads(wake)?;
            } else {
                self.guest_sources.push_back((token, id));
            }
        }
        // NOWAIT calls without an end callback receive a raw packet write,
        // not CMD_RPC_END. Poll only the actual IOP RAM completion fields.
        let wake = self.bios.rpc_mut().poll_clients(memory)?;
        self.bios.wake_rpc_threads(wake)?;
        if self.tx_active && memory.iop_hardware.dma.channels[9].chcr & START == 0 {
            let channel = memory.iop_hardware.dma.channels[9];
            if channel.madr != self.tx_end
                || channel.tadr != TX_TAG + 16
                || memory.iop_hardware.dma.remaining(9) != 0
            {
                return Err(invalid(
                    0,
                    "IOP reply DMA stopped before accepting its complete source",
                ));
            }
            self.tx_active = false;
            self.tx_retained = false;
            self.transfers_completed = self.transfers_completed.wrapping_add(1);
            if let Some(index) = self.tx_completion.take() {
                self.servers[index].backend.transfer_complete();
            }
        }
        if Bus::irq_pending(memory) {
            let flags = Bus::read32(memory, DICR2)?;
            // A real SIFMAN callback still needs the asserted physical DMA9
            // interrupt. Its BIOS IRQ context, including RFE, owns that ACK.
            let mut ack = if self.bios.sif_dma().callbacks_pending() {
                0
            } else {
                flags & TX_EVENT
            };
            if flags & RX_EVENT != 0 {
                if memory.iop_hardware.dma.remaining(10) != 0 {
                    return Err(invalid(0, "command IRQ overlaps an incomplete receive tag"));
                }
                let marker = memory.read_u8(mapped_iop(COMMAND_BUFFER, 1)?)?;
                let received = if marker == 0 {
                    4
                } else {
                    let end = memory.iop_hardware.dma.channels[10].madr & 0x001f_ffff;
                    end.checked_sub(COMMAND_BUFFER)
                        .filter(|&size| size <= 128)
                        .ok_or_else(|| {
                            invalid(
                                0,
                                "command IRQ did not complete a transfer into the command buffer",
                            )
                        })? as usize
                };
                let packet = memory
                    .read(mapped_iop(COMMAND_BUFFER, received)?, received)?
                    .to_vec();
                if marker == 0 || self.accept(memory, &packet)? {
                    let marker = word(&packet, 0) & !255;
                    memory.write_u32(mapped_iop(COMMAND_BUFFER, 4)?, marker)?;
                    if self.old_transport_live() {
                        Self::arm_receiver(memory)?;
                    }
                    ack |= RX_EVENT;
                }
            }
            if ack != 0 {
                let controls = flags & 0x00ff_ffff;
                Bus::write32(memory, DICR2, controls | ack)?;
                Bus::write32(memory, 0x1f80_1070, !(1 << 3))?;
            }
        }
        if !self.old_transport_live() {
            return Ok(());
        }
        if self.rpc_initialized && self.peer_rpc_initialized {
            self.poll_calls(memory, budget)?;
            for _ in 0..budget {
                // One active job per server. Independent servers can progress
                // while LOADFILE is waiting for actual module instructions.
                let Some(position) = self.requests.iter().position(|request| match request {
                    Request::Call(call) => {
                        !self
                            .pending_calls
                            .iter()
                            .any(|p| self.servers[p.server].address == call.server)
                            && !self.bios.rpc().server_busy(call.server)
                    }
                    _ => true,
                }) else {
                    break;
                };
                let request = self.requests[position];
                let required = match request {
                    Request::Bind(_) => 1,
                    Request::Other(_) => 2,
                    Request::Call(call) => {
                        if let Some(server) = self.servers.iter().find(|s| s.address == call.server)
                        {
                            server
                                .backend
                                .max_extra_dma()
                                .checked_add(2)
                                .filter(|&n| n <= QUEUE_CAPACITY)
                                .ok_or(HleError::Capacity(
                                    "service needs more outbound descriptors than the queue supports",
                                ))?
                        } else if self.bios.rpc().server_by_address(call.server).is_some() {
                            0 // Guest replies reserve their actual RPC pool and broker slots.
                        } else {
                            return Err(HleError::UnknownServer {
                                address: call.server,
                                client: call.client,
                                function: call.function,
                            });
                        }
                    }
                };
                if self.free_replies() < required {
                    break;
                }
                if !self.execute_request(memory, request)? {
                    break;
                }
                self.requests.remove(position);
            }
        }
        for _ in 0..budget {
            let Some(outbound) = self.bios.rpc().peek_outbound() else {
                break;
            };
            let id = self
                .bios
                .enqueue_sif_dma(&outbound.descriptors[..outbound.count])?;
            if id == 0 {
                break;
            }
            self.bios.rpc_mut().submitted(outbound.token, id)?;
            self.guest_sources.push_back((outbound.token, id));
        }
        if self.bios.sif_dma().callbacks_pending() {
            return Ok(());
        }
        // Alternate at physical source-chain boundaries when both owners have
        // work. A native batch and an RPC chunk each retain their live source
        // and completion accounting until the hardware accepts all words.
        if self.prefer_native_dma && self.bios.start_sif_dma(memory, self.tx_active)? {
            self.prefer_native_dma = false;
        }
        if self.start_reply(memory)? {
            self.prefer_native_dma = true;
        }
        if self.bios.start_sif_dma(memory, self.tx_active)? {
            self.prefer_native_dma = false;
        }
        Ok(())
    }
}
