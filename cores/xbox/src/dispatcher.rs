//! Guest DPC, timer and event initialization and the state rules of the
//! dispatcher objects a thread can wait on. Layout: nxdk's CC0 xboxkrnl.h;
//! object type numbers: Cxbx-Reloaded common/types.h (KOBJECTS).
//! This module does not advance time, queue a DPC, block a thread or run a
//! callback; the kernel keeps the waiting threads.

use crate::memory::{Memory, MemoryError};

pub const DPC_SIZE: usize = 28;
pub const TIMER_SIZE: usize = 40;
pub const EVENT_SIZE: usize = 16;

/// DISPATCHER_HEADER.Type of the objects a wait accepts.
pub const NOTIFICATION_EVENT: u8 = 0;
pub const SYNCHRONIZATION_EVENT: u8 = 1;
pub const THREAD_OBJECT: u8 = 6;
pub const NOTIFICATION_TIMER: u8 = 8;
pub const SYNCHRONIZATION_TIMER: u8 = 9;

#[derive(Debug, PartialEq, Eq)]
pub enum DispatcherError {
    Memory(MemoryError),
    Invalid(&'static str),
    /// A wait on an object type whose rules are not implemented (mutants,
    /// semaphores, queues) or that is no dispatcher object at all.
    UnsupportedWait {
        address: u32,
        kind: u8,
    },
}

impl From<MemoryError> for DispatcherError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

impl std::fmt::Display for DispatcherError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "dispatcher object memory: {error}"),
            Self::Invalid(reason) => write!(f, "invalid dispatcher object: {reason}"),
            Self::UnsupportedWait { address, kind } => {
                write!(
                    f,
                    "wait on object {address:#010x} of type {kind} is not implemented"
                )
            }
        }
    }
}

impl std::error::Error for DispatcherError {}

fn object<const N: usize>(memory: &Memory, address: u32) -> Result<[u8; N], DispatcherError> {
    if address == 0 {
        return Err(DispatcherError::Invalid("null object pointer"));
    }
    let mut bytes = [0; N];
    // Bulk reads reject device ranges and preflight every page. Build the
    // replacement locally, then commit in one checked guest-memory write.
    memory.read_bytes(address, &mut bytes)?;
    Ok(bytes)
}

fn put32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// KeInitializeDpc: only fields defined by initialization are changed.
/// The routine is a guest address; it is never called on the host.
pub fn initialize_dpc(
    memory: &mut Memory,
    address: u32,
    routine: u32,
    context: u32,
) -> Result<(), DispatcherError> {
    let mut bytes = object::<DPC_SIZE>(memory, address)?;
    bytes[..2].copy_from_slice(&0x13_u16.to_le_bytes());
    bytes[2] = 0; // Inserted = FALSE; padding and unqueued links untouched.
    put32(&mut bytes, 12, routine);
    put32(&mut bytes, 16, context);
    memory.write_bytes(address, &bytes)?;
    Ok(())
}

/// KeInitializeTimerEx: type 0 is notification, type 1 synchronization.
/// The initialized timer is unsignaled and absent from the timer queue.
pub fn initialize_timer(
    memory: &mut Memory,
    address: u32,
    timer_type: u32,
) -> Result<(), DispatcherError> {
    if timer_type > 1 {
        return Err(DispatcherError::Invalid("unknown timer type"));
    }
    let mut bytes = object::<TIMER_SIZE>(memory, address)?;
    let wait_head = address
        .checked_add(8)
        .ok_or(DispatcherError::Invalid("wait-list address overflow"))?;
    bytes[0] = 8 + timer_type as u8;
    bytes[2] = (TIMER_SIZE / 4) as u8;
    bytes[3] = 0;
    put32(&mut bytes, 4, 0);
    put32(&mut bytes, 8, wait_head);
    put32(&mut bytes, 12, wait_head);
    bytes[16..32].fill(0); // DueTime and uninserted TimerListEntry.
    put32(&mut bytes, 36, 0); // Period; Dpc is assigned by KeSetTimer[Ex].
    memory.write_bytes(address, &bytes)?;
    Ok(())
}

/// KeInitializeEvent / NtCreateEvent: type 0 is notification, type 1
/// synchronization; the wait list starts empty.
pub fn initialize_event(
    memory: &mut Memory,
    address: u32,
    event_type: u32,
    signaled: bool,
) -> Result<(), DispatcherError> {
    if event_type > 1 {
        return Err(DispatcherError::Invalid("unknown event type"));
    }
    let mut bytes = object::<EVENT_SIZE>(memory, address)?;
    let wait_head = address
        .checked_add(8)
        .ok_or(DispatcherError::Invalid("wait-list address overflow"))?;
    bytes[0] = event_type as u8;
    bytes[1] = 0;
    bytes[2] = (EVENT_SIZE / 4) as u8;
    bytes[3] = 0;
    put32(&mut bytes, 4, u32::from(signaled));
    put32(&mut bytes, 8, wait_head);
    put32(&mut bytes, 12, wait_head);
    memory.write_bytes(address, &bytes)?;
    Ok(())
}

/// The object's type, checked to be one a wait accepts.
pub fn waitable(memory: &Memory, address: u32) -> Result<u8, DispatcherError> {
    let header = object::<4>(memory, address)?;
    match header[0] {
        NOTIFICATION_EVENT
        | SYNCHRONIZATION_EVENT
        | THREAD_OBJECT
        | NOTIFICATION_TIMER
        | SYNCHRONIZATION_TIMER => Ok(header[0]),
        kind => Err(DispatcherError::UnsupportedWait { address, kind }),
    }
}

fn signal_state(memory: &Memory, address: u32) -> Result<i32, DispatcherError> {
    if address == 0 {
        return Err(DispatcherError::Invalid("null object pointer"));
    }
    Ok(memory.read32(address + 4)? as i32)
}

/// Whether a wait on the object would be satisfied now.
pub fn signaled(memory: &Memory, address: u32) -> Result<bool, DispatcherError> {
    waitable(memory, address)?;
    Ok(signal_state(memory, address)? > 0)
}

/// A satisfied wait takes the object: synchronization events and timers
/// reset; notification objects and terminated threads stay signaled.
pub fn acquire(memory: &mut Memory, address: u32) -> Result<(), DispatcherError> {
    if matches!(
        waitable(memory, address)?,
        SYNCHRONIZATION_EVENT | SYNCHRONIZATION_TIMER
    ) {
        memory.write32(address + 4, 0)?;
    }
    Ok(())
}

/// KeSetEvent / NtSetEvent: signals the event and returns its previous
/// state. Waking waiters is the kernel's part.
pub fn set_event(memory: &mut Memory, address: u32) -> Result<u32, DispatcherError> {
    if !matches!(
        waitable(memory, address)?,
        NOTIFICATION_EVENT | SYNCHRONIZATION_EVENT
    ) {
        return Err(DispatcherError::Invalid(
            "KeSetEvent on an object that is no event",
        ));
    }
    let previous = signal_state(memory, address)?;
    memory.write32(address + 4, 1)?;
    Ok(previous as u32)
}
