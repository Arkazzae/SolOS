//! VU0/VU1 functional interpreters. VF dependencies stall; flags, Q and P
//! complete on distinct pipelines. XGKICK returns a byte offset for host GIF.
//! References (encodings and behaviour, no incorporated implementation):
//! https://psi-rockin.github.io/ps2tek/index.html#eevectorunitsvus
//! https://github.com/PCSX2/pcsx2/blob/master/pcsx2/VUops.cpp
//! https://github.com/ARMSX2/ARMSX2/tree/master/tests/ctest/core/recompilers
//! https://github.com/unknownbrackets/ps2autotests/tree/master/tests/vu
//! VU0 peer-register accesses and branches in delay slots fail explicitly.
//! VIF/GIF bus arbitration is the responsibility of the host device scheduler.
//! EFU polynomials use integer FMAC/SRT stages; their transcendental edge cases
//! still need a wider independent hardware corpus.
#[path = "vu/float.rs"]
mod float;
use float::{Op, SIGN};
use std::{collections::VecDeque, fmt};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Effects {
    pub cycles: u32,
    pub stopped: bool,
    pub interrupt: bool,
    pub interlock: bool,
    pub xgkick: Option<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VuError {
    UnsupportedInstruction { instruction: u32, upper: bool },
    InvalidProgramCounter { pc: u32 },
    CodeOutOfBounds { pc: u32 },
    DataOutOfBounds { address: u32 },
    PeerRegisterWindow { address: u32 },
    DataRequired,
    BranchInDelaySlot { pc: u32 },
    Busy,
    NotRunning,
}
impl fmt::Display for VuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedInstruction { instruction, upper } => write!(
                f,
                "unsupported VU {} instruction {instruction:#010x}",
                if *upper { "upper" } else { "lower" }
            ),
            Self::InvalidProgramCounter { pc } => write!(f, "unaligned VU PC {pc:#x}"),
            Self::CodeOutOfBounds { pc } => {
                write!(f, "VU instruction outside micro memory at {pc:#x}")
            }
            Self::DataOutOfBounds { address } => {
                write!(f, "VU data outside supplied memory at {address:#x}")
            }
            Self::PeerRegisterWindow { address } => write!(
                f,
                "VU0 peer register window at {address:#x} requires a VU1 bridge"
            ),
            Self::DataRequired => f.write_str("VU instruction requires data memory"),
            Self::BranchInDelaySlot { pc } => {
                write!(f, "VU branch in a delay slot at {pc:#x} is not implemented")
            }
            Self::Busy => f.write_str("VU is executing a microprogram"),
            Self::NotRunning => f.write_str("VU has no running microprogram"),
        }
    }
}
impl std::error::Error for VuError {}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Scalar {
    ready: u64,
    bits: u32,
    flags: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum FlagValue {
    Mac { mac: u32, status: u32, sticky: u32 },
    Clip(u32),
    Sticky(u32),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Flag {
    ready: u64,
    value: FlagValue,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ViWrite {
    register: usize,
    old: u16,
    expires: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ViHistory {
    register: usize,
    old: u16,
    cycle: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Vu {
    pub vf: [u128; 32],
    pub vi: [u32; 32],
    pub acc: [u32; 4],
    unit: usize,
    pc: u32,
    active: bool,
    cycle: u64,
    branch: Option<u32>,
    end_pending: bool,
    q: Option<Scalar>,
    p: Option<Scalar>,
    flags: VecDeque<Flag>,
    vf_writes: [u128; 4],
    vi_write: Option<ViWrite>,
    vi_history: [Option<ViHistory>; 3],
    vi_load_ready: [u64; 16],
    clip_work: u32,
    top: u16,
    itop: u16,
}
impl Default for Vu {
    fn default() -> Self {
        Self::new(0)
    }
}
fn fields(w: u32) -> (usize, usize, usize, u32) {
    (
        ((w >> 16) & 31) as usize,
        ((w >> 11) & 31) as usize,
        ((w >> 6) & 31) as usize,
        (w >> 21) & 15,
    )
}
fn lanes(bits: u128) -> [u32; 4] {
    std::array::from_fn(|i| (bits >> (i * 32)) as u32)
}
fn vector(v: [u32; 4]) -> u128 {
    v.iter()
        .enumerate()
        .fold(0, |a, (i, v)| a | (u128::from(*v) << (i * 32)))
}
fn selected(mask: u32, lane: usize) -> bool {
    mask & (8 >> lane) != 0
}
fn signed11(word: u32) -> i32 {
    ((word << 21) as i32) >> 21
}
fn subop(w: u32) -> u32 {
    ((w >> 4) & 0x7c) | (w & 3)
}
fn unsupported(w: u32, upper: bool) -> VuError {
    VuError::UnsupportedInstruction {
        instruction: w,
        upper,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DataTarget {
    Memory(usize),
    PeerVector(usize),
    PeerInteger(usize),
}

// Each VF occupies one nibble, in the same lane order as the instruction.
// Both halves of a pair read before either writes.
fn vf_mask(index: usize, mask: u32) -> u128 {
    u128::from(mask) << (index * 4)
}

#[derive(Clone, Copy, Default)]
enum Wait {
    #[default]
    None,
    Q,
    P,
    Branch,
    Compare,
}

#[derive(Clone, Copy, Default)]
struct Inputs {
    vf: u128,
    wait: Wait,
}

// VIF MPG and the EE can replace microcode. Match the entire pair on every
// fetch, so even a partial write takes effect on the next visit to this PC.
#[derive(Clone, Copy, Default)]
pub(crate) struct Pair {
    vf: u128,
    wait: Wait,
    words: u64,
    valid: bool,
    skip_lower: bool,
    // The operation fits in the padding beside Wait. A VIF write that
    // changes either opcode expires this field along with the read masks.
    arithmetic: Option<(Op, Source)>,
}

impl Vu {
    pub fn new(index: usize) -> Self {
        assert!(index < 2);
        let mut unit = Self {
            vf: [0; 32],
            vi: [0; 32],
            acc: [0; 4],
            unit: index,
            pc: 0,
            active: false,
            cycle: 0,
            branch: None,
            end_pending: false,
            q: None,
            p: None,
            flags: VecDeque::new(),
            vf_writes: [0; 4],
            vi_write: None,
            vi_history: [None; 3],
            vi_load_ready: [0; 16],
            clip_work: 0,
            top: 0,
            itop: 0,
        };
        unit.vf[0] = u128::from(0x3f80_0000u32) << 96;
        unit.vi[20] = 0x3f80_0000;
        unit
    }
    fn address_mask(&self) -> u32 {
        if self.unit == 0 { 0xfff } else { 0x3fff }
    }
    pub fn vector(&self, index: usize) -> u128 {
        if index == 0 {
            u128::from(0x3f80_0000u32) << 96
        } else {
            self.vf[index]
        }
    }
    pub fn set_vector(&mut self, index: usize, value: u128) {
        if index != 0 {
            self.vf[index] = value;
        }
    }
    pub fn control(&self, index: usize) -> u32 {
        match index {
            0 => 0,
            1..=15 => self.vi[index] & 0xffff,
            20 => self.vi[20] & 0x7f_ffff,
            _ => self.vi[index],
        }
    }
    pub fn set_control(&mut self, index: usize, value: u32) -> Result<(), &'static str> {
        self.vi[index] = match index {
            0 | 17 | 26 | 29 => return Ok(()),
            1..=15 => value & 0xffff,
            16 => value & 0xfff,
            18 => {
                self.clip_work = value & 0xff_ffff;
                self.clip_work
            }
            20 => 0x3f80_0000 | (value & 0x7f_ffff),
            28 => value & 0xc0c,
            _ => value,
        };
        Ok(())
    }
    pub fn set_vif_pointers(&mut self, top: u16, itop: u16) {
        self.top = top;
        self.itop = itop;
    }
    pub fn running(&self) -> bool {
        self.active
    }
    pub fn pc(&self) -> u32 {
        self.pc
    }
    pub fn cycles(&self) -> u64 {
        self.cycle
    }
    pub fn start_micro(&mut self, byte_pc: u32) -> Result<(), VuError> {
        if byte_pc & 7 != 0 {
            return Err(VuError::InvalidProgramCounter { pc: byte_pc });
        }
        if self.active {
            return Err(VuError::Busy);
        }
        self.pc = byte_pc & self.address_mask();
        self.vi[26] = self.pc / 8;
        self.active = true;
        self.vi[29] |= 1;
        self.branch = None;
        self.end_pending = false;
        Ok(())
    }
    pub fn reset_execution(&mut self) {
        self.active = false;
        self.pc = 0;
        self.branch = None;
        self.end_pending = false;
        self.q = None;
        self.p = None;
        self.flags.clear();
        self.vf_writes = [0; 4];
        self.vi_write = None;
        self.vi_history = [None; 3];
        self.vi_load_ready = [self.cycle; 16];
        self.clip_work = 0;
        for i in [16, 17, 18, 26, 29] {
            self.vi[i] = 0;
        }
    }
    /// Advance time without issuing instructions. Reads of Q/P before completion
    /// return their previous architectural values; WAIT instructions retire them.
    #[inline]
    pub fn advance(&mut self, cycles: u32) {
        let target = self.cycle.saturating_add(u64::from(cycles));
        if let Some(p) = self.p.filter(|p| p.ready <= target) {
            self.vi[23] = p.bits;
            self.p = None;
        }
        // Q updates STATUS before any MAC or sticky flags due at the
        // same cycle. P has a separate destination and no status flags.
        if let Some(q) = self.q.filter(|q| q.ready <= target) {
            self.retire_flags(q.ready - 1);
            self.vi[22] = q.bits;
            self.vi[16] = (self.vi[16] & !0x30) | q.flags | (q.flags << 6);
            self.q = None;
        }
        self.retire_flags(target);
        // A VF write has a four-cycle latency. Reuse its slot as soon
        // as the result is available, even when a stall skips cycles.
        if cycles == 1 {
            self.vf_writes[target as usize & 3] = 0;
        } else if cycles >= 4 {
            self.vf_writes = [0; 4];
        } else {
            for c in 1..=cycles {
                self.vf_writes[((self.cycle as usize & 3) + c as usize) & 3] = 0;
            }
        }
        self.cycle = target;
        if self.vi_write.is_some_and(|w| w.expires <= self.cycle) {
            self.vi_write = None;
        }
    }
    fn retire_flags(&mut self, through: u64) {
        while self.flags.front().is_some_and(|f| f.ready <= through) {
            match self.flags.pop_front().unwrap().value {
                FlagValue::Mac {
                    mac,
                    status,
                    sticky,
                } => {
                    self.vi[17] = mac;
                    self.vi[16] = (self.vi[16] & 0xff0) | status | ((status | sticky) << 6);
                }
                FlagValue::Clip(value) => self.vi[18] = value,
                FlagValue::Sticky(value) => self.vi[16] = (self.vi[16] & 0x3f) | value,
            }
        }
    }
    fn until(&mut self, time: u64) {
        if time > self.cycle {
            self.advance((time - self.cycle).min(u64::from(u32::MAX)) as u32);
        }
    }
    fn queue(&mut self, value: FlagValue) {
        self.flags.push_back(Flag {
            ready: self.cycle + 4,
            value,
        });
    }
    fn write_vf(&mut self, index: usize, value: [u32; 4], mask: u32) {
        if index == 0 {
            return;
        }
        self.vf_writes[self.cycle as usize & 3] |= vf_mask(index, mask);
        if mask == 15 {
            self.vf[index] = vector(value);
            return;
        }
        // The instruction mask is XYZW with X the high bit, whereas the
        // packed register has X at the least significant end.
        const LANES: [u128; 16] = {
            let mut table = [0; 16];
            let mut m = 0;
            while m < 16 {
                let mut lane = 0;
                while lane < 4 {
                    if m & (8 >> lane) != 0 {
                        table[m] |= (u32::MAX as u128) << (lane * 32);
                    }
                    lane += 1;
                }
                m += 1;
            }
            table
        };
        let enabled = LANES[mask as usize];
        self.vf[index] = (self.vf[index] & !enabled) | (vector(value) & enabled);
    }
    fn read_vi(&self, index: usize) -> u16 {
        if index & 15 == 0 {
            0
        } else {
            self.vi[index & 15] as u16
        }
    }
    fn branch_vi(&self, index: usize) -> u16 {
        let index = index & 15;
        if let Some(w) = self
            .vi_write
            .filter(|w| w.register == index && w.expires > self.cycle)
        {
            w.old
        } else {
            self.read_vi(index)
        }
    }
    fn write_vi(&mut self, index: usize, value: u16) {
        let index = index & 15;
        if index == 0 {
            return;
        }
        let current = self.read_vi(index);
        let old = self
            .vi_history
            .iter()
            .rev()
            .flatten()
            .find(|w| w.register == index && self.cycle.saturating_sub(w.cycle) <= 3)
            .map_or(current, |w| w.old);
        self.vi_history[2] = self.vi_history[1];
        self.vi_history[1] = self.vi_history[0];
        self.vi_history[0] = Some(ViHistory {
            register: index,
            old: current,
            cycle: self.cycle,
        });
        self.vi_write = Some(ViWrite {
            register: index,
            old,
            expires: self.cycle + 2,
        });
        self.vi[index] = u32::from(value);
    }
    fn write_vi_direct(&mut self, index: usize, value: u16) {
        if index & 15 != 0 {
            self.vi[index & 15] = u32::from(value);
        }
    }
    #[inline]
    fn wait_inputs(&mut self, inputs: Inputs, lower: u32) {
        let c = self.cycle as usize & 3;
        let (ft, fs, _, _) = fields(lower);
        let other = match inputs.wait {
            Wait::None => 0,
            Wait::Q => self.q.map_or(0, |q| q.ready),
            Wait::P => self.p.map_or(0, |p| p.ready.saturating_sub(1)),
            Wait::Branch => self.vi_load_ready[fs & 15],
            Wait::Compare => self.vi_load_ready[fs & 15].max(self.vi_load_ready[ft & 15]),
        };
        // Most recent producer wins. Only writes issued in the preceding
        // three cycles can still stall this pair.
        let delay = if self.vf_writes[(c + 3) & 3] & inputs.vf != 0 {
            3
        } else if self.vf_writes[(c + 2) & 3] & inputs.vf != 0 {
            2
        } else {
            u64::from(self.vf_writes[(c + 1) & 3] & inputs.vf != 0)
        };
        self.until(other.max(self.cycle + delay));
    }
    pub fn execute_macro(&mut self, instruction: u32) -> Result<Effects, VuError> {
        self.execute_macro_with_data(instruction, &mut [])
    }
    pub fn execute_macro_with_data(&mut self, w: u32, data: &mut [u8]) -> Result<Effects, VuError> {
        self.execute_macro_with_peer(w, data, None)
    }
    pub fn execute_macro_with_peer(
        &mut self,
        w: u32,
        data: &mut [u8],
        mut peer: Option<&mut Vu>,
    ) -> Result<Effects, VuError> {
        if self.active {
            return Err(VuError::Busy);
        }
        if w >> 26 != 18 || (w >> 21) & 31 < 16 {
            return Err(unsupported(w, true));
        }
        let begin = self.cycle;
        let mut e = Effects::default();
        let op = w & 63;
        if op == 0x38 || op == 0x39 {
            let address = if op == 0x38 {
                ((w >> 6) & 0x7fff) * 8
            } else {
                self.vi[27].wrapping_mul(8)
            };
            self.start_micro(address)?;
        } else if (0x30..=0x35).contains(&op) || op >= 0x3c && subop(w) >= 0x30 {
            if op >= 0x3c && subop(w) > 0x43 {
                return Err(unsupported(w, false));
            }
            let lower = 0x8000_0000 | (w & 0x01ff_ffff);
            let inputs = self.lower_inputs(lower)?;
            // Lower instructions can still fault on a memory or peer
            // access after waiting for their operands. Only these need
            // to snapshot the pipelines and pending flags for rollback.
            let saved = self.clone();
            let saved_peer = peer.as_deref().cloned();
            self.wait_inputs(inputs, lower);
            let source = self.lower_sources(lower);
            if let Err(error) = self.lower(lower, data, peer.as_deref_mut(), source, &mut e) {
                *self = saved;
                if let (Some(peer), Some(saved_peer)) = (peer, saved_peer) {
                    *peer = saved_peer;
                }
                return Err(error);
            }
        } else {
            // As in decode_pair, upper_inputs rejects every unsupported
            // encoding before any stall or flag retirement can occur.
            self.wait_inputs(
                Inputs {
                    vf: Self::upper_inputs(w)?.0,
                    wait: Wait::None,
                },
                0,
            );
            self.upper(w, decode_arithmetic(w))?;
        }
        self.advance(1);
        e.cycles = (self.cycle - begin) as u32;
        Ok(e)
    }
    // Lower reads see the two input registers before the parallel upper write.
    fn lower_sources(&self, lower: u32) -> [u128; 2] {
        let (ft, fs, _, _) = fields(lower);
        [self.vector(fs), self.vector(ft)]
    }
    pub fn step_micro(&mut self, code: &[u8], data: &mut [u8]) -> Result<Effects, VuError> {
        self.step_micro_with_peer(code, data, None)
    }
    pub fn step_micro_with_peer(
        &mut self,
        code: &[u8],
        data: &mut [u8],
        mut peer: Option<&mut Vu>,
    ) -> Result<Effects, VuError> {
        if !self.active {
            return Err(VuError::NotRunning);
        }
        // VU1 has no peer window. With its full 16 KiB data memory, all
        // addresses wrap in bounds. Both opcodes are checked before we
        // advance time, leaving only a branch in a delay slot able to
        // fault after issue. Keep rollback for those pairs and for VU0.
        // All branch lower opcodes are in 0x20..=0x2f (bits 31:25).
        let nested_branch = self.branch.is_some()
            && code
                .get(self.pc as usize + 3)
                .is_some_and(|b| b & 0xe0 == 0x40);
        if self.unit == 1 && data.len() >= 0x4000 && !nested_branch {
            return self.micro_inner(code, data, peer);
        }
        let saved = self.clone();
        let saved_peer = peer.as_deref().cloned();
        match self.micro_inner(code, data, peer.as_deref_mut()) {
            Ok(e) => Ok(e),
            Err(e) => {
                *self = saved;
                if let (Some(peer), Some(saved_peer)) = (peer, saved_peer) {
                    *peer = saved_peer;
                }
                Err(e)
            }
        }
    }
    fn micro_inner(
        &mut self,
        code: &[u8],
        data: &mut [u8],
        peer: Option<&mut Vu>,
    ) -> Result<Effects, VuError> {
        let pc = self.pc as usize;
        let bytes = code
            .get(pc..pc + 8)
            .ok_or(VuError::CodeOutOfBounds { pc: self.pc })?;
        let words = u64::from_le_bytes(bytes.try_into().unwrap());
        let pair = self.decode_pair(words)?;
        self.issue(pair, data, peer)
    }

    #[inline(always)]
    pub(crate) fn step_cached(
        &mut self,
        code: &[u8],
        data: &mut [u8],
        cache: &mut [Pair],
    ) -> Result<Effects, VuError> {
        if self.unit != 1 {
            return self.step_micro(code, data);
        }
        debug_assert!(self.active && data.len() == 0x4000);
        let pc = self.pc as usize;
        let words = u64::from_le_bytes(code[pc..pc + 8].try_into().unwrap());
        // Keep the rollback path when a branch in a delay slot can fault.
        if self.branch.is_some() && words as u32 & 0xe000_0000 == 0x4000_0000 {
            return self.step_micro(code, data);
        }
        let slot = &mut cache[pc >> 3];
        if !slot.valid || slot.words != words {
            *slot = self.decode_pair(words)?;
        }
        self.issue(*slot, data, None)
    }

    fn decode_pair(&self, words: u64) -> Result<Pair, VuError> {
        let lower = words as u32;
        let upper = (words >> 32) as u32;
        let (vf, dest) = Self::upper_inputs(upper)?;
        let skip_lower = upper >> 31 != 0
            || lower == 0x8000_033c
            || (upper & 0x7ff == 0x1ff && lower >> 25 == 0x11)
            || dest.is_some_and(|d| d != 0 && self.lower_destination(lower) == Some(d));
        let mut inputs = if skip_lower {
            Inputs::default()
        } else {
            self.lower_inputs(lower)?
        };
        inputs.vf |= vf;
        Ok(Pair {
            words,
            vf: inputs.vf,
            wait: inputs.wait,
            valid: true,
            skip_lower,
            arithmetic: decode_arithmetic(upper),
        })
    }

    #[inline(always)]
    fn issue(
        &mut self,
        pair: Pair,
        data: &mut [u8],
        peer: Option<&mut Vu>,
    ) -> Result<Effects, VuError> {
        let begin = self.cycle;
        let lower = pair.words as u32;
        let upper = (pair.words >> 32) as u32;
        self.wait_inputs(
            Inputs {
                vf: pair.vf,
                wait: pair.wait,
            },
            lower,
        );
        // LQ reads only a VI base, so it needs no snapshot of the old VF pair.
        let load = !pair.skip_lower && lower >> 25 == 0 && self.unit == 1 && data.len() == 0x4000;
        let source = if pair.skip_lower || load {
            [0; 2]
        } else {
            self.lower_sources(lower)
        };
        let pending_branch = self.branch.take();
        let ending = self.end_pending;
        self.end_pending = upper & (1 << 30) != 0;
        let mut e = Effects::default();
        if upper & 0x7ff != 0x2ff {
            self.upper(upper, pair.arithmetic)?;
        }
        if upper >> 31 != 0 {
            self.vi[21] = lower;
        } else if load {
            let (ft, fs, _, mask) = fields(lower);
            let address = self.read_vi(fs).wrapping_add(signed11(lower) as u16) as usize & 1023;
            let value = self.load_quad(DataTarget::Memory(address * 16), data, None);
            self.write_vf(ft, value, mask);
        } else if !pair.skip_lower {
            self.lower(lower, data, peer, source, &mut e)?;
        }
        if pending_branch.is_some() && self.branch.is_some() {
            return Err(VuError::BranchInDelaySlot { pc: self.pc });
        }
        self.pc = pending_branch.unwrap_or(self.pc.wrapping_add(8)) & self.address_mask();
        self.vi[26] = self.pc / 8;
        e.interlock = upper & (1 << 29) != 0 && self.unit == 0;
        let d =
            upper & (1 << 28) != 0 && self.vi[28] & (if self.unit == 0 { 4 } else { 0x400 }) != 0;
        let t =
            upper & (1 << 27) != 0 && self.vi[28] & (if self.unit == 0 { 8 } else { 0x800 }) != 0;
        self.advance(1);
        if ending || d || t {
            self.active = false;
            self.vi[29] &= !1;
            self.vi[29] |= (u32::from(d) << 1) | (u32::from(t) << 2);
            self.end_pending = false;
            self.branch = None;
            e.stopped = true;
            e.interrupt = d || t;
            let flags = self.flags.back().map_or(0, |f| f.ready);
            self.until(
                flags
                    .max(self.q.map_or(0, |q| q.ready))
                    .max(self.p.map_or(0, |p| p.ready)),
            );
        }
        e.cycles = (self.cycle - begin) as u32;
        Ok(e)
    }
    // Decode the destination and both read masks together. A broadcast reads
    // just the selected FT component, and scalar I/Q operations read no FT.
    fn upper_inputs(w: u32) -> Result<(u128, Option<usize>), VuError> {
        let (ft, fs, fd, mask) = fields(w);
        let primary = w & 63;
        let (op, dest) = if primary <= 0x2f {
            (primary, Some(fd))
        } else if primary >= 0x3c {
            let sub = subop(w);
            match sub {
                0x10..=0x17 | 0x1d => return Ok((vf_mask(fs, mask), Some(ft))),
                0x1f => return Ok((vf_mask(fs, 14) | vf_mask(ft, 1), None)),
                0x2f => return Ok((0, None)),
                0..=0xf | 0x18..=0x1c | 0x1e | 0x20..=0x2a | 0x2c..=0x2e => (sub, None),
                _ => return Err(unsupported(w, true)),
            }
        } else {
            return Err(unsupported(w, true));
        };
        let (fs_mask, ft_mask) = match op {
            0..=0x1b => (mask, 8 >> (op & 3)),
            0x1c..=0x27 => return Ok((vf_mask(fs, mask), dest)),
            0x2e => {
                // Both cross products read XYZ. OPMSUB also waits for
                // the explicitly selected lanes in the primary encoding.
                let xyz = if primary == 0x2e { mask | 14 } else { 14 };
                (xyz, xyz)
            }
            _ => (mask, mask),
        };
        Ok((vf_mask(fs, fs_mask) | vf_mask(ft, ft_mask), dest))
    }
    fn upper(&mut self, w: u32, arithmetic: Option<(Op, Source)>) -> Result<(), VuError> {
        let (ft, fs, fd, mask) = fields(w);
        let primary = w & 63;
        let sub = if primary >= 0x3c { subop(w) } else { primary };
        let to_acc = primary >= 0x3c;
        if to_acc {
            match sub {
                0x10..=0x17 => {
                    let scale = [0, 4, 12, 15][(sub & 3) as usize];
                    let a = lanes(self.vector(fs));
                    self.write_vf(
                        ft,
                        a.map(|v| {
                            if sub < 0x14 {
                                float::itof(v, scale)
                            } else {
                                float::ftoi(v, scale)
                            }
                        }),
                        mask,
                    );
                    return Ok(());
                }
                0x1d => {
                    self.write_vf(ft, lanes(self.vector(fs)).map(|v| v & !SIGN), mask);
                    return Ok(());
                }
                0x1f => {
                    let a = lanes(self.vector(fs));
                    let bound = lanes(self.vector(ft))[3] & !SIGN;
                    let bound = if bound & 0x7f80_0000 == 0 {
                        0x007f_ffff
                    } else {
                        bound
                    };
                    let mut clip = 0;
                    for (i, a) in a.iter().enumerate().take(3) {
                        clip |= u32::from((*a as i32) > (bound as i32)) << (i * 2);
                        clip |= u32::from(((*a ^ SIGN) as i32) > (bound as i32)) << (i * 2 + 1);
                    }
                    self.clip_work = ((self.clip_work << 6) | clip) & 0xff_ffff;
                    self.queue(FlagValue::Clip(self.clip_work));
                    return Ok(());
                }
                0x2f => return Ok(()),
                _ => {}
            }
        }
        let a = lanes(self.vector(fs));
        let b = lanes(self.vector(ft));
        let old_acc = self.acc;
        let mut result = [0; 4];
        let mut mac = 0;
        let mut sticky = 0;
        // A broadcast, a scalar read or a cross-product permutation is
        // shared by the whole operation. Keep the four lane inputs fixed
        // even when FT is also the destination.
        let (op, lhs, rhs, write_mask) = if sub == 0x2e {
            let yzx = |v: [u32; 4]| [v[1], v[2], v[0], 0];
            let zxy = |v: [u32; 4]| [v[2], v[0], v[1], 0];
            if to_acc {
                (Op::Mul, yzx(a), zxy(b), mask & 14)
            } else {
                (Op::Msub, zxy(a), yzx(b), mask & 14)
            }
        } else {
            let (op, source) = arithmetic.ok_or_else(|| unsupported(w, true))?;
            let rhs = match source {
                Source::Vector => b,
                Source::Broadcast(c) => [b[c as usize]; 4],
                Source::Q => [self.vi[22]; 4],
                Source::I => [self.vi[21]; 4],
            };
            (op, a, rhs, mask)
        };
        for i in 0..4 {
            if !selected(write_mask, i) {
                continue;
            }
            let (r, extra) = float::arithmetic(op, lhs[i], rhs[i], old_acc[i]);
            result[i] = r.bits;
            sticky |= extra;
            // Each flag has its own nibble in MAC, with X in the high bit.
            let lane = u32::from(r.bits & !SIGN == 0 || r.underflow)
                | ((r.bits >> 31) << 4)
                | (u32::from(r.underflow) << 8)
                | (u32::from(r.overflow) << 12);
            mac |= lane << (3 - i);
        }
        if to_acc {
            for (i, value) in result.iter().enumerate() {
                if selected(write_mask, i) {
                    self.acc[i] = *value;
                }
            }
        } else {
            self.write_vf(fd, result, write_mask);
        }
        if !matches!(op, Op::Max | Op::Min) {
            let status = u32::from(mac & 15 != 0)
                | (u32::from(mac & 0xf0 != 0) << 1)
                | (u32::from(mac & 0xf00 != 0) << 2)
                | (u32::from(mac & 0xf000 != 0) << 3);
            self.queue(FlagValue::Mac {
                mac,
                status,
                sticky,
            });
        }
        Ok(())
    }
    fn lower_destination(&self, w: u32) -> Option<usize> {
        let (ft, _, _, _) = fields(w);
        if w >> 25 == 0 {
            return Some(ft);
        }
        if w >> 25 == 0x40
            && w & 63 >= 0x3c
            && matches!(
                subop(w),
                0x30 | 0x31 | 0x34 | 0x36 | 0x3d | 0x40 | 0x41 | 0x64
            )
        {
            Some(ft)
        } else {
            None
        }
    }
    fn lower_inputs(&self, w: u32) -> Result<Inputs, VuError> {
        let (ft, fs, _, mask) = fields(w);
        let primary = w >> 25;
        let mut inputs = Inputs::default();
        match primary {
            1 => inputs.vf |= vf_mask(fs, mask),
            0
            | 4
            | 5
            | 8
            | 9
            | 0x10..=0x18
            | 0x1a..=0x1c
            | 0x20
            | 0x21
            | 0x24
            | 0x25
            | 0x28
            | 0x29
            | 0x2c..=0x2f => {}
            0x40 => {
                let op = w & 63;
                if matches!(op, 0x30 | 0x31 | 0x32 | 0x34 | 0x35) {
                    return Ok(inputs);
                }
                if op < 0x3c {
                    return Err(unsupported(w, false));
                }
                match subop(w) {
                    0x30 => inputs.vf |= vf_mask(fs, mask),
                    0x31 => {
                        let rotated = (mask >> 1) | ((mask << 3) & 8);
                        inputs.vf |= vf_mask(fs, rotated);
                    }
                    0x34 | 0x36 | 0x3d | 0x3e | 0x3f | 0x41 | 0x64 | 0x68 | 0x69 | 0x6c => {}
                    0x35 | 0x37 => inputs.vf |= vf_mask(fs, mask),
                    0x38..=0x3a => {
                        inputs.wait = Wait::Q;
                        if subop(w) != 0x39 {
                            inputs.vf |= vf_mask(fs, 8 >> ((w >> 21) & 3));
                        }
                        inputs.vf |= vf_mask(ft, 8 >> ((w >> 23) & 3));
                    }
                    0x3b => inputs.wait = Wait::Q,
                    0x3c | 0x42 | 0x43 => inputs.vf |= vf_mask(fs, 8 >> ((w >> 21) & 3)),
                    0x40 => {}
                    0x70..=0x76 | 0x78..=0x7a | 0x7c..=0x7e => {
                        if self.unit == 0 {
                            return Err(unsupported(w, false));
                        }
                        inputs.wait = Wait::P;
                        inputs.vf |= vf_mask(fs, 15);
                    }
                    0x7b => {
                        if self.unit == 0 {
                            return Err(unsupported(w, false));
                        }
                        inputs.wait = Wait::P;
                    }
                    _ => return Err(unsupported(w, false)),
                }
            }
            _ => return Err(unsupported(w, false)),
        }
        inputs.wait = match primary {
            0x24 | 0x25 | 0x2c..=0x2f => Wait::Branch,
            0x28 | 0x29 => Wait::Compare,
            _ => inputs.wait,
        };
        Ok(inputs)
    }
    fn data_address(
        &self,
        qword: u16,
        data: &[u8],
        peer: Option<&Vu>,
    ) -> Result<DataTarget, VuError> {
        let address = u32::from(qword) * 16;
        if self.unit == 0 && address & 0x4000 != 0 {
            if peer.is_none() {
                return Err(VuError::PeerRegisterWindow { address });
            }
            let reg_offset = address & 0x3ff;
            return if reg_offset < 0x200 {
                Ok(DataTarget::PeerVector((reg_offset >> 4) as usize))
            } else {
                Ok(DataTarget::PeerInteger(
                    ((reg_offset - 0x200) >> 4) as usize,
                ))
            };
        }
        if data.is_empty() {
            return Err(VuError::DataRequired);
        }
        let address = address & self.address_mask();
        if address as usize + 16 > data.len() {
            return Err(VuError::DataOutOfBounds { address });
        }
        Ok(DataTarget::Memory(address as usize))
    }
    fn load_quad(&self, target: DataTarget, data: &[u8], peer: Option<&Vu>) -> [u32; 4] {
        match target {
            DataTarget::Memory(address) => lanes(u128::from_le_bytes(
                data[address..address + 16].try_into().unwrap(),
            )),
            DataTarget::PeerVector(reg) => {
                lanes(peer.expect("peer required for PeerVector").vector(reg))
            }
            DataTarget::PeerInteger(reg) => {
                let val = peer.expect("peer required for PeerInteger").control(reg);
                [val, 0, 0, 0]
            }
        }
    }
    fn store_quad(
        &self,
        target: DataTarget,
        data: &mut [u8],
        peer: Option<&mut Vu>,
        value: [u32; 4],
        mask: u32,
    ) {
        match target {
            DataTarget::Memory(address) => {
                for i in 0..4 {
                    if selected(mask, i) {
                        data[address + i * 4..address + i * 4 + 4]
                            .copy_from_slice(&value[i].to_le_bytes());
                    }
                }
            }
            DataTarget::PeerVector(reg) => {
                if let Some(peer) = peer {
                    let mut cur = lanes(peer.vector(reg));
                    for i in 0..4 {
                        if selected(mask, i) {
                            cur[i] = value[i];
                        }
                    }
                    peer.set_vector(reg, vector(cur));
                }
            }
            DataTarget::PeerInteger(reg) => {
                if let Some(peer) = peer
                    && selected(mask, 0)
                {
                    let _ = peer.set_control(reg, value[0]);
                }
            }
        }
    }
    fn lower(
        &mut self,
        w: u32,
        data: &mut [u8],
        mut peer: Option<&mut Vu>,
        [vs, vt]: [u128; 2],
        e: &mut Effects,
    ) -> Result<(), VuError> {
        let (ft, fs, fd, mask) = fields(w);
        let primary = w >> 25;
        let is = fs & 15;
        let it = ft & 15;
        let id = fd & 15;
        match primary {
            0 | 1 | 4 | 5 => {
                if (primary == 0 && (ft == 0 || mask == 0))
                    || (primary == 4 && it == 0)
                    || ((primary == 1 || primary == 5) && mask == 0)
                {
                    return Ok(());
                }
                let base = if primary == 1 { it } else { is };
                let target = self.data_address(
                    self.read_vi(base).wrapping_add(signed11(w) as u16),
                    data,
                    peer.as_deref(),
                )?;
                match primary {
                    0 => self.write_vf(ft, self.load_quad(target, data, peer.as_deref()), mask),
                    1 => self.store_quad(target, data, peer, lanes(vs), mask),
                    4 => {
                        let v = self.load_quad(target, data, peer.as_deref());
                        self.write_vi(it, v[ilw_lane(mask)] as u16);
                        self.vi_load_ready[it] = self.cycle + 4;
                    }
                    _ => {
                        self.store_quad(target, data, peer, [u32::from(self.read_vi(it)); 4], mask)
                    }
                }
            }
            8 | 9 => {
                let imm = (((w >> 10) & 0x7800) | (w & 0x7ff)) as u16;
                self.write_vi(
                    it,
                    if primary == 8 {
                        self.read_vi(is).wrapping_add(imm)
                    } else {
                        self.read_vi(is).wrapping_sub(imm)
                    },
                );
            }
            0x10 => self.write_vi_direct(1, u16::from(self.vi[18] == w & 0xff_ffff)),
            0x11 => {
                self.clip_work = w & 0xff_ffff;
                self.queue(FlagValue::Clip(self.clip_work));
            }
            0x12 => self.write_vi_direct(1, u16::from(self.vi[18] & (w & 0xff_ffff) != 0)),
            0x13 => {
                self.write_vi_direct(1, u16::from((self.vi[18] | (w & 0xff_ffff)) == 0xff_ffff))
            }
            0x14..=0x17 => {
                let imm = ((w >> 10) & 0x800) | (w & 0x7ff);
                let status = self.vi[16] & 0xfff;
                match primary {
                    0x14 => self.write_vi_direct(it, u16::from(status == imm)),
                    0x15 => self.queue(FlagValue::Sticky(imm & 0xfc0)),
                    0x16 => self.write_vi_direct(it, (status & imm) as u16),
                    _ => self.write_vi_direct(it, (status | imm) as u16),
                }
            }
            0x18 | 0x1a | 0x1b => {
                let a = self.vi[17] & 0xffff;
                let b = u32::from(self.read_vi(is));
                self.write_vi_direct(
                    it,
                    match primary {
                        0x18 => u16::from(a == b),
                        0x1a => (a & b) as u16,
                        _ => (a | b) as u16,
                    },
                );
            }
            0x1c => self.write_vi_direct(it, (self.vi[18] & 0xfff) as u16),
            0x20 | 0x21 | 0x24 | 0x25 | 0x28 | 0x29 | 0x2c..=0x2f => {
                let a = if primary >= 0x28 {
                    self.branch_vi(is)
                } else {
                    self.read_vi(is)
                };
                let b = self.branch_vi(it);
                let taken = match primary {
                    0x28 => a == b,
                    0x29 => a != b,
                    0x2c => (a as i16) < 0,
                    0x2d => (a as i16) > 0,
                    0x2e => (a as i16) <= 0,
                    0x2f => (a as i16) >= 0,
                    _ => true,
                };
                if primary == 0x21 || primary == 0x25 {
                    self.write_vi_direct(it, ((self.pc + 16) / 8) as u16);
                }
                if taken {
                    self.branch = Some(
                        (if primary == 0x24 || primary == 0x25 {
                            u32::from(a) * 8
                        } else {
                            self.pc
                                .wrapping_add(8)
                                .wrapping_add((signed11(w) * 8) as u32)
                        }) & self.address_mask(),
                    );
                }
            }
            0x40 => {
                let op = w & 63;
                if matches!(op, 0x30 | 0x31 | 0x32 | 0x34 | 0x35) {
                    let a = self.read_vi(is);
                    let b = self.read_vi(it);
                    if op == 0x32 {
                        self.write_vi(it, a.wrapping_add(((w << 21) as i32 >> 27) as u16));
                    } else {
                        self.write_vi(
                            id,
                            match op {
                                0x30 => a.wrapping_add(b),
                                0x31 => a.wrapping_sub(b),
                                0x34 => a & b,
                                _ => a | b,
                            },
                        );
                    }
                    return Ok(());
                }
                let sub = subop(w);
                let a = lanes(vs);
                let fsf = ((w >> 21) & 3) as usize;
                let ftf = ((w >> 23) & 3) as usize;
                match sub {
                    0x30 => self.write_vf(ft, a, mask),
                    0x31 => self.write_vf(ft, [a[1], a[2], a[3], a[0]], mask),
                    0x34..=0x37 => {
                        let load = sub == 0x34 || sub == 0x36;
                        let reg = if load { is } else { it };
                        let before = self.read_vi(reg);
                        let qword = if sub >= 0x36 {
                            before.wrapping_sub(1)
                        } else {
                            before
                        };
                        if mask != 0 && (!load || ft != 0) {
                            let target = self.data_address(qword, data, peer.as_deref())?;
                            if load {
                                self.write_vf(
                                    ft,
                                    self.load_quad(target, data, peer.as_deref()),
                                    mask,
                                );
                            } else {
                                self.store_quad(target, data, peer.as_deref_mut(), a, mask);
                            }
                        }
                        self.write_vi(
                            reg,
                            if sub >= 0x36 {
                                before.wrapping_sub(1)
                            } else {
                                before.wrapping_add(1)
                            },
                        );
                    }
                    0x38..=0x3a => {
                        let b = lanes(vt)[ftf];
                        let (bits, flags) = float::quotient((sub - 0x38) as u8, a[fsf], b);
                        self.q = Some(Scalar {
                            ready: self.cycle + if sub == 0x3a { 13 } else { 7 },
                            bits,
                            flags,
                        });
                    }
                    0x3b => {}
                    0x3c => self.write_vi(it, a[fsf] as u16),
                    0x3d => self.write_vf(ft, [(self.read_vi(is) as i16 as i32) as u32; 4], mask),
                    0x3e | 0x3f => {
                        if sub == 0x3e && it == 0 || sub == 0x3f && mask == 0 {
                            return Ok(());
                        }
                        let target = self.data_address(self.read_vi(is), data, peer.as_deref())?;
                        if sub == 0x3e {
                            let v = self.load_quad(target, data, peer.as_deref());
                            self.write_vi(it, v[ilw_lane(mask)] as u16);
                            self.vi_load_ready[it] = self.cycle + 4;
                        } else {
                            self.store_quad(
                                target,
                                data,
                                peer,
                                [u32::from(self.read_vi(it)); 4],
                                mask,
                            );
                        }
                    }
                    0x40 | 0x41 => {
                        if sub == 0x40 && ft != 0 {
                            let r = self.vi[20];
                            self.vi[20] = 0x3f80_0000
                                | (((r << 1) ^ ((r >> 4) & 1) ^ ((r >> 22) & 1)) & 0x7f_ffff);
                        }
                        self.write_vf(ft, [self.vi[20]; 4], mask);
                    }
                    0x42 => self.vi[20] = 0x3f80_0000 | (a[fsf] & 0x7f_ffff),
                    0x43 => self.vi[20] = 0x3f80_0000 | ((self.vi[20] ^ a[fsf]) & 0x7f_ffff),
                    0x64 => self.write_vf(ft, [self.vi[23]; 4], mask),
                    0x68 => self.write_vi_direct(it, self.top),
                    0x69 => self.write_vi_direct(it, self.itop),
                    0x6c => {
                        if self.unit != 1 {
                            return Err(unsupported(w, false));
                        }
                        e.xgkick = Some(u32::from(self.read_vi(is) & 0x3ff) * 16);
                    }
                    0x7b => {}
                    0x70..=0x76 | 0x78..=0x7a | 0x7c..=0x7e => {
                        let (bits, latency) = float::elementary(sub as u8, a, fsf)
                            .ok_or_else(|| unsupported(w, false))?;
                        // EFU throughput releases one cycle before P writeback.
                        // This pair cannot otherwise read P, and its final
                        // advance reaches the old operation's writeback cycle.
                        if let Some(old) = self.p.take() {
                            self.vi[23] = old.bits;
                        }
                        self.p = Some(Scalar {
                            ready: self.cycle + u64::from(latency),
                            bits,
                            flags: 0,
                        });
                    }
                    _ => return Err(unsupported(w, false)),
                }
            }
            _ => return Err(unsupported(w, false)),
        }
        Ok(())
    }
}
#[derive(Clone, Copy)]
enum Source {
    Vector,
    Broadcast(u8),
    Q,
    I,
}
fn decode_arithmetic(word: u32) -> Option<(Op, Source)> {
    let primary = word & 63;
    let op = if primary >= 0x3c { subop(word) } else { primary };
    let (kind, source) = match op {
        0x00..=0x03 => (Op::Add, Source::Broadcast((op & 3) as u8)),
        0x04..=0x07 => (Op::Sub, Source::Broadcast((op & 3) as u8)),
        0x08..=0x0b => (Op::Madd, Source::Broadcast((op & 3) as u8)),
        0x0c..=0x0f => (Op::Msub, Source::Broadcast((op & 3) as u8)),
        0x10..=0x13 => (Op::Max, Source::Broadcast((op & 3) as u8)),
        0x14..=0x17 => (Op::Min, Source::Broadcast((op & 3) as u8)),
        0x18..=0x1b => (Op::Mul, Source::Broadcast((op & 3) as u8)),
        0x1c => (Op::Mul, Source::Q),
        0x1d => (Op::Max, Source::I),
        0x1e => (Op::Mul, Source::I),
        0x1f => (Op::Min, Source::I),
        0x20 => (Op::Add, Source::Q),
        0x21 => (Op::Madd, Source::Q),
        0x22 => (Op::Add, Source::I),
        0x23 => (Op::Madd, Source::I),
        0x24 => (Op::Sub, Source::Q),
        0x25 => (Op::Msub, Source::Q),
        0x26 => (Op::Sub, Source::I),
        0x27 => (Op::Msub, Source::I),
        0x28 => (Op::Add, Source::Vector),
        0x29 => (Op::Madd, Source::Vector),
        0x2a => (Op::Mul, Source::Vector),
        0x2b => (Op::Max, Source::Vector),
        0x2c => (Op::Sub, Source::Vector),
        0x2d => (Op::Msub, Source::Vector),
        0x2f => (Op::Min, Source::Vector),
        _ => return None,
    };
    Some((kind, source))
}
fn ilw_lane(mask: u32) -> usize {
    // Hardware lane decoder is wired to Y/Z; this is not a priority encoder.
    // In particular .yz/.xyzw and mask zero all select W.
    // Captures: https://github.com/PCSX2/pcsx2/issues/14919
    [3, 3, 2, 2, 1, 1, 3, 3, 0, 0, 2, 2, 1, 1, 3, 3][mask as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_vu1_arithmetic_tracks_opcode_changes_and_masked_lanes() {
        let mut slot = [Pair::default()];
        let mut data = [0; 0x4000];
        let mut code = [0; 8];
        code[..4].copy_from_slice(&0x8000_033cu32.to_le_bytes()); // lower NOP
        for mask in 0..16u32 {
            for op in [0x00, 0x03, 0x18, 0x2a, 0x2c] {
                let mut vu = Vu::new(1);
                vu.set_vector(1, vector([1., 2., 3., 4.].map(f32::to_bits)));
                vu.set_vector(2, vector([2., 4., 6., 8.].map(f32::to_bits)));
                vu.set_vector(3, u128::MAX);
                vu.start_micro(0).unwrap();
                // Only change the upper word. An old cached broadcast
                // would select the wrong operand on the next visit.
                let word = (mask << 21) | (2 << 16) | (1 << 11) | (3 << 6) | op;
                code[4..].copy_from_slice(&word.to_le_bytes());
                let mut reference = vu.clone();
                let expected = reference.step_micro(&code, &mut data).unwrap();
                assert_eq!(vu.step_cached(&code, &mut data, &mut slot).unwrap(), expected);
                assert_eq!(vu, reference);
                for (i, bits) in lanes(vu.vector(3)).into_iter().enumerate() {
                    let x = i as f32 + 1.;
                    let result = match op {
                        0x00 => x + 2.,
                        0x03 => x + 8.,
                        0x18 => x * 2.,
                        0x2a => x * (2. * x),
                        _ => -x,
                    };
                    assert_eq!(bits, if mask & (8 >> i) == 0 { u32::MAX } else { result.to_bits() });
                }
            }
        }
    }
}
