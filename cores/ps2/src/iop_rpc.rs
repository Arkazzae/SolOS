//! Native IOP sifcmd 1.1 RPC state and guest-memory ABI.
//!
//! Independently implemented from PS2SDK's common/sifrpc-common.h and
//! iop/system/sifcmd/src/sifrpc.c. The BIOS executes Invoke actions on the real
//! R3000A; the transport submits Outbound descriptors to real IOP DMA9. Neither
//! a handler result nor a DMA/END completion is manufactured by this module.
//! <https://github.com/ps2dev/ps2sdk/blob/master/common/include/sifrpc-common.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sifcmd/src/sifrpc.c>
//!
//! Bounded native profile: 32 queues/servers/client packets, one outstanding
//! request per server until reply source acceptance, no client end callbacks.
//! Registered cfunc/cbuf are ABI fields, not the normal CALL handler. Runtime
//! sd.size is the received request length; it is never a buffer capacity.
//! Registration identity is owned by the registration APIs; direct changes to
//! sid/function/buffer/base fields are diagnosed before request execution.
//! Structure accesses require contiguous IOP RAM (including direct mirrors and
//! KSEG aliases); MMIO, scratch, and crossing a mirror edge are explicit errors.

use crate::{
    Memory, MemoryError,
    iop_sifman::Descriptor,
    memory::ram_offset,
    sif_rpc::{self as wire, RpcCall},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
};

pub const RPC_POOL_BASE: u32 = 0x38000;
pub const RPC_POOL_END: u32 = 0x39800;
pub const PACKET_BYTES: u32 = 64;
pub const POOL_SLOTS: usize = 32;
const MAX_OBJECTS: usize = 32;
const MAX_OUTBOUND: usize = 64;
const SERVER_BYTES: usize = 68;
const QUEUE_BYTES: usize = 24;
const CLIENT_BYTES: usize = 40;
pub type Token = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Memory(MemoryError),
    Wire(wire::WireError),
    Invalid(&'static str),
    Unsupported(&'static str),
    Capacity(&'static str),
    Busy(u32),
    UnknownToken(Token),
}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}
impl From<wire::WireError> for Error {
    fn from(value: wire::WireError) -> Self {
        Self::Wire(value)
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "native IOP RPC {self:?}")
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Return(u32),
    Void,
    Invoke {
        token: Token,
        handler: u32,
        args: [u32; 3],
    },
    Wait {
        token: Token,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Server {
    pub sid: u32,
    pub address: u32,
    pub buffer: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accept {
    Accepted { wake_thread: Option<u32> },
    Backpressure,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EndResult {
    pub wake_threads: Vec<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Outbound {
    pub token: Token,
    pub descriptors: [Descriptor; 2],
    pub count: usize,
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
enum Phase {
    Slot,
    Invoking { slot: usize },
    Result { slot: usize, value: u32 },
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
enum Job {
    Init {
        thread: u32,
    },
    Loop {
        thread: u32,
        queue: u32,
    },
    Exec {
        thread: u32,
        server: u32,
        loop_queue: Option<u32>,
        phase: Phase,
    },
    Client {
        thread: u32,
        done: bool,
    },
}
impl Job {
    fn thread(self) -> u32 {
        match self {
            Self::Init { thread }
            | Self::Loop { thread, .. }
            | Self::Exec { thread, .. }
            | Self::Client { thread, .. } => thread,
        }
    }
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Queue {
    address: u32,
    thread: u32,
    servers: Vec<u32>,
    pending: VecDeque<u32>,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Endpoint {
    server: Server,
    handler: u32,
    callback: u32,
    callback_buffer: u32,
    queue: u32,
    request: Option<RpcCall>,
    selected: bool,
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
enum Owner {
    Server { address: u32, slot: usize },
    Client { address: u32 },
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Pending {
    outbound: Outbound,
    dma: Option<u32>,
    owner: Owner,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Client {
    address: u32,
    slot: usize,
    rpc_id: u32,
    command: u32,
    raw: bool,
    job: Option<Token>,
    source_done: bool,
    ended: bool,
    send: Option<(u32, u32)>,
    receive: Option<(u32, u32)>,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Rpc {
    installed: bool,
    peer: Option<u32>,
    peer_ready: bool,
    next_token: Token,
    next_rpc: u32,
    #[serde(with = "serde_big_array::BigArray")]
    used: [bool; 96],
    queues: BTreeMap<u32, Queue>,
    order: Vec<u32>,
    servers: BTreeMap<u32, Endpoint>,
    native_sids: BTreeSet<u32>,
    jobs: BTreeMap<Token, Job>,
    notified: BTreeSet<Token>,
    clients: BTreeMap<u32, Client>,
    outbound: BTreeMap<Token, Pending>,
    ready: VecDeque<Token>,
}
impl Default for Rpc {
    fn default() -> Self {
        Self::new()
    }
}

fn canonical(address: u32) -> Result<u32, Error> {
    let physical = match address {
        0..=0x7fffff => address,
        0x80000000..=0x807fffff | 0xa0000000..=0xa07fffff => address & 0x1fffffff,
        _ => return Err(Error::Invalid("IOP RPC pointer is outside RAM")),
    };
    Ok(physical & 0x1fffff)
}
fn mapped(address: u32, len: usize) -> Result<u32, Error> {
    let offset = canonical(address)?;
    if len > 0x200000 - offset as usize {
        return Err(Error::Invalid(
            "IOP RPC range crosses a RAM mirror boundary",
        ));
    }
    Ok(0x1c000000 | offset)
}
fn object(address: u32, len: usize) -> Result<u32, Error> {
    if address & 3 != 0 || address == 0 {
        return Err(Error::Invalid("unaligned or null RPC structure"));
    }
    mapped(address, len)?;
    let c = canonical(address)?;
    if overlap(c, len as u32, RPC_POOL_BASE, RPC_POOL_END - RPC_POOL_BASE) {
        return Err(Error::Invalid("RPC object overlaps native packet pools"));
    }
    Ok(c)
}
fn overlap(a: u32, n: u32, b: u32, m: u32) -> bool {
    u64::from(a) < u64::from(b) + u64::from(m) && u64::from(b) < u64::from(a) + u64::from(n)
}
fn read(memory: &Memory, address: u32, len: usize) -> Result<Vec<u8>, Error> {
    Ok(memory.read(mapped(address, len)?, len)?.to_vec())
}
fn word(memory: &Memory, address: u32) -> Result<u32, Error> {
    if address & 3 != 0 {
        return Err(Error::Invalid("unaligned RPC word"));
    }
    Ok(memory.read_u32(mapped(address, 4)?)?)
}
fn put(memory: &mut Memory, address: u32, value: u32) -> Result<(), Error> {
    let target = mapped(address, 4)?;
    memory.load(target, &value.to_le_bytes())?;
    Ok(())
}
fn write(memory: &mut Memory, address: u32, bytes: &[u8]) -> Result<(), Error> {
    let target = mapped(address, bytes.len())?;
    memory.load(target, bytes)?;
    Ok(())
}
fn packet_address(slot: usize) -> u32 {
    RPC_POOL_BASE + slot as u32 * PACKET_BYTES
}
fn ee(address: u32, length: u32) -> Result<u32, Error> {
    let length = length
        .checked_add(15)
        .ok_or(Error::Invalid("RPC EE size overflow"))?
        & !15;
    ram_offset(address & !15, length as usize)
        .ok_or(Error::Invalid("RPC destination is outside direct EE RAM"))?;
    Ok(address & 0x1fff_ffff)
}
fn source(address: u32, length: u32) -> Result<u32, Error> {
    if address & 3 != 0 {
        return Err(Error::Invalid("unaligned RPC DMA source"));
    }
    let rounded = length
        .checked_add(3)
        .ok_or(Error::Invalid("RPC source size overflow"))?
        & !3;
    mapped(address, rounded as usize)?;
    canonical(address)
}
fn verify_endpoint(memory: &Memory, endpoint: &Endpoint) -> Result<(), Error> {
    let address = endpoint.server.address;
    read(memory, address, SERVER_BYTES)?;
    for (offset, expected) in [
        (0, endpoint.server.sid),
        (4, endpoint.handler),
        (8, endpoint.server.buffer),
        (16, endpoint.callback),
        (20, endpoint.callback_buffer),
    ] {
        if word(memory, address + offset)? != expected {
            return Err(Error::Unsupported(
                "direct changes to registered RPC identity",
            ));
        }
    }
    if canonical(word(memory, address + 64)?)? != endpoint.queue {
        return Err(Error::Unsupported(
            "direct changes to registered RPC queue ownership",
        ));
    }
    Ok(())
}
const EMPTY_DESCRIPTOR: Descriptor = Descriptor {
    source: 0,
    destination: 0,
    size: 0,
    attributes: 0,
};

impl Rpc {
    pub fn new() -> Self {
        Self {
            installed: false,
            peer: None,
            peer_ready: false,
            next_token: 1,
            next_rpc: 1,
            used: [false; 96],
            queues: BTreeMap::new(),
            order: Vec::new(),
            servers: BTreeMap::new(),
            native_sids: BTreeSet::new(),
            jobs: BTreeMap::new(),
            notified: BTreeSet::new(),
            clients: BTreeMap::new(),
            outbound: BTreeMap::new(),
            ready: VecDeque::new(),
        }
    }
    pub fn initialize(&mut self, memory: &mut Memory) -> Result<(), Error> {
        if !self.installed {
            write(
                memory,
                RPC_POOL_BASE,
                &vec![0; (RPC_POOL_END - RPC_POOL_BASE) as usize],
            )?;
            self.installed = true;
        }
        Ok(())
    }
    fn token(&mut self) -> Result<Token, Error> {
        let token = self.next_token;
        self.next_token = self
            .next_token
            .checked_add(1)
            .ok_or(Error::Capacity("RPC token space exhausted"))?;
        Ok(token)
    }
    pub fn reserve_native_sid(&mut self, sid: u32) -> Result<(), Error> {
        if self.server(sid).is_some() || self.native_sids.contains(&sid) {
            return Err(Error::Invalid("duplicate RPC service SID"));
        }
        self.native_sids.insert(sid);
        Ok(())
    }
    pub fn server(&self, sid: u32) -> Option<Server> {
        self.order
            .iter()
            .filter_map(|q| self.queues.get(q))
            .flat_map(|q| q.servers.iter())
            .filter_map(|s| self.servers.get(s))
            .find(|s| s.server.sid == sid)
            .map(|s| s.server)
    }
    /// The learned CMD peer exists before the independent RPC-ready handshake.
    pub fn command_peer(&self) -> Option<u32> {
        self.peer
    }
    pub fn server_by_address(&self, address: u32) -> Option<Server> {
        self.servers
            .get(&canonical(address).ok()?)
            .map(|e| e.server)
    }
    pub fn servers(&self) -> impl Iterator<Item = Server> + '_ {
        self.servers.values().map(|e| e.server)
    }
    pub fn server_busy(&self, address: u32) -> bool {
        canonical(address)
            .ok()
            .and_then(|a| self.servers.get(&a))
            .is_some_and(|e| e.request.is_some())
    }
    pub fn pending_calls(&self) -> usize {
        self.clients.len()
            + self
                .servers
                .values()
                .filter(|s| s.request.is_some())
                .count()
    }
    pub fn outbound_pending(&self) -> usize {
        self.outbound.len()
    }
    pub(crate) fn polling_clients(&self) -> bool {
        !self.clients.is_empty()
    }
    pub fn work_pending(&self) -> bool {
        self.pending_calls() != 0 || !self.outbound.is_empty()
    }
    pub fn set_peer(&mut self, command_buffer: u32, rpc_ready: bool) -> Result<Vec<u32>, Error> {
        let address = ee(command_buffer, 64)?;
        if address == 0 {
            return Err(Error::Invalid("null peer command buffer"));
        }
        self.peer = Some(address);
        self.peer_ready |= rpc_ready;
        Ok(self.waiters(true))
    }
    fn waiters(&mut self, peer_changed: bool) -> Vec<u32> {
        let ready: Vec<_> = self
            .jobs
            .iter()
            .filter_map(|(&token, job)| {
                let ready = match *job {
                    Job::Init { .. } => peer_changed && self.peer_ready,
                    Job::Exec {
                        server,
                        phase: Phase::Slot,
                        ..
                    } => self
                        .servers
                        .get(&server)
                        .and_then(|s| s.request)
                        .is_some_and(|r| self.reply_slot(&r).is_some()),
                    Job::Exec {
                        server,
                        phase: Phase::Result { .. },
                        ..
                    } => {
                        self.outbound.len() < MAX_OUTBOUND
                            && self
                                .servers
                                .get(&server)
                                .and_then(|s| s.request)
                                .is_some_and(|r| r.response_mode == 0 || self.peer.is_some())
                    }
                    _ => false,
                };
                (ready && !self.notified.contains(&token)).then_some((token, job.thread()))
            })
            .collect();
        for &(token, _) in &ready {
            self.notified.insert(token);
        }
        ready
            .into_iter()
            .map(|(_, thread)| thread)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    pub fn peek_outbound(&self) -> Option<Outbound> {
        self.ready
            .front()
            .and_then(|t| self.outbound.get(t))
            .map(|p| p.outbound)
    }
    pub fn submitted(&mut self, token: Token, dma_id: u32) -> Result<(), Error> {
        if dma_id == 0 || self.ready.front() != Some(&token) {
            return Err(Error::Invalid("RPC outbound submission order/id"));
        }
        let p = self
            .outbound
            .get_mut(&token)
            .ok_or(Error::UnknownToken(token))?;
        if p.dma.is_some() {
            return Err(Error::Invalid("RPC outbound already submitted"));
        }
        p.dma = Some(dma_id);
        self.ready.pop_front();
        Ok(())
    }
    fn emit(
        &mut self,
        descriptors: [Descriptor; 2],
        count: usize,
        owner: Owner,
    ) -> Result<Token, Error> {
        if self.outbound.len() >= MAX_OUTBOUND {
            return Err(Error::Capacity("RPC outbound queue full"));
        }
        let token = self.token()?;
        let outbound = Outbound {
            token,
            descriptors,
            count,
        };
        self.outbound.insert(
            token,
            Pending {
                outbound,
                dma: None,
                owner,
            },
        );
        self.ready.push_back(token);
        Ok(token)
    }
    pub fn source_complete(&mut self, token: Token) -> Result<Vec<u32>, Error> {
        let p = self
            .outbound
            .get(&token)
            .ok_or(Error::UnknownToken(token))?;
        if p.dma.is_none() {
            return Err(Error::Invalid("RPC source completed before submission"));
        }
        let owner = self.outbound.remove(&token).unwrap().owner;
        match owner {
            Owner::Server { address, slot } => {
                self.used[slot] = false;
                if let Some(server) = self.servers.get_mut(&address) {
                    server.request = None;
                    server.selected = false;
                }
            }
            Owner::Client { address } => {
                if let Some(client) = self.clients.get_mut(&address) {
                    client.source_done = true;
                }
            }
        }
        let mut wake = self.finish_clients();
        wake.extend(self.waiters(false));
        wake.sort_unstable();
        wake.dedup();
        Ok(wake)
    }
    fn finish_clients(&mut self) -> Vec<u32> {
        let done: Vec<_> = self
            .clients
            .iter()
            .filter(|(_, c)| c.ended && c.source_done)
            .map(|(&a, _)| a)
            .collect();
        let mut wakes = Vec::new();
        for address in done {
            let client = self.clients.remove(&address).unwrap();
            self.used[client.slot] = false;
            if let Some(token) = client.job
                && let Some(Job::Client { thread, done, .. }) = self.jobs.get_mut(&token)
            {
                *done = true;
                if self.notified.insert(token) {
                    wakes.push(*thread);
                }
            }
        }
        wakes
    }
    pub fn poll_clients(&mut self, memory: &mut Memory) -> Result<Vec<u32>, Error> {
        for client in self.clients.values_mut() {
            if client.raw && !client.ended {
                let p = packet_address(client.slot);
                if word(memory, p + 16)? & 2 == 0 && word(memory, p + 24)? == 0 {
                    client.ended = true;
                }
            }
        }
        Ok(self.finish_clients())
    }
    pub fn cancel_thread(&mut self, thread: u32) -> Result<(), Error> {
        if self.jobs.values().any(|j|matches!(j,Job::Exec{thread:t,phase:Phase::Invoking{..}|Phase::Result{..},..}if *t==thread)){return Err(Error::Unsupported("cannot cancel an executing RPC handler/result"));}
        let tokens: Vec<_> = self
            .jobs
            .iter()
            .filter(|(_, j)| j.thread() == thread)
            .map(|(&t, _)| t)
            .collect();
        for t in tokens {
            if let Some(Job::Exec {
                server,
                phase: Phase::Slot,
                ..
            }) = self.jobs.remove(&t)
                && let Some(endpoint) = self.servers.get_mut(&server)
            {
                endpoint.selected = true;
            }
            self.notified.remove(&t);
        }
        for c in self.clients.values_mut() {
            if c.job.is_some_and(|t| !self.jobs.contains_key(&t)) {
                c.job = None;
            }
        }
        Ok(())
    }
    pub fn references_range(&self, base: u32, length: u32) -> bool {
        let hits = |address: u32, len: u32| {
            canonical(address).is_ok_and(|a| overlap(a, len, base, length))
        };
        self.queues
            .values()
            .any(|q| hits(q.address, QUEUE_BYTES as u32))
            || self.servers.values().any(|e| {
                hits(e.server.address, SERVER_BYTES as u32)
                    || hits(e.handler, 8)
                    || e.callback != 0 && hits(e.callback, 8)
                    || hits(e.server.buffer, 1)
                    || e.request
                        .is_some_and(|r| hits(e.server.buffer, r.send_size))
                    || e.callback_buffer != 0 && hits(e.callback_buffer, 1)
            })
            || self.clients.values().any(|c| {
                hits(c.address, CLIENT_BYTES as u32)
                    || c.send.is_some_and(|(a, n)| hits(a, n))
                    || c.receive.is_some_and(|(a, n)| hits(a, n))
            })
            || self.outbound.values().any(|p| {
                p.outbound.descriptors[..p.outbound.count]
                    .iter()
                    .any(|d| hits(d.source, (d.size as u32).div_ceil(4) * 4))
            })
            || self.jobs.values().any(|j| match j {
                Job::Exec {
                    server,
                    phase: Phase::Result { value, .. },
                    ..
                } if *value != 0 => self
                    .servers
                    .get(server)
                    .and_then(|e| e.request)
                    .is_some_and(|r| hits(*value, r.receive_size.div_ceil(4) * 4)),
                _ => false,
            })
    }
    pub fn invoke(
        &mut self,
        ordinal: u16,
        args: [u32; 9],
        thread: u32,
        memory: &mut Memory,
    ) -> Result<Action, Error> {
        if !self.installed {
            return Err(Error::Invalid("RPC pools are not installed"));
        }
        let needs_job = matches!(ordinal, 21 | 22)
            || ordinal == 14 && !self.peer_ready
            || matches!(ordinal, 15 | 16) && args[2] & 1 == 0
            || ordinal == 23 && args[4] & 1 == 0;
        if needs_job && self.jobs.len() >= 128 {
            return Err(Error::Capacity("RPC continuation table full"));
        }
        match ordinal {
            14 => {
                if self.peer_ready {
                    Ok(Action::Void)
                } else {
                    let token = self.token()?;
                    self.jobs.insert(token, Job::Init { thread });
                    Ok(Action::Wait { token })
                }
            }
            15 | 16 => self.begin_client(ordinal, args, thread, memory),
            17 => {
                self.register(memory, args)?;
                Ok(Action::Void)
            }
            18 => {
                let cd = object(args[0], CLIENT_BYTES)?;
                let p = word(memory, cd)?;
                let busy = p != 0
                    && word(memory, cd + 4)? == word(memory, p + 24)?
                    && word(memory, p + 16)? & 2 != 0;
                Ok(Action::Return(u32::from(busy)))
            }
            19 => {
                self.set_queue(memory, args[0], args[1])?;
                Ok(Action::Void)
            }
            20 => Ok(Action::Return(self.get_next(memory, args[0])?)),
            23 => self.begin_other_data(args, thread, memory),
            21 => {
                let server = canonical(args[0])?;
                let e = self
                    .servers
                    .get(&server)
                    .ok_or(Error::Invalid("unregistered RPC server"))?;
                if !e.selected || e.request.is_none() {
                    return Err(Error::Invalid("RPC execution without selected request"));
                }
                let token = self.token()?;
                self.servers.get_mut(&server).unwrap().selected = false;
                self.jobs.insert(
                    token,
                    Job::Exec {
                        thread,
                        server,
                        loop_queue: None,
                        phase: Phase::Slot,
                    },
                );
                self.resume(token, memory)
            }
            22 => {
                let queue = canonical(args[0])?;
                if !self.queues.contains_key(&queue) {
                    return Err(Error::Invalid("unregistered RPC queue"));
                }
                let token = self.token()?;
                self.jobs.insert(token, Job::Loop { thread, queue });
                self.resume(token, memory)
            }
            24 => Ok(Action::Return(
                self.remove_server(memory, args[0], args[1])?,
            )),
            25 => Ok(Action::Return(self.remove_queue(memory, args[0])?)),
            _ => Err(Error::Unsupported("RPC ordinal is not implemented")),
        }
    }
    fn set_queue(&mut self, memory: &mut Memory, address: u32, thread: u32) -> Result<(), Error> {
        let key = object(address, QUEUE_BYTES)?;
        if self.queues.contains_key(&key) {
            return Err(Error::Invalid("RPC queue already registered"));
        }
        if self.queues.len() >= MAX_OBJECTS {
            return Err(Error::Capacity("RPC queue registry full"));
        }
        if self.queues.keys().any(|&q| overlap(key, 24, q, 24))
            || self.servers.keys().any(|&s| overlap(key, 24, s, 68))
            || self.clients.keys().any(|&c| overlap(key, 24, c, 40))
        {
            return Err(Error::Invalid("RPC structures overlap"));
        }
        let old_tail = self
            .order
            .last()
            .and_then(|a| self.queues.get(a))
            .map(|q| q.address);
        if let Some(t) = old_tail {
            mapped(t + 20, 4)?;
        }
        let mut bytes = [0; QUEUE_BYTES];
        bytes[..4].copy_from_slice(&thread.to_le_bytes());
        write(memory, address, &bytes)?;
        if let Some(t) = old_tail {
            put(memory, t + 20, address)?;
        }
        self.queues.insert(
            key,
            Queue {
                address,
                thread,
                servers: Vec::new(),
                pending: VecDeque::new(),
            },
        );
        self.order.push(key);
        Ok(())
    }
    fn register(&mut self, memory: &mut Memory, args: [u32; 9]) -> Result<(), Error> {
        let [
            address,
            sid,
            handler,
            buffer,
            callback,
            callback_buffer,
            queue,
            _,
            _,
        ] = args;
        let key = object(address, SERVER_BYTES)?;
        let qkey = canonical(queue)?;
        let q = self
            .queues
            .get(&qkey)
            .ok_or(Error::Invalid("unregistered RPC queue"))?;
        if self.servers.contains_key(&key)
            || self.server(sid).is_some()
            || self.native_sids.contains(&sid)
        {
            return Err(Error::Invalid("duplicate RPC server address or SID"));
        }
        if self.servers.len() >= MAX_OBJECTS {
            return Err(Error::Capacity("RPC server registry full"));
        }
        if handler == 0 || handler & 3 != 0 {
            return Err(Error::Invalid("invalid RPC handler"));
        }
        mapped(handler, 8)?;
        mapped(buffer, 1)?;
        if callback != 0 {
            mapped(callback, 8)?;
        }
        if callback_buffer != 0 {
            mapped(callback_buffer, 1)?;
        }
        if self.queues.keys().any(|&q| overlap(key, 68, q, 24))
            || self.servers.keys().any(|&s| overlap(key, 68, s, 68))
            || self.clients.keys().any(|&c| overlap(key, 68, c, 40))
        {
            return Err(Error::Invalid("RPC structures overlap"));
        }
        let tail = q.servers.last().map(|s| self.servers[s].server.address);
        if let Some(t) = tail {
            mapped(t + 56, 4)?;
        }
        let mut bytes = read(memory, address, 68)?;
        for (offset, value) in [
            (0, sid),
            (4, handler),
            (8, buffer),
            (16, callback),
            (20, callback_buffer),
            (56, 0),
            (60, 0),
            (64, queue),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        write(memory, address, &bytes)?;
        if let Some(t) = tail {
            put(memory, t + 56, address)?;
        } else {
            put(memory, q.address + 8, address)?;
        }
        self.queues.get_mut(&qkey).unwrap().servers.push(key);
        self.servers.insert(
            key,
            Endpoint {
                server: Server {
                    sid,
                    address,
                    buffer,
                },
                handler,
                callback,
                callback_buffer,
                queue: qkey,
                request: None,
                selected: false,
            },
        );
        Ok(())
    }
    pub fn accept_call(&mut self, memory: &mut Memory, request: &RpcCall) -> Result<Accept, Error> {
        let key = canonical(request.server)?;
        let e = self
            .servers
            .get(&key)
            .ok_or(Error::Invalid("CALL names an unregistered RPC server"))?;
        if e.request.is_some() {
            return Ok(Accept::Backpressure);
        }
        if request.send_size > i32::MAX as u32
            || request.receive_size > i32::MAX as u32
            || request.response_mode > 1
        {
            return Err(Error::Invalid("invalid RPC CALL lengths/mode"));
        }
        verify_endpoint(memory, e)?;
        mapped(e.server.buffer, request.send_size as usize)?;
        if request.receive_size != 0 {
            ee(request.receive_buffer, request.receive_size)?;
        }
        if request.response_mode == 0 {
            ee(request.header.pkt_addr, 64)?;
        }
        let q = self.queues.get(&e.queue).unwrap();
        read(memory, q.address, 24)?;
        let tail = q.pending.back().map(|s| self.servers[s].server.address);
        if let Some(t) = tail {
            mapped(t + 60, 4)?;
        }
        let address = e.server.address;
        let mut bytes = read(memory, address, 68)?;
        for (offset, value) in [
            (12, request.send_size),
            (28, request.client),
            (32, request.header.pkt_addr),
            (36, request.function),
            (40, request.receive_buffer),
            (44, request.receive_size),
            (48, request.response_mode),
            (52, request.header.rec_id),
            (60, 0),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let wake =
            (q.thread < i32::MAX as u32 && word(memory, q.address + 4)? == 0).then_some(q.thread);
        write(memory, address, &bytes)?;
        if let Some(t) = tail {
            put(memory, t + 60, address)?;
        } else {
            put(memory, q.address + 12, address)?;
        }
        put(memory, q.address + 16, address)?;
        let qkey = e.queue;
        self.queues.get_mut(&qkey).unwrap().pending.push_back(key);
        self.servers.get_mut(&key).unwrap().request = Some(*request);
        Ok(Accept::Accepted { wake_thread: wake })
    }
    fn get_next(&mut self, memory: &mut Memory, address: u32) -> Result<u32, Error> {
        let key = canonical(address)?;
        let q = self
            .queues
            .get(&key)
            .ok_or(Error::Invalid("unregistered RPC queue"))?;
        read(memory, q.address, 24)?;
        let server = q.pending.front().copied();
        let result = server.map_or(0, |s| self.servers[&s].server.address);
        let next = q
            .pending
            .get(1)
            .map_or(0, |s| self.servers[s].server.address);
        put(memory, q.address + 4, u32::from(server.is_some()))?;
        put(memory, q.address + 12, next)?;
        if let Some(s) = server {
            self.queues.get_mut(&key).unwrap().pending.pop_front();
            self.servers.get_mut(&s).unwrap().selected = true;
        }
        Ok(result)
    }
    fn reply_slot(&self, request: &RpcCall) -> Option<usize> {
        let index = (request.header.rec_id >> 16) as usize;
        if request.header.rec_id & 4 != 0 && index < 32 {
            let slot = 64 + index;
            (!self.used[slot]).then_some(slot)
        } else {
            (32..64).find(|&slot| !self.used[slot])
        }
    }
    pub fn resume(&mut self, token: Token, memory: &mut Memory) -> Result<Action, Error> {
        self.notified.remove(&token);
        let mut job = *self.jobs.get(&token).ok_or(Error::UnknownToken(token))?;
        loop {
            match job {
                Job::Init { .. } => {
                    if self.peer_ready {
                        self.jobs.remove(&token);
                        return Ok(Action::Void);
                    }
                    return Ok(Action::Wait { token });
                }
                Job::Client { done, .. } => {
                    if done {
                        self.jobs.remove(&token);
                        return Ok(Action::Return(0));
                    }
                    return Ok(Action::Wait { token });
                }
                Job::Loop { thread, queue } => {
                    let server = self.get_next(memory, queue)?;
                    if server == 0 {
                        return Ok(Action::Wait { token });
                    }
                    job = Job::Exec {
                        thread,
                        server: canonical(server)?,
                        loop_queue: Some(queue),
                        phase: Phase::Slot,
                    };
                    self.servers.get_mut(&canonical(server)?).unwrap().selected = false;
                    self.jobs.insert(token, job);
                }
                Job::Exec {
                    thread,
                    server,
                    loop_queue,
                    phase,
                } => {
                    let e = &self.servers[&server];
                    let request = e.request.ok_or(Error::Invalid("RPC request disappeared"))?;
                    match phase {
                        Phase::Slot => {
                            verify_endpoint(memory, e)?;
                            let Some(slot) = self.reply_slot(&request) else {
                                return Ok(Action::Wait { token });
                            };
                            self.used[slot] = true;
                            self.jobs.insert(
                                token,
                                Job::Exec {
                                    thread,
                                    server,
                                    loop_queue,
                                    phase: Phase::Invoking { slot },
                                },
                            );
                            return Ok(Action::Invoke {
                                token,
                                handler: e.handler,
                                args: [request.function, e.server.buffer, request.send_size],
                            });
                        }
                        Phase::Invoking { .. } => return Ok(Action::Wait { token }),
                        Phase::Result { slot, value } => {
                            if self.outbound.len() >= MAX_OUTBOUND
                                || request.response_mode != 0 && self.peer.is_none()
                            {
                                return Ok(Action::Wait { token });
                            }
                            let data = if value != 0 && request.receive_size != 0 {
                                Some(Descriptor {
                                    source: source(value, request.receive_size)?,
                                    destination: ee(request.receive_buffer, request.receive_size)?,
                                    size: request.receive_size as i32,
                                    attributes: 0,
                                })
                            } else {
                                None
                            };
                            let mut bytes = if request.response_mode != 0 {
                                wire::call_end(&request)
                            } else {
                                wire::completion(&request)
                            };
                            if request.response_mode != 0 && data.is_some() {
                                let mut header = wire::CommandHeader::decode(&bytes)?;
                                header.data_size = request.receive_size;
                                header.destination = request.receive_buffer;
                                header.encode_into(&mut bytes)?;
                            }
                            if let Some(d) = data
                                && overlap(
                                    d.source,
                                    (d.size as u32).div_ceil(4) * 4,
                                    packet_address(slot),
                                    64,
                                )
                            {
                                return Err(Error::Invalid("RPC result aliases its reply packet"));
                            }
                            let destination = if request.response_mode != 0 {
                                self.peer.unwrap()
                            } else {
                                ee(request.header.pkt_addr, 64)?
                            };
                            let mut descriptors = [EMPTY_DESCRIPTOR; 2];
                            let mut count = 0;
                            if let Some(d) = data {
                                descriptors[count] = d;
                                count += 1;
                            }
                            descriptors[count] = Descriptor {
                                source: packet_address(slot),
                                destination,
                                size: 64,
                                attributes: if request.response_mode != 0 { 4 } else { 0 },
                            };
                            count += 1;
                            write(memory, packet_address(slot), &bytes)?;
                            self.emit(
                                descriptors,
                                count,
                                Owner::Server {
                                    address: server,
                                    slot,
                                },
                            )?;
                            if let Some(queue) = loop_queue {
                                job = Job::Loop { thread, queue };
                                self.jobs.insert(token, job);
                            } else {
                                self.jobs.remove(&token);
                                return Ok(Action::Void);
                            }
                        }
                    }
                }
            }
        }
    }
    pub fn handler_return(
        &mut self,
        token: Token,
        result: u32,
        memory: &mut Memory,
    ) -> Result<Action, Error> {
        let job = *self.jobs.get(&token).ok_or(Error::UnknownToken(token))?;
        let Job::Exec {
            thread,
            server,
            loop_queue,
            phase: Phase::Invoking { slot },
        } = job
        else {
            return Err(Error::Invalid("RPC handler return without invocation"));
        };
        self.jobs.insert(
            token,
            Job::Exec {
                thread,
                server,
                loop_queue,
                phase: Phase::Result {
                    slot,
                    value: result,
                },
            },
        );
        self.resume(token, memory)
    }
    fn remove_server(
        &mut self,
        memory: &mut Memory,
        address: u32,
        queue: u32,
    ) -> Result<u32, Error> {
        let key = canonical(address)?;
        let qkey = canonical(queue)?;
        let Some(q) = self.queues.get(&qkey) else {
            return Ok(0);
        };
        let Some(pos) = q.servers.iter().position(|&s| s == key) else {
            return Ok(0);
        };
        if self.server_busy(address) {
            return Err(Error::Busy(address));
        }
        let next = q
            .servers
            .get(pos + 1)
            .map_or(0, |s| self.servers[s].server.address);
        let link = if pos == 0 {
            q.address + 8
        } else {
            self.servers[&q.servers[pos - 1]].server.address + 56
        };
        mapped(link, 4)?;
        put(memory, link, next)?;
        self.queues.get_mut(&qkey).unwrap().servers.remove(pos);
        self.servers.remove(&key);
        Ok(address)
    }
    fn remove_queue(&mut self, memory: &mut Memory, address: u32) -> Result<u32, Error> {
        let key = canonical(address)?;
        let Some(pos) = self.order.iter().position(|&q| q == key) else {
            return Ok(0);
        };
        let q = &self.queues[&key];
        if q.servers.iter().any(|s|self.servers[s].request.is_some())||self.jobs.values().any(|j|matches!(j,Job::Loop{queue,..}|Job::Exec{loop_queue:Some(queue),..}if *queue==key)){return Err(Error::Busy(address));}
        if pos != 0 {
            let prev = self.queues[&self.order[pos - 1]].address;
            let next = self
                .order
                .get(pos + 1)
                .map_or(0, |q| self.queues[q].address);
            put(memory, prev + 20, next)?;
        }
        let q = self.queues.remove(&key).unwrap();
        for s in q.servers {
            self.servers.remove(&s);
        }
        self.order.remove(pos);
        Ok(address)
    }
    fn begin_client(
        &mut self,
        ordinal: u16,
        args: [u32; 9],
        thread: u32,
        memory: &mut Memory,
    ) -> Result<Action, Error> {
        let address = args[0];
        let key = object(address, CLIENT_BYTES)?;
        if self.clients.contains_key(&key) {
            return Err(Error::Busy(address));
        }
        if self.clients.keys().any(|&c| overlap(key, 40, c, 40))
            || self.queues.keys().any(|&q| overlap(key, 40, q, 24))
            || self.servers.keys().any(|&s| overlap(key, 40, s, 68))
        {
            return Err(Error::Invalid("RPC structures overlap"));
        }
        let mode = args[2];
        if mode & !3 != 0 {
            return Err(Error::Unsupported("unknown RPC client mode"));
        }
        if ordinal == 16 && args[7] != 0 {
            return Err(Error::Unsupported(
                "RPC client end callback is not implemented",
            ));
        }
        let Some(peer) = self.peer else {
            return Ok(Action::Return((-2i32) as u32));
        };
        let Some(slot) = (0..32).find(|&i| !self.used[i]) else {
            return Ok(Action::Return(u32::MAX));
        };
        if self.outbound.len() >= MAX_OUTBOUND {
            return Ok(Action::Return((-2i32) as u32));
        }
        let mut cd = read(memory, address, 40)?;
        let mut bytes = [0; 64];
        bytes[..4].copy_from_slice(&64u32.to_le_bytes());
        let command = if ordinal == 15 {
            wire::CMD_RPC_BIND
        } else {
            wire::CMD_RPC_CALL
        };
        bytes[8..12].copy_from_slice(&command.to_le_bytes());
        let rpc_id = self.next_rpc.wrapping_add(1).max(2);
        let packet = packet_address(slot);
        let record = (slot as u32) << 16 | 6;
        for (offset, value) in [(16, record), (20, packet), (24, rpc_id), (28, address)] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let nowait = mode & 1 != 0;
        let mut descriptors = [EMPTY_DESCRIPTOR; 2];
        let mut count = 0;
        let mut send = None;
        let mut receive = None;
        if ordinal == 15 {
            cd[16..20].fill(0);
            cd[36..40].fill(0);
            bytes[32..36].copy_from_slice(&args[1].to_le_bytes());
        } else {
            let [_, function, _, sendbuf, ssize, recvbuf, rsize, _, endparam] = args;
            if ssize > i32::MAX as u32 || rsize > i32::MAX as u32 {
                return Err(Error::Invalid("negative RPC client length"));
            }
            let remote_server = u32::from_le_bytes(cd[36..40].try_into().unwrap());
            if remote_server == 0 {
                return Err(Error::Invalid("CALL on an unbound RPC client"));
            }
            let remote_buffer = u32::from_le_bytes(cd[20..24].try_into().unwrap());
            if ssize != 0 {
                let start = source(sendbuf, ssize)?;
                if overlap(start, ssize.div_ceil(4) * 4, packet, 64) {
                    return Err(Error::Invalid("RPC payload aliases its request packet"));
                }
                descriptors[count] = Descriptor {
                    source: start,
                    destination: ee(remote_buffer, ssize)?,
                    size: ssize as i32,
                    attributes: 0,
                };
                count += 1;
                send = Some((sendbuf, ssize.div_ceil(4) * 4));
                bytes[..4].copy_from_slice(&(64 | (ssize << 8)).to_le_bytes());
                bytes[4..8].copy_from_slice(&remote_buffer.to_le_bytes());
            }
            if rsize != 0 {
                mapped(recvbuf, rsize.div_ceil(16) as usize * 16)?;
                if recvbuf & 3 != 0 {
                    return Err(Error::Invalid("unaligned client receive buffer"));
                }
                receive = Some((recvbuf, rsize.div_ceil(16) * 16));
            }
            for (offset, value) in [
                (32, function),
                (36, ssize),
                (40, recvbuf),
                (44, rsize),
                (48, u32::from(!nowait)),
                (52, remote_server),
            ] {
                bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
            cd[28..32].fill(0);
            cd[32..36].copy_from_slice(&endparam.to_le_bytes());
        }
        cd[..4].copy_from_slice(&packet.to_le_bytes());
        cd[4..8].copy_from_slice(&rpc_id.to_le_bytes());
        cd[8..12].copy_from_slice(&(if nowait { u32::MAX } else { slot as u32 }).to_le_bytes());
        let job = if nowait { None } else { Some(self.token()?) };
        descriptors[count] = Descriptor {
            source: packet,
            destination: peer,
            size: 64,
            attributes: 4,
        };
        count += 1;
        write(memory, packet, &bytes)?;
        write(memory, address, &cd)?;
        self.used[slot] = true;
        self.next_rpc = rpc_id;
        self.clients.insert(
            key,
            Client {
                address,
                slot,
                rpc_id,
                command,
                raw: ordinal == 16 && nowait,
                job,
                source_done: false,
                ended: false,
                send,
                receive,
            },
        );
        self.emit(descriptors, count, Owner::Client { address: key })?;
        if let Some(token) = job {
            self.jobs.insert(
                token,
                Job::Client {
                    thread,
                    done: false,
                },
            );
            Ok(Action::Wait { token })
        } else {
            Ok(Action::Return(0))
        }
    }
    /// sceSifGetOtherData(rd, src, dest, size, mode): asks the EE with
    /// SIF_CMD_RPC_RDATA to copy SIZE bytes from its SRC to the IOP's DEST.
    /// The EE's RPC code (the game's own) sends them by DMA and answers with
    /// RPC_END, `cd` = rd and `cid` = RDATA, which `accept_end` pairs with rd
    /// as with a client. Without NOWAIT (mode bit 0) the caller waits for it.
    fn begin_other_data(
        &mut self,
        args: [u32; 9],
        thread: u32,
        memory: &mut Memory,
    ) -> Result<Action, Error> {
        let [address, src, dest, size, mode, ..] = args;
        let key = object(address, CLIENT_BYTES)?;
        if self.clients.contains_key(&key) {
            return Err(Error::Busy(address));
        }
        if self.clients.keys().any(|&c| overlap(key, 40, c, 40))
            || self.queues.keys().any(|&q| overlap(key, 40, q, 24))
            || self.servers.keys().any(|&s| overlap(key, 40, s, 68))
        {
            return Err(Error::Invalid("RPC structures overlap"));
        }
        if mode & !1 != 0 {
            return Err(Error::Unsupported("unknown sceSifGetOtherData mode"));
        }
        if size > i32::MAX as u32 {
            return Err(Error::Invalid("negative sceSifGetOtherData length"));
        }
        let receive = if size == 0 {
            None
        } else {
            ee(src, size)?;
            mapped(dest, size.div_ceil(16) as usize * 16)?;
            if dest & 3 != 0 {
                return Err(Error::Invalid("unaligned sceSifGetOtherData destination"));
            }
            Some((dest, size.div_ceil(16) * 16))
        };
        let Some(peer) = self.peer else {
            return Ok(Action::Return((-2i32) as u32));
        };
        // No free packet: ps2sdk's -1.
        let Some(slot) = (0..32).find(|&i| !self.used[i]) else {
            return Ok(Action::Return(u32::MAX));
        };
        if self.outbound.len() >= MAX_OUTBOUND {
            return Ok(Action::Return((-2i32) as u32));
        }
        let mut rd = read(memory, address, 40)?;
        let rpc_id = self.next_rpc.wrapping_add(1).max(2);
        let packet = packet_address(slot);
        let mut bytes = [0; 64];
        for (offset, value) in [
            (0, 64),
            (8, wire::CMD_RPC_RDATA),
            (16, (slot as u32) << 16 | 6),
            (20, packet),
            (24, rpc_id),
            (28, address),
            (32, src),
            (36, dest),
            (40, size),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let nowait = mode & 1 != 0;
        rd[..4].copy_from_slice(&packet.to_le_bytes());
        rd[4..8].copy_from_slice(&rpc_id.to_le_bytes());
        rd[8..12].copy_from_slice(&(if nowait { u32::MAX } else { slot as u32 }).to_le_bytes());
        let job = if nowait { None } else { Some(self.token()?) };
        let mut descriptors = [EMPTY_DESCRIPTOR; 2];
        descriptors[0] = Descriptor {
            source: packet,
            destination: peer,
            size: 64,
            attributes: 4,
        };
        write(memory, packet, &bytes)?;
        write(memory, address, &rd)?;
        self.used[slot] = true;
        self.next_rpc = rpc_id;
        self.clients.insert(
            key,
            Client {
                address,
                slot,
                rpc_id,
                command: wire::CMD_RPC_RDATA,
                raw: false,
                job,
                source_done: false,
                ended: false,
                send: None,
                receive,
            },
        );
        self.emit(descriptors, 1, Owner::Client { address: key })?;
        if let Some(token) = job {
            self.jobs.insert(
                token,
                Job::Client {
                    thread,
                    done: false,
                },
            );
            Ok(Action::Wait { token })
        } else {
            Ok(Action::Return(0))
        }
    }
    pub fn accept_end(&mut self, memory: &mut Memory, packet: &[u8]) -> Result<EndResult, Error> {
        let header = wire::CommandHeader::decode(packet)?;
        if header.command != wire::CMD_RPC_END || header.packet_size != 64 {
            return Err(Error::Invalid("invalid RPC END packet"));
        }
        let at = |offset: usize| u32::from_le_bytes(packet[offset..offset + 4].try_into().unwrap());
        let key = canonical(at(28))?;
        let c = self
            .clients
            .get(&key)
            .ok_or(Error::Invalid("END names an idle RPC client"))?;
        // EE SDK reply pools do not consistently echo pkt_addr/rpc_id.
        // Correlate the live local CD header and pinned request instead.
        if c.ended || c.command != at(32) {
            return Err(Error::Invalid("stale or mismatched RPC END"));
        }
        let mut cd = read(memory, c.address, 40)?;
        if u32::from_le_bytes(cd[..4].try_into().unwrap()) != packet_address(c.slot)
            || u32::from_le_bytes(cd[4..8].try_into().unwrap()) != c.rpc_id
        {
            return Err(Error::Invalid("RPC client header was overwritten"));
        }
        let mut request = read(memory, packet_address(c.slot), 64)?;
        if u32::from_le_bytes(request[24..28].try_into().unwrap()) != c.rpc_id
            || u32::from_le_bytes(request[16..20].try_into().unwrap()) & 2 == 0
        {
            return Err(Error::Invalid("RPC request packet was overwritten"));
        }
        if c.command == wire::CMD_RPC_BIND {
            for (offset, value) in [(20, at(40)), (24, at(44)), (36, at(36))] {
                cd[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        cd[..4].fill(0);
        let rid = u32::from_le_bytes(request[16..20].try_into().unwrap()) & !2;
        request[16..20].copy_from_slice(&rid.to_le_bytes());
        request[24..28].fill(0);
        write(memory, c.address, &cd)?;
        write(memory, packet_address(c.slot), &request)?;
        self.clients.get_mut(&key).unwrap().ended = true;
        Ok(EndResult {
            wake_threads: self.finish_clients(),
        })
    }
}
