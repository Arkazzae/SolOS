//! Native Vblank 1.1 service, driven only by real, serviced IOP IRQ0/IRQ11.
//!
//! Independent implementation of PS2SDK's event and ordered callback ABI:
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/vblank/src/vblank.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/vblank/include/vblank.h>
//! This module does not advance clocks, latch IRQs, execute guest code, or RFE.
//! The BIOS enters the real parent interrupt and executes each Invoke action;
//! only an actual guest return may be passed to `returned`. The outer Intrman
//! source always finishes with result 1, independently of child return values.

use crate::iop_kernel::{CallOutcome, EA_MULTI, EventId, KE_ILLEGAL_CONTEXT, Kernel, WEF_OR};
use std::{
    fmt,
    sync::atomic::{AtomicU64, Ordering},
};

pub const VERSION: u16 = 0x0101;
pub const ORDINALS: &[u16] = &[4, 5, 6, 7, 8, 9];
pub const TOTAL_SLOTS: usize = 16;
pub const GUEST_SLOTS: usize = 14;
pub const BASE_PRIORITY: i32 = 128;
pub const SYSTEM_FIRST_START: u32 = 0x200;
pub type Token = u64;
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Edge {
    Start,
    End,
}
impl Edge {
    pub fn from_startend(value: i32) -> Self {
        if value == 0 { Self::Start } else { Self::End }
    }
    fn index(self) -> usize {
        match self {
            Self::Start => 0,
            Self::End => 1,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitKind {
    StartPulse,
    EndPulse,
    BlankLevel,
    NonblankLevel,
}
impl WaitKind {
    fn bit(self) -> u32 {
        match self {
            Self::StartPulse => 1,
            Self::EndPulse => 4,
            Self::BlankLevel => 2,
            Self::NonblankLevel => 8,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Guest {
    pub pc: u32,
    pub gp: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Invoke {
        token: Token,
        pc: u32,
        gp: u32,
        a0: u32,
    },
    Complete,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    IllegalContext,
    NoMemory,
    AlreadyRegistered,
    NotRegistered,
    InvalidHandler(u32),
    Busy,
    StaleToken,
    TokenExhausted,
    Kernel(i32),
}
impl Error {
    pub fn code(self) -> i32 {
        match self {
            Self::IllegalContext => -100,
            Self::NoMemory => -400,
            Self::AlreadyRegistered => -104,
            Self::NotRegistered => -105,
            Self::InvalidHandler(_) => -402,
            Self::Kernel(code) => code,
            _ => -1,
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IOP Vblank {self:?}")
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
enum Handler {
    Builtin,
    Guest { guest: Guest, arg: u32 },
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Entry {
    edge: Edge,
    priority: i32,
    order: u64,
    handler: Handler,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Chain {
    edge: Edge,
    plan: Vec<usize>,
    cursor: usize,
    waiting: Option<(Token, usize)>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub event_id: EventId,
    pub start_handlers: usize,
    pub end_handlers: usize,
    pub free_guest_slots: usize,
    /// Counts serviced interrupts, not physical video edges while masked.
    pub serviced_starts: u64,
    pub serviced_ends: u64,
    pub active: Option<Edge>,
    pub callback_token: Option<Token>,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Vblank {
    event: EventId,
    slots: [Option<Entry>; TOTAL_SLOTS],
    lists: [Vec<usize>; 2],
    next_order: u64,
    starts: u64,
    ends: u64,
    active: Option<Chain>,
}

impl Vblank {
    pub fn new(kernel: &mut Kernel) -> Result<Self, Error> {
        let event = kernel.create_event(EA_MULTI, 0, 0).map_err(Error::Kernel)?;
        let mut slots = [None; TOTAL_SLOTS];
        slots[0] = Some(Entry {
            edge: Edge::Start,
            priority: BASE_PRIORITY,
            order: 0,
            handler: Handler::Builtin,
        });
        slots[1] = Some(Entry {
            edge: Edge::End,
            priority: BASE_PRIORITY,
            order: 1,
            handler: Handler::Builtin,
        });
        Ok(Self {
            event,
            slots,
            lists: [vec![0], vec![1]],
            next_order: 2,
            starts: 0,
            ends: 0,
            active: None,
        })
    }
    /// Host adapter only; this does not expose GetVblankInternalData ordinal3.
    pub fn event_id(&self) -> EventId {
        self.event
    }
    pub fn snapshot(&self) -> Snapshot {
        let count = |edge: Edge| {
            self.lists[edge.index()]
                .iter()
                .filter(|&&i| matches!(self.slots[i].unwrap().handler, Handler::Guest { .. }))
                .count()
        };
        Snapshot {
            event_id: self.event,
            start_handlers: count(Edge::Start),
            end_handlers: count(Edge::End),
            free_guest_slots: self.slots.iter().filter(|e| e.is_none()).count(),
            serviced_starts: self.starts,
            serviced_ends: self.ends,
            active: self.active.as_ref().map(|c| c.edge),
            callback_token: self.active.as_ref().and_then(|c| c.waiting.map(|w| w.0)),
        }
    }
    /// Apply these bits to the BIOS's genuine SystemStatus event after actual
    /// IRQ entry and BEFORE begin_irq: native priority128 may grant waiters.
    /// The SDK's status event is returned by thbase ordinal41.
    pub fn system_status_before(&self, edge: Edge) -> u32 {
        if edge == Edge::Start && self.starts == 0 && self.active.is_none() {
            SYSTEM_FIRST_START
        } else {
            0
        }
    }
    pub fn register(
        &mut self,
        startend: i32,
        priority: i32,
        guest: Guest,
        arg: u32,
        in_irq: bool,
    ) -> Result<(), Error> {
        if in_irq || self.active.is_some() {
            return Err(Error::IllegalContext);
        }
        // SDK precedence matters: full is checked before duplicate identity.
        let slot = self
            .slots
            .iter()
            .position(Option::is_none)
            .ok_or(Error::NoMemory)?;
        let edge = Edge::from_startend(startend);
        if self.lists[edge.index()].iter().any(|&i|matches!(self.slots[i].unwrap().handler,Handler::Guest{guest:g,..}if g.pc==guest.pc)){return Err(Error::AlreadyRegistered);}
        // The same explicit callback-entry profile as our native Intrman.
        // GP and userdata are opaque values here, never dereferenced by Rust.
        if guest.pc == 0 || guest.pc & 3 != 0 {
            return Err(Error::InvalidHandler(guest.pc));
        }
        let order = self.next_order;
        let next = self
            .next_order
            .checked_add(1)
            .ok_or(Error::TokenExhausted)?;
        self.slots[slot] = Some(Entry {
            edge,
            priority,
            order,
            handler: Handler::Guest { guest, arg },
        });
        self.next_order = next;
        self.lists[edge.index()].push(slot);
        self.lists[edge.index()].sort_by_key(|&i| {
            let e = self.slots[i].unwrap();
            (e.priority, e.order)
        });
        Ok(())
    }
    pub fn release(&mut self, startend: i32, pc: u32, in_irq: bool) -> Result<(), Error> {
        if in_irq || self.active.is_some() {
            return Err(Error::IllegalContext);
        }
        let edge = Edge::from_startend(startend);
        let slot=self.lists[edge.index()].iter().copied().find(|&i|matches!(self.slots[i].unwrap().handler,Handler::Guest{guest,..}if guest.pc==pc)).ok_or(Error::NotRegistered)?;
        self.remove(slot);
        Ok(())
    }
    fn remove(&mut self, slot: usize) {
        let edge = self.slots[slot].unwrap().edge;
        self.lists[edge.index()].retain(|&i| i != slot);
        self.slots[slot] = None;
    }
    /// IRQ context checks for other parent sources belong to the BIOS. An
    /// active Vblank chain itself also rejects a blocking wait defensively.
    pub fn wait(&self, kind: WaitKind, kernel: &mut Kernel) -> CallOutcome {
        if self.active.is_some() {
            return CallOutcome::Completed(KE_ILLEGAL_CONTEXT);
        }
        kernel.wait_event(self.event, kind.bit(), WEF_OR)
    }
    /// Called once per matching real Intrman invocation, not directly for every
    /// physical edge. I_STAT coalescing and IRQ masking belong to hardware.
    pub fn begin_irq(&mut self, edge: Edge, kernel: &mut Kernel) -> Result<Action, Error> {
        if self.active.is_some() {
            return Err(Error::Busy);
        }
        match edge {
            Edge::Start => self.starts = self.starts.saturating_add(1),
            Edge::End => self.ends = self.ends.saturating_add(1),
        }
        self.active = Some(Chain {
            edge,
            plan: self.lists[edge.index()].clone(),
            cursor: 0,
            waiting: None,
        });
        self.advance(kernel)
    }
    pub fn returned(
        &mut self,
        token: Token,
        actual_v0: i32,
        kernel: &mut Kernel,
    ) -> Result<Action, Error> {
        let waiting = self
            .active
            .as_ref()
            .and_then(|c| c.waiting)
            .filter(|w| w.0 == token)
            .ok_or(Error::StaleToken)?;
        self.active.as_mut().unwrap().waiting = None;
        if actual_v0 == 0 {
            self.remove(waiting.1);
        }
        self.advance(kernel)
    }
    fn advance(&mut self, kernel: &mut Kernel) -> Result<Action, Error> {
        loop {
            let chain = self.active.as_mut().ok_or(Error::StaleToken)?;
            if chain.waiting.is_some() {
                return Err(Error::Busy);
            }
            let Some(&slot) = chain.plan.get(chain.cursor) else {
                self.active = None;
                return Ok(Action::Complete);
            };
            let entry = self.slots[slot].ok_or(Error::StaleToken)?;
            match entry.handler {
                Handler::Builtin => {
                    let (pulse, level, clear) = match entry.edge {
                        Edge::Start => (1, 2, !9),
                        Edge::End => (4, 8, !6),
                    };
                    kernel.set_event(self.event, pulse).map_err(Error::Kernel)?;
                    kernel.set_event(self.event, level).map_err(Error::Kernel)?;
                    kernel
                        .clear_event(self.event, clear)
                        .map_err(Error::Kernel)?;
                    chain.cursor += 1;
                }
                Handler::Guest { guest, arg } => {
                    // Tokens are host-only capabilities. A process-wide
                    // sequence prevents an old VM/reboot's return token from
                    // completing a new VM's otherwise identical callback.
                    let token = NEXT_TOKEN
                        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                        .map_err(|_| Error::TokenExhausted)?;
                    chain.cursor += 1;
                    chain.waiting = Some((token, slot));
                    return Ok(Action::Invoke {
                        token,
                        pc: guest.pc,
                        gp: guest.gp,
                        a0: arg,
                    });
                }
            }
        }
    }
    pub fn references_range(&self, base: u32, bytes: u32) -> bool {
        fn ram(address: u32) -> Option<u32> {
            let physical = match address {
                0..=0x7fffff => address,
                0x80000000..=0x807fffff | 0xa0000000..=0xa07fffff => address & 0x1fffffff,
                _ => return None,
            };
            Some(physical & 0x1fffff)
        }
        let hits = |address: u32, size: u32| {
            ram(address).is_some_and(|a| {
                u64::from(a) < u64::from(base) + u64::from(bytes)
                    && u64::from(base) < u64::from(a) + u64::from(size)
            })
        };
        self.slots.iter().flatten().any(|e| match e.handler {
            Handler::Guest { guest, arg } => {
                hits(guest.pc, 8) || guest.gp != 0 && hits(guest.gp, 1) || arg != 0 && hits(arg, 1)
            }
            Handler::Builtin => false,
        })
    }
}
