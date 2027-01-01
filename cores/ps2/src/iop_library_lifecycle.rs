//! Checked LOADCORE 27 policy and real guest reboot-exit invocation plans.
//! Primary: ps2sdk loadcore.c SetRebootTimeLibraryHandlingMode and
//! modload.c TerminateResidentLibraries. This module never executes guest code.
use crate::{Memory, MemoryError};
use std::collections::BTreeMap;

pub const KE_ILLEGAL_LIBRARY: i32 = -214;
pub const KE_LIBRARY_NOTFOUND: i32 = -213;

#[derive(Debug)]
pub enum Error {
    Memory(MemoryError),
    Invalid(&'static str),
    PlanBusy,
    InvalidInvocation,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IOP library lifecycle: {self:?}")
    }
}
impl std::error::Error for Error {}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Registration {
    pub table: u32,
    pub module_base: u32,
    pub module_size: u32,
    pub gp: u32,
    /// Actual verified export target 1. Zero disables termination for a table.
    pub init: u32,
    /// Actual verified export target 2, called with one zero argument.
    pub exit: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Phase {
    Ei,
    Di,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExitInvocation {
    pub token: u64,
    pub phase: Phase,
    pub table: u32,
    pub pc: u32,
    pub gp: u32,
    pub argument: u32,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Entry {
    registration: Registration,
    identity: [u8; 20],
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Plan {
    phase: Phase,
    entries: Vec<Entry>,
    cursor: usize,
    current: Option<ExitInvocation>,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Registry {
    entries: BTreeMap<u32, Entry>,
    order: Vec<u32>,
    plan: Option<Plan>,
    next_token: u64,
}
impl Default for Registry {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            order: Vec::new(),
            plan: None,
            next_token: 1,
        }
    }
}
fn physical(address: u32) -> Option<u32> {
    match address {
        0..=0x007fffff => Some(address & 0x1fffff),
        0x80000000..=0x807fffff | 0xa0000000..=0xa07fffff => Some(address & 0x1fffff),
        _ => None,
    }
}
fn mapped(address: u32, size: usize) -> Result<u32, Error> {
    let p = physical(address).ok_or(Error::Invalid("library address is not IOP RAM"))?;
    if size > 0x200000 - p as usize {
        return Err(Error::Invalid("library range crosses RAM mirror"));
    }
    Ok(0x1c000000 | p)
}
fn overlap(a: u32, n: u32, b: u32, m: u32) -> bool {
    u64::from(a) < u64::from(b) + u64::from(m) && u64::from(b) < u64::from(a) + u64::from(n)
}
fn entry_references(entry: &Entry, base: u32, length: u32) -> bool {
    let r = entry.registration;
    [
        (r.table, table_size(r) as u32),
        (r.init, 4),
        (r.exit, 4),
        (r.gp, 1),
    ]
    .into_iter()
    .any(|(p, n)| p != 0 && physical(p).is_some_and(|p| overlap(base, length, p, n)))
}
fn table_size(r: Registration) -> usize {
    if r.init == 0 && r.exit == 0 { 20 } else { 32 }
}
fn verify(memory: &Memory, entry: &Entry) -> Result<u16, Error> {
    let r = entry.registration;
    let size = table_size(r);
    let bytes = memory.read(mapped(r.table, size)?, size)?;
    if bytes[..10] != entry.identity[..10]
        || bytes[12..20] != entry.identity[12..20]
        || size == 32
            && (u32::from_le_bytes(bytes[24..28].try_into().unwrap()) != r.init
                || u32::from_le_bytes(bytes[28..32].try_into().unwrap()) != r.exit)
    {
        return Err(Error::Invalid(
            "registered export identity changed outside LOADCORE",
        ));
    }
    Ok(u16::from_le_bytes(bytes[10..12].try_into().unwrap()))
}
impl Registry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn has_exit_functions(&self) -> bool {
        self.entries
            .values()
            .any(|e| e.registration.init != 0 && e.registration.exit != 0)
    }
    pub fn register(&mut self, memory: &Memory, r: Registration) -> Result<(), Error> {
        if r.table == 0 || r.table & 3 != 0 || self.entries.contains_key(&r.table) {
            return Err(Error::Invalid("null, unaligned or duplicate export table"));
        }
        let base = physical(r.module_base).ok_or(Error::Invalid("invalid module owner"))?;
        mapped(r.module_base, r.module_size as usize)?;
        let table = physical(r.table).ok_or(Error::Invalid("invalid export table"))?;
        if table < base
            || u64::from(table) + table_size(r) as u64 > u64::from(base) + u64::from(r.module_size)
        {
            return Err(Error::Invalid(
                "export table is not within its verified module",
            ));
        }
        for pc in [r.init, r.exit].into_iter().filter(|&p| p != 0) {
            let p = physical(pc).ok_or(Error::Invalid("export target is not IOP RAM"))?;
            if pc & 3 != 0
                || p < base
                || u64::from(p) + 4 > u64::from(base) + u64::from(r.module_size)
            {
                return Err(Error::Invalid(
                    "export target is not within its verified module",
                ));
            }
        }
        let bytes = memory.read(mapped(r.table, 20)?, 20)?;
        let mut identity = [0; 20];
        identity.copy_from_slice(&bytes[..20]);
        let entry = Entry {
            registration: r,
            identity,
        };
        verify(memory, &entry)?;
        self.entries.insert(r.table, entry);
        self.order.push(r.table);
        Ok(())
    }
    /// Release from the currently executing exit is legal. Its immutable
    /// invocation and memory references remain until the real guest return.
    pub fn release(&mut self, table: u32) -> bool {
        let found = self.entries.remove(&table).is_some();
        self.order.retain(|&p| p != table);
        found
    }
    /// Only registered verified guest tables belong to this native profile.
    /// Unknown raw pointer identities return the primary not-found result.
    pub fn set_mode(&mut self, memory: &mut Memory, table: u32, mode: u32) -> Result<i32, Error> {
        if table == 0 {
            return Ok(KE_ILLEGAL_LIBRARY);
        }
        let Some(entry) = self.entries.get(&table) else {
            return Ok(KE_LIBRARY_NOTFOUND);
        };
        let old = verify(memory, entry)?;
        let value = (old & !6) | ((mode as u16) & 6);
        memory.load(mapped(table, 12)? + 10, &value.to_le_bytes())?;
        Ok(0)
    }
    pub fn begin_exit_plan(&mut self, phase: Phase) -> Result<(), Error> {
        if self.plan.is_some() {
            return Err(Error::PlanBusy);
        }
        self.plan = Some(Plan {
            phase,
            entries: self
                .order
                .iter()
                .rev()
                .filter_map(|p| self.entries.get(p).cloned())
                .collect(),
            cursor: 0,
            current: None,
        });
        Ok(())
    }
    pub fn next_exit(&mut self, memory: &Memory) -> Result<Option<ExitInvocation>, Error> {
        let Some(plan) = self.plan.as_mut() else {
            return Ok(None);
        };
        if plan.current.is_some() {
            return Err(Error::PlanBusy);
        }
        while let Some(entry) = plan.entries.get(plan.cursor) {
            let r = entry.registration;
            if !self.entries.contains_key(&r.table) {
                plan.cursor += 1;
                continue;
            }
            let mode = verify(memory, entry)? & 6;
            let selected = match plan.phase {
                Phase::Ei => mode != 0,
                Phase::Di => mode != 2,
            };
            if !selected || r.init == 0 || r.exit == 0 {
                plan.cursor += 1;
                continue;
            }
            let token = self.next_token;
            self.next_token = self
                .next_token
                .checked_add(1)
                .ok_or(Error::Invalid("exit token space exhausted"))?;
            let invocation = ExitInvocation {
                token,
                phase: plan.phase,
                table: r.table,
                pc: r.exit,
                gp: r.gp,
                argument: 0,
            };
            plan.current = Some(invocation);
            return Ok(Some(invocation));
        }
        self.plan = None;
        Ok(None)
    }
    pub fn finish_exit(&mut self, invocation: ExitInvocation) -> Result<(), Error> {
        let Some(plan) = self.plan.as_mut() else {
            return Err(Error::InvalidInvocation);
        };
        if plan.current != Some(invocation) {
            return Err(Error::InvalidInvocation);
        }
        plan.current = None;
        plan.cursor += 1;
        Ok(())
    }
    pub fn references_range(&self, base: u32, length: u32) -> bool {
        let Some(base) = physical(base) else {
            return false;
        };
        self.entries
            .values()
            .any(|e| entry_references(e, base, length))
            || self.active_exit_references_range(base, length)
    }
    /// Ordinary own exports can be released by NO_RESIDENT cleanup. Captured
    /// reboot invocations additionally pin their table and code until return.
    pub fn active_exit_references_range(&self, base: u32, length: u32) -> bool {
        let Some(base) = physical(base) else {
            return false;
        };
        self.plan.as_ref().is_some_and(|p| {
            p.entries[p.cursor..]
                .iter()
                .any(|e| entry_references(e, base, length))
        })
    }
}
