//! Stateful HAL shutdown registrations, without host or guest callback execution.
//!
//! Layout and callback ABI: nxdk's CC0 `lib/xboxkrnl/xboxkrnl.h`,
//! <https://github.com/XboxDev/nxdk/blob/f8c52e4be65bab7d6e10455db8d86d69d232bbe3/lib/xboxkrnl/xboxkrnl.h#L1431-L1445>.
//! Higher signed priorities run first; equal priorities retain registration
//! order, matching Cxbx-Reloaded's `HalRegisterShutdownNotification` list walk.
//! <https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/585c49a50af1255ab155099e06f24505f9c5a800/src/core/kernel/exports/EmuKrnlHal.cpp#L379-L430>.
//!
//! Registration only updates state and intrusive guest LIST_ENTRY links. A
//! later shutdown implementation must execute each returned routine as real
//! guest code using NTAPI void routine(registration), not manufacture success.

use crate::memory::{Memory, MemoryError};

pub const REGISTRATION_SIZE: u32 = 16;
const LIST_OFFSET: u32 = 8;
const MAX_REGISTRATIONS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShutdownNotification {
    pub registration: u32,
    pub routine: u32,
    pub priority: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum NotificationError {
    Memory(MemoryError),
    Invalid(&'static str),
    AlreadyRegistered(u32),
    CorruptList(u32),
    LimitExceeded,
}

impl From<MemoryError> for NotificationError {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

impl std::fmt::Display for NotificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "shutdown notification guest memory: {error}"),
            Self::Invalid(reason) => write!(f, "invalid shutdown registration: {reason}"),
            Self::AlreadyRegistered(address) => {
                write!(
                    f,
                    "shutdown notification {address:#010x} is already registered"
                )
            }
            Self::CorruptList(address) => {
                write!(f, "corrupt shutdown notification list at {address:#010x}")
            }
            Self::LimitExceeded => f.write_str("shutdown notification limit exceeded"),
        }
    }
}

impl std::error::Error for NotificationError {}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Node {
    address: u32,
    physical: [u32; REGISTRATION_SIZE as usize],
}

fn span<const N: usize>(memory: &Memory, address: u32) -> Result<[u32; N], NotificationError> {
    if address == 0 || address & 3 != 0 || address.checked_add(N as u32).is_none() {
        return Err(NotificationError::Invalid(
            "null, unaligned or overflowing object",
        ));
    }
    memory.read_bytes(address, &mut [0; N])?;
    let mut physical = [0; N];
    for (index, at) in physical.iter_mut().enumerate() {
        *at = memory.physical_address(address + index as u32)?;
    }
    Ok(physical)
}

/// Read a complete registration object without executing or validating its
/// callback target. The routine pointer is dereferenced only at shutdown.
pub fn inspect(memory: &Memory, address: u32) -> Result<ShutdownNotification, NotificationError> {
    span::<16>(memory, address)?;
    Ok(ShutdownNotification {
        registration: address,
        routine: memory.read32(address)?,
        priority: memory.read32(address + 4)? as i32,
    })
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ShutdownNotifications {
    head: u32,
    head_physical: [u32; 8],
    nodes: Vec<Node>,
}

impl ShutdownNotifications {
    /// Initialize a private kernel-owned, already-mapped 8-byte LIST_ENTRY.
    /// The caller owns this storage; it must not be a live registration node.
    pub fn new(memory: &mut Memory, head: u32) -> Result<Self, NotificationError> {
        let head_physical = span::<8>(memory, head)?;
        memory.check_write(head, 8)?;
        memory.write32(head, head)?;
        memory.write32(head + 4, head)?;
        Ok(Self {
            head,
            head_physical,
            nodes: Vec::new(),
        })
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn entry(&self, index: usize) -> u32 {
        self.nodes
            .get(index)
            .map_or(self.head, |node| node.address + LIST_OFFSET)
    }

    fn validate(&self, memory: &Memory) -> Result<(), NotificationError> {
        if span::<8>(memory, self.head)? != self.head_physical
            || memory.read32(self.head)? != self.entry(0)
            || memory.read32(self.head + 4)?
                != self
                    .nodes
                    .last()
                    .map_or(self.head, |node| node.address + LIST_OFFSET)
        {
            return Err(NotificationError::CorruptList(self.head));
        }
        for (index, node) in self.nodes.iter().enumerate() {
            let previous = if index == 0 {
                self.head
            } else {
                self.entry(index - 1)
            };
            if span::<16>(memory, node.address)? != node.physical
                || memory.read32(node.address + 8)? != self.entry(index + 1)
                || memory.read32(node.address + 12)? != previous
            {
                return Err(NotificationError::CorruptList(node.address + LIST_OFFSET));
            }
        }
        Ok(())
    }

    fn publish(&self, memory: &mut Memory, nodes: &[Node]) -> Result<(), NotificationError> {
        // All old nodes, the head, and any newly added node have been preflighted
        // in full. These writes cannot encounter an unmapped/device boundary.
        memory.check_write(self.head, 8)?;
        for node in nodes {
            memory.check_write(node.address + LIST_OFFSET, 8)?;
        }
        let entry = |index: usize| {
            nodes
                .get(index)
                .map_or(self.head, |node| node.address + LIST_OFFSET)
        };
        memory.write32(self.head, entry(0))?;
        memory.write32(
            self.head + 4,
            nodes
                .last()
                .map_or(self.head, |node| node.address + LIST_OFFSET),
        )?;
        for (index, node) in nodes.iter().enumerate() {
            memory.write32(node.address + 8, entry(index + 1))?;
            memory.write32(
                node.address + 12,
                if index == 0 {
                    self.head
                } else {
                    entry(index - 1)
                },
            )?;
        }
        Ok(())
    }

    /// Implements registration state only. Callback pointers are stored, never
    /// dereferenced or executed here. Unregistering an absent valid object is
    /// a no-op, as the kernel's list search would be. Re-registering a linked
    /// node is rejected explicitly instead of silently corrupting its links.
    pub fn set_registered(
        &mut self,
        memory: &mut Memory,
        registration: u32,
        register: bool,
    ) -> Result<(), NotificationError> {
        self.validate(memory)?;
        let physical = span::<16>(memory, registration)?;
        let existing = self
            .nodes
            .iter()
            .position(|node| node.physical[0] == physical[0]);
        let mut nodes = self.nodes.clone();
        if register {
            if existing.is_some() {
                return Err(NotificationError::AlreadyRegistered(registration));
            }
            if self.nodes.len() == MAX_REGISTRATIONS {
                return Err(NotificationError::LimitExceeded);
            }
            if physical.iter().any(|at| {
                self.head_physical.contains(at)
                    || self.nodes.iter().any(|node| node.physical.contains(at))
            }) {
                return Err(NotificationError::Invalid(
                    "overlapping registration objects",
                ));
            }
            let notification = inspect(memory, registration)?;
            let mut index = self.nodes.len();
            for (at, node) in self.nodes.iter().enumerate() {
                if notification.priority > inspect(memory, node.address)?.priority {
                    index = at;
                    break;
                }
            }
            nodes.insert(
                index,
                Node {
                    address: registration,
                    physical,
                },
            );
        } else if let Some(index) = existing {
            nodes.remove(index);
        } else {
            return Ok(());
        }
        self.publish(memory, &nodes)?;
        self.nodes = nodes;
        Ok(())
    }

    /// Ordered inspection of current guest callback fields, without execution.
    pub fn pending(&self, memory: &Memory) -> Result<Vec<ShutdownNotification>, NotificationError> {
        self.validate(memory)?;
        self.nodes
            .iter()
            .map(|node| inspect(memory, node.address))
            .collect()
    }

    /// Consume one registration only when a real shutdown is being serviced.
    /// The caller must enter `routine(registration)` on the emulated CPU and
    /// handle its return before requesting another callback. This method alone
    /// does not deliver a notification or claim that guest code has run.
    pub fn take_next_for_shutdown(
        &mut self,
        memory: &mut Memory,
    ) -> Result<Option<ShutdownNotification>, NotificationError> {
        self.validate(memory)?;
        let Some(node) = self.nodes.first() else {
            return Ok(None);
        };
        let notification = inspect(memory, node.address)?;
        self.set_registered(memory, node.address, false)?;
        Ok(Some(notification))
    }
}
