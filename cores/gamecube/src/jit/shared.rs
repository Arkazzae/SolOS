//! What the compilers for 32- and 64-bit ARM have in common: a block's layout, where blocks find
//! the machine's fields, instruction decoding and analysis, and floating-point operations.

use crate::cpu::Cpu;
use std::mem::offset_of;

/// The most instructions a block holds.
pub const MAX_INSTRUCTIONS: usize = 64;

pub const RAM_SIZE: u32 = 0x0180_0000;

/// The write-gather pipe's FIFO port, which stores reach through `Layout::interpret`.
pub const FIFO: u32 = 0xcc00_8000;
pub const FIFO_SIZE: u32 = 0x1000;

/// Where a game without a page table has its fake virtual memory (ARAM's, in the Tony Hawk
/// games), which loads and stores reach through `Layout::interpret` too.
pub const FAKE_VMEM: u32 = 0x7e00_0000;
pub const FAKE_VMEM_SIZE: u32 = 0x0200_0000;

/// The CP status register, which games poll while they wait for the graphics processor.
pub const CP_STATUS: u32 = 0xcc00_0000;

/// The device registers, which integer loads reach through `Layout::interpret`.
pub const DEVICES: u32 = 0xcc00_0000;
pub const DEVICES_SIZE: u32 = 0x1_0000;

/// A load or store found to be outside RAM, whose code follows the block's own so that accesses to
/// RAM run straight through: the checks' branches to it, the instruction, its guest address and index
/// in the block, what it may reach through `Layout::interpret` (base, size), what it can put in the
/// write-gather pipe itself, and where the block goes on.
pub struct OutsideRam {
    pub outside: Vec<(usize, usize)>,
    pub instruction: u32,
    pub address: u32,
    pub index: usize,
    pub reachable: (u32, u32),
    pub gather: Option<GatherStore>,
    pub back: usize,
}

/// A store whose code puts its bytes in the write-gather pipe when its address turns out to be the
/// pipe's (the 32 bytes are only memory until a store fills them).
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub enum GatherStore {
    /// A big-endian integer of this many bytes.
    Integer { size: u32 },
    /// An FPR's double as a single.
    Single,
    /// psq_st in the format it was translated for: floats, or an integer format and its scale.
    Quantized { one: bool, integer: Option<(u32, i32)> },
}

#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
impl GatherStore {
    /// The bytes it stores.
    pub fn size(self) -> u32 {
        match self {
            GatherStore::Integer { size } => size,
            GatherStore::Single => 4,
            GatherStore::Quantized { one, integer } => {
                let lane = match integer {
                    Some((4 | 6, _)) => 1,
                    Some(_) => 2,
                    None => 4,
                };
                if one { lane } else { 2 * lane }
            }
        }
    }
}

/// Where the write-gather pipe's bytes and their count are in the machine.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub const GATHER_BYTES: u32 = offset_of!(crate::GameCube, memory.devices.gather) as u32;
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub const GATHER_COUNT: u32 = offset_of!(crate::GameCube, memory.devices.gathered) as u32;

pub const CPU_MSR: i32 = offset_of!(Cpu, msr) as i32;
pub const CPU_TIME_BASE: i32 = offset_of!(Cpu, time_base) as i32;
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub const CPU_CODE_EPOCH: i32 = offset_of!(Cpu, code_epoch) as i32;
#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
pub const CPU_TIME_BASE_PHASE: i32 = offset_of!(Cpu, time_base_phase) as i32;
pub const CPU_SPR: i32 = offset_of!(Cpu, spr) as i32;
pub const MSR_FP: u32 = 1 << 13;
pub const CPU_PC: i32 = offset_of!(Cpu, pc) as i32;
pub const CPU_LR: i32 = offset_of!(Cpu, lr) as i32;
pub const CPU_CTR: i32 = offset_of!(Cpu, ctr) as i32;
pub const CPU_CR: i32 = offset_of!(Cpu, cr) as i32;
pub const CPU_XER: i32 = offset_of!(Cpu, xer) as i32;
pub const XER_CA: u32 = 0x2000_0000;

pub fn mfspr_offset(spr: u32) -> Option<i32> {
    match spr {
        1 => Some(CPU_XER),
        8 => Some(CPU_LR),
        9 => Some(CPU_CTR),
        26 => Some(CPU_SPR + 26 * 4),
        27 => Some(CPU_SPR + 27 * 4),
        268 => Some(CPU_TIME_BASE),
        269 => Some(CPU_TIME_BASE + 4),
        272..=275 => Some(CPU_SPR + spr as i32 * 4),
        912..=919 => Some(CPU_SPR + spr as i32 * 4),
        _ => None,
    }
}

pub fn mtspr_offset(spr: u32) -> Option<i32> {
    match spr {
        1 => Some(CPU_XER),
        8 => Some(CPU_LR),
        9 => Some(CPU_CTR),
        26 => Some(CPU_SPR + 26 * 4),
        27 => Some(CPU_SPR + 27 * 4),
        272..=275 => Some(CPU_SPR + spr as i32 * 4),
        912..=919 => Some(CPU_SPR + spr as i32 * 4),
        _ => None,
    }
}

pub const FX: u32 = 0x8000_0000;
pub const FEX: u32 = 0x4000_0000;
pub const VX: u32 = 0x2000_0000;
pub const OX: u32 = 0x1000_0000;
pub const UX: u32 = 0x0800_0000;
pub const ZX: u32 = 0x0400_0000;
pub const XX: u32 = 0x0200_0000;
pub const FR: u32 = 0x0004_0000;
pub const FI: u32 = 0x0002_0000;
pub const INVALID: u32 = 0x01f8_0700;
pub const FPSCR: i32 = offset_of!(crate::Fpu, fpscr) as i32;

/// Why the code returned: a block could not run now (the PC at it), its source changed (the PC
/// at it), it left before an instruction for the interpreter (the PC at that), or it went on to
/// an address with no block linked (the PC there; the slot in the state, or 0 for an indirect
/// branch).
pub const NOT_ENTERED: u32 = 0;
pub const STALE: u32 = 1;
pub const LEFT: u32 = 2;
pub const NEXT: u32 = 3;
/// The clocks reached the next catch-up at the block's branch.
pub const CAUGHT_UP_BOUNDARY: u32 = 5;

pub fn gpr(n: u32) -> i32 {
    (offset_of!(Cpu, gpr) + 4 * n as usize) as i32
}

/// A floating-point register's half: lane 0 (ps0) or 1 (ps1), low or high word.
pub fn fpr(n: u32, lane: u32, high: bool) -> i32 {
    (offset_of!(crate::Fpu, registers) + 16 * n as usize + 8 * lane as usize + 4 * usize::from(high)) as i32
}

pub fn gqr(n: u32) -> i32 {
    (offset_of!(Cpu, spr) + 4 * (912 + n as usize)) as i32
}

pub fn xo(instruction: u32) -> u32 {
    (instruction >> 1) & 1023
}

pub fn spr(instruction: u32) -> u32 {
    ((instruction >> 16) & 31) | ((instruction >> 6) & 0x3e0)
}

/// What a run shares with the host: the clocks, budget and count it starts and ends with, the
/// slot a block left through (0 for none), and the code to enter.
#[repr(C)]
#[derive(Default)]
pub struct State {
    pub lag: u32,
    pub budget: u32,
    pub ran: u32,
    pub skipped: u32,
    pub skipped_clocks: u32,
    pub slot: usize,
    pub target: usize,
    /// The machine, for the helpers.
    pub machine: usize,
    /// The trampoline's `leave`, which blocks jump to.
    pub leave: usize,
    /// Entering a block in its middle (through its `resume` prologue): the code of the
    /// instruction to start at, the instructions before it and their clocks.
    pub resume: usize,
    /// The FPU instance pointer, used to reload FPU register when floating-point blocks enter.
    pub fpu: usize,
    /// Fast block cache base pointer for direct indirect branch lookups in JIT.
    pub block_cache: usize,
    /// Catch-ups the blocks may make themselves, as the devices have nothing due, and
    /// the clocks those have owed them so far.
    pub ticks_left: u32,
    pub pending: u32,
    /// The CP status as the devices stand: nothing changes it between entering the blocks and the
    /// next catch-up or burst, which the graphics processor's slots, being due events, end.
    pub cp_status: u32,
}

/// 64-bit host layout of `State`, used by the AArch64 JIT compiler (even when compiled or tested
/// on a 32-bit host).
#[repr(C)]
#[derive(Default)]
pub struct State64 {
    pub lag: u32,
    pub budget: u32,
    pub ran: u32,
    pub skipped: u32,
    pub skipped_clocks: u32,
    pub slot: u64,
    pub target: u64,
    pub machine: u64,
    pub leave: u64,
    pub resume: u64,
    pub fpu: u64,
    pub block_cache: u64,
    pub ticks_left: u32,
    pub pending: u32,
    pub cp_status: u32,
}

#[cfg(target_arch = "aarch64")]
const _: () = {
    assert!(std::mem::size_of::<State>() == std::mem::size_of::<State64>());
    assert!(std::mem::offset_of!(State, resume) == std::mem::offset_of!(State64, resume));
    assert!(std::mem::offset_of!(State, block_cache) == std::mem::offset_of!(State64, block_cache));
};

/// Where a block's code goes and what it calls: its address, the floating-point helper, and the
/// helper that runs a store to the write-gather pipe.
#[derive(Clone, Copy)]
pub struct Layout {
    pub at: usize,
    pub helper: usize,
    pub interpret: usize,
    /// The GQRs at the time of translation: quantized loads and stores are translated for these
    /// formats, and check that they still hold.
    pub gqrs: [u32; 8],
    /// `Cpu::code_epoch` at the time of translation.
    pub code_epoch: u32,
    /// Whether the block's own code may fill the write-gather pipe's memory and answer reads of the
    /// CP status: not while blocks are verified, as the interpreter's run of the block could not be undone.
    pub fast_devices: bool,
    /// Whether FPSCR[XX] was set at the time of translation: what lets the block leave out the flags
    /// nothing can see (see `compile`), on condition that it still is when the block is entered.
    pub sticky_inexact: bool,
}

/// A translated block: its words, how many guest instructions it holds, and the clocks run
/// after each count of them (`clocks[n]` after n).
#[derive(Clone, Default)]
pub struct Compiled {
    pub code: Vec<u32>,
    pub instructions: usize,
    pub clocks: Vec<u32>,
    /// Where each instruction's code starts, and the prologue that enters in the middle (word
    /// offsets).
    pub bodies: Vec<u32>,
    pub resume: u32,
    /// Whether the block leaves out FPSCR flags nothing can see (FR, FI and FPRF).
    pub flags_dead: bool,
}

/// A load or store of a word, half or byte: its size, direction, whether it sign-extends a half,
/// whether it updates the base register, and whether it uses indexed addressing or bytes reversed.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Access {
    pub size: u32,
    pub load: bool,
    pub update: bool,
    pub indexed: bool,
    pub signed: bool,
    pub reversed: bool,
}

/// An access's offset from rA (or 0): a constant or rB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Offset {
    Constant(u32),
    Register(u32),
}

/// What a floating-point load or store compiled here moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Float {
    Single,
    Double,
    Word,
    Quantized { one: bool, gqr: u32 },
}

/// A floating-point instruction other than a load or store that runs here, in a valid form
/// without Rc (the FPU's own decoding being the reference).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FloatOperation {
    /// fneg, fmr, fnabs, fabs (lane 0) and their paired forms (both lanes): the sign bit.
    Sign { paired: bool, xo: u32 },
    /// ps_merge00/01/10/11.
    Merge { a_lane: u32, b_lane: u32 },
    /// fcmpu, fcmpo, ps_cmpu0/o0/u1/o1 on a lane.
    Compare { lane: u32 },
    /// Arithmetic: the FPU's `calculate` operation (5-bit XO), scalar double or single, or paired.
    Arithmetic { kind: Precision, operation: u32 },
    /// Floating-point select: fsel (scalar) or ps_sel (paired).
    Select { paired: bool },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Precision {
    Double,
    Single,
    Paired,
}

/// How a block's last instruction goes on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    /// To the next instruction.
    Next,
    /// To a fixed address.
    Static(u32),
    /// With r2 nonzero to `taken`, else to `fall`.
    Conditional { taken: u32, fall: u32 },
    /// With r2 nonzero to the address in TARGET, else to `fall`.
    Indirect { fall: u32 },
    /// mtmsr, on to `fall`: with r2 nonzero it enabled interrupts, where the devices catch up as `step` has them.
    InterruptsOn { fall: u32 },
}

/// Whether `instruction` has a translation here: integer arithmetic, logic, rotates, compares,
/// loads and stores of words, halves and bytes (with their update, indexed and byte-reversed
/// forms), branches, moves to and from LR and CTR, and the cache and ordering instructions that
/// change nothing here. Forms the Gekko calls invalid are the interpreter's, which says so.
pub fn translated(instruction: u32) -> bool {
    let (d, b) = ((instruction >> 21) & 31, (instruction >> 11) & 31);
    let rc = instruction & 1 != 0;
    if access(instruction).is_some() || floating(instruction) {
        return true;
    }
    match instruction >> 26 {
        7 | 8 | 12 | 13 | 14 | 15 | 18 | 20 | 21 | 23 | 24 | 25 | 26 | 27 | 28 | 29 => true,
        10 | 11 => instruction & 0x0060_0000 == 0,
        16 => true,
        19 => match xo(instruction) {
            16 => instruction & 0xf800 == 0,
            528 => instruction & 0xf800 == 0 && d & 4 != 0,
            0 => !rc && instruction & 0x0063_f800 == 0,
            33 | 129 | 193 | 225 | 257 | 289 | 417 | 449 => !rc,
            150 => instruction == 0x4c00_012c,
            _ => false,
        },
        // lmw (rA outside the registers it loads), stmw.
        46 => (instruction >> 16) & 31 < d,
        47 => true,
        31 => match xo(instruction) {
            19 => instruction & 0x001f_f801 == 0,
            144 => instruction & 0x0010_0801 == 0,
            0 | 32 => instruction & 0x0060_0001 == 0,
            // Without OE (which is the 512 bit of these).
            266 | 40 | 235 | 8 | 10 | 136 | 138 | 459 | 491 | 11 | 75 => true,
            28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 | 24 | 536 | 792 | 824 => true,
            104 | 200 | 202 | 232 | 234 | 922 | 954 | 26 => b == 0,
            83 => instruction & 0x001f_f801 == 0,
            146 => cfg!(any(target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux"))) && instruction & 0x001f_f801 == 0,
            339 => !rc && (mfspr_offset(spr(instruction)).is_some() || spr(instruction) == 287),
            467 => !rc && mtspr_offset(spr(instruction)).is_some(),
            371 => !rc && matches!(spr(instruction), 268 | 269),
            // dcbst, dcbf, dcbtst, dcbt, dcbi; sync, eieio.
            54 | 86 | 246 | 278 | 470 => d == 0 && !rc,
            598 => instruction == 0x7c00_04ac,
            854 => instruction == 0x7c00_06ac,
            _ => false,
        },
        _ => false,
    }
}

/// Whether `instruction` is a floating-point one the block hands to the FPU's execution: the
/// loads and stores (scalar and quantized), the scalar and paired-single arithmetic, and the
/// FPSCR moves. dcbz_l (which reaches the locked cache) stays the interpreter's.
pub fn floating(instruction: u32) -> bool {
    match instruction >> 26 {
        4 => (instruction >> 1) & 1023 != 1014,
        48..=57 | 59..=61 | 63 => true,
        31 => instruction & 1 == 0 && matches!((instruction >> 1) & 1023, 535 | 567 | 599 | 631 | 663 | 695 | 727 | 759 | 983),
        _ => false,
    }
}

/// Whether `instruction` is a floating-point one a block hands to the interpreter's FPU (the
/// others it runs itself).
pub fn helped(instruction: u32) -> bool {
    floating(instruction) && float_access(instruction).is_none() && float_operation(instruction).is_none()
}

/// A load or store of a word, half or byte: its size, direction, whether it sign-extends a half,
/// whether it updates the base register, and whether it uses indexed addressing or bytes reversed.
pub fn access(instruction: u32) -> Option<Access> {
    let op = instruction >> 26;
    let a = (instruction >> 16) & 31;
    let _b = (instruction >> 11) & 31;
    let d = (instruction >> 21) & 31;
    // (size, load, update, indexed, signed, reversed)
    let (size, load, update, indexed, signed, reversed) = match op {
        32..=45 => (
            match op {
                32 | 33 | 36 | 37 => 4,
                34 | 35 | 38 | 39 => 1,
                _ => 2,
            },
            matches!(op, 32..=35 | 40..=43),
            op & 1 != 0,
            false,
            matches!(op, 42 | 43),
            false,
        ),
        31 if instruction & 1 == 0 => match xo(instruction) {
            23 => (4, true, false, true, false, false),
            55 => (4, true, true, true, false, false),
            151 => (4, false, false, true, false, false),
            183 => (4, false, true, true, false, false),
            87 => (1, true, false, true, false, false),
            119 => (1, true, true, true, false, false),
            215 => (1, false, false, true, false, false),
            247 => (1, false, true, true, false, false),
            279 => (2, true, false, true, false, false),
            311 => (2, true, true, true, false, false),
            343 => (2, true, false, true, true, false),
            375 => (2, true, true, true, true, false),
            407 => (2, false, false, true, false, false),
            439 => (2, false, true, true, false, false),
            // Byte-reversed: indexed, not updating.
            534 => (4, true, false, true, false, true),
            662 => (4, false, false, true, false, true),
            790 => (2, true, false, true, false, true),
            918 => (2, false, false, true, false, true),
            _ => return None,
        },
        _ => return None,
    };
    if update && (a == 0 || (load && a == d)) {
        return None;
    }
    Some(Access { size, load, update, indexed, signed, reversed })
}

/// The effective address of `instruction` given the GPRs.
pub fn effective_address(instruction: u32, access: Access, gpr: &[u32; 32]) -> u32 {
    let a = ((instruction >> 16) & 31) as usize;
    let base = if a == 0 { 0 } else { gpr[a] };
    if access.indexed {
        base.wrapping_add(gpr[((instruction >> 11) & 31) as usize])
    } else {
        base.wrapping_add(instruction as i16 as i32 as u32)
    }
}

/// Whether `instruction` ends a block: a branch of any form.
pub fn ends(instruction: u32) -> bool {
    match instruction >> 26 {
        16 | 18 => true,
        19 => matches!(xo(instruction), 16 | 528),
        31 => cfg!(any(target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux"))) && xo(instruction) == 146 && instruction & 0x001f_f801 == 0,
        _ => false,
    }
}

/// Whether `words` are the SDK's wait for an interrupt handler's flag, as `GameCube::idle_loop_at`
/// finds it: a load of a word, half or byte, a compare of it with a constant and a conditional
/// branch on that compare back to the load, without touching CTR or LR.
pub fn idle_loop(words: &[u32]) -> bool {
    let [load, compare, branch] = words else { return false };
    let register = (load >> 21) & 31;
    matches!(load >> 26, 32 | 34 | 40)
        && (load >> 16) & 31 != register
        && matches!(compare >> 26, 10 | 11)
        && (compare >> 16) & 31 == register
        && compare & (1 << 21) == 0
        && branch >> 26 == 16
        && branch & 0xffff == 0xfff8
        && (branch >> 21) & 4 != 0
        && ((branch >> 16) & 31) >> 2 == (compare >> 23) & 7
}

pub fn float_access(instruction: u32) -> Option<(Float, bool, bool, Offset)> {
    let op = instruction >> 26;
    let a = (instruction >> 16) & 31;
    let b = (instruction >> 11) & 31;
    let displacement = Offset::Constant(instruction as i16 as i32 as u32);
    // (what, load, update, offset)
    let (kind, load, update, offset) = match op {
        48..=55 => (if op & 2 != 0 { Float::Double } else { Float::Single }, op < 52, op & 1 != 0, displacement),
        31 if instruction & 1 == 0 => match xo(instruction) {
            x @ (535 | 567 | 599 | 631 | 663 | 695 | 727 | 759) => {
                let kind = 48 + (x - 535) / 32;
                (if kind & 2 != 0 { Float::Double } else { Float::Single }, kind < 52, kind & 1 != 0, Offset::Register(b))
            }
            983 => (Float::Word, false, false, Offset::Register(b)),
            _ => return None,
        },
        56 | 57 | 60 | 61 => {
            let quantized = Float::Quantized { one: instruction & (1 << 15) != 0, gqr: (instruction >> 12) & 7 };
            (quantized, op < 60, op & 1 != 0, Offset::Constant(((instruction as i32) << 20 >> 20) as u32))
        }
        4 if instruction & 1 == 0 && matches!(xo(instruction) & 63, 6 | 7 | 38 | 39) => {
            let x = xo(instruction) & 63;
            let quantized = Float::Quantized { one: instruction & (1 << 10) != 0, gqr: (instruction >> 7) & 7 };
            (quantized, x & 1 == 0, x & 32 != 0, Offset::Register(b))
        }
        _ => return None,
    };
    if update && a == 0 {
        return None;
    }
    Some((kind, load, update, offset))
}

pub fn float_operation(instruction: u32) -> Option<FloatOperation> {
    let op = instruction >> 26;
    let (a, b, c) = ((instruction >> 16) & 31, (instruction >> 11) & 31, (instruction >> 6) & 31);
    if instruction & 1 != 0 {
        return None;
    }
    let x = xo(instruction);
    let arithmetic = |kind: Precision, operation: u32| {
        let valid = match operation {
            18 | 20 | 21 => c == 0,
            25 | 12 | 13 => b == 0,
            _ => true,
        };
        valid.then_some(FloatOperation::Arithmetic { kind, operation })
    };
    match op {
        63 => match x {
            40 | 72 | 136 | 264 if a == 0 => Some(FloatOperation::Sign { paired: false, xo: x }),
            0 | 32 if instruction & 0x0060_0000 == 0 => Some(FloatOperation::Compare { lane: 0 }),
            _ if x & 31 == 23 => Some(FloatOperation::Select { paired: false }),
            _ if matches!(x & 31, 18 | 20 | 21 | 25 | 28..=31) => arithmetic(Precision::Double, x & 31),
            _ => None,
        },
        59 if matches!(x & 31, 18 | 20 | 21 | 25 | 28..=31) => arithmetic(Precision::Single, x & 31),
        4 => match x {
            40 | 72 | 136 | 264 if a == 0 => Some(FloatOperation::Sign { paired: true, xo: x }),
            528 | 560 | 592 | 624 => Some(FloatOperation::Merge { a_lane: u32::from(x & 64 != 0), b_lane: u32::from(x & 32 != 0) }),
            0 | 32 | 64 | 96 if instruction & 0x0060_0000 == 0 => Some(FloatOperation::Compare { lane: u32::from(x & 64 != 0) }),
            6 | 7 | 38 | 39 | 70 | 71 | 102 | 103 | 1014 => None,
            _ if x & 31 == 23 => Some(FloatOperation::Select { paired: true }),
            _ if matches!(x & 31, 10..=15 | 18 | 20 | 21 | 25 | 28..=31) => arithmetic(Precision::Paired, x & 31),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn record_gpr_usage(instruction: u32, reads: &mut [u32; 32], writes: &mut [u32; 32]) {
    let d = ((instruction >> 21) & 31) as usize;
    let a = ((instruction >> 16) & 31) as usize;
    let b = ((instruction >> 11) & 31) as usize;
    if let Some((_, _, update, offset)) = float_access(instruction) {
        if a != 0 {
            reads[a] += 1;
        }
        if let Offset::Register(r) = offset {
            reads[r as usize] += 1;
        }
        if update {
            writes[a] += 1;
        }
        return;
    }
    if floating(instruction) {
        return;
    }
    if let Some(access) = access(instruction) {
        if access.indexed {
            reads[b] += 1;
            if a != 0 {
                reads[a] += 1;
            }
        } else if a != 0 {
            reads[a] += 1;
        }
        if access.load {
            writes[d] += 1;
        } else {
            reads[d] += 1;
        }
        if access.update {
            writes[a] += 1;
        }
        return;
    }
    let op = instruction >> 26;
    match op {
        7 | 8 | 12 | 13 => {
            reads[a] += 1;
            writes[d] += 1;
        }
        10 | 11 => {
            reads[a] += 1;
        }
        14 | 15 => {
            if a != 0 {
                reads[a] += 1;
            }
            writes[d] += 1;
        }
        20 => {
            reads[d] += 1;
            reads[a] += 1;
            writes[a] += 1;
        }
        21 => {
            reads[d] += 1;
            writes[a] += 1;
        }
        23 => {
            reads[d] += 1;
            reads[b] += 1;
            writes[a] += 1;
        }
        24..=29 => {
            reads[d] += 1;
            writes[a] += 1;
        }
        46 => {
            if a != 0 {
                reads[a] += 1;
            }
            for write in &mut writes[d..32] {
                *write += 1;
            }
        }
        47 => {
            if a != 0 {
                reads[a] += 1;
            }
            for read in &mut reads[d..32] {
                *read += 1;
            }
        }
        31 => match xo(instruction) {
            0 | 32 => {
                reads[a] += 1;
                reads[b] += 1;
            }
            8 | 10 | 136 | 138 => {
                reads[a] += 1;
                reads[b] += 1;
                writes[d] += 1;
            }
            200 | 202 | 232 | 234 => {
                reads[a] += 1;
                writes[d] += 1;
            }
            459 | 491 | 11 | 75 | 266 | 40 | 235 => {
                reads[a] += 1;
                reads[b] += 1;
                writes[d] += 1;
            }
            104 => {
                reads[a] += 1;
                writes[d] += 1;
            }
            19 => {
                writes[d] += 1;
            }
            144 => {
                reads[d] += 1;
            }
            28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 | 24 | 536 | 792 => {
                reads[d] += 1;
                reads[b] += 1;
                writes[a] += 1;
            }
            824 | 922 | 954 | 26 => {
                reads[d] += 1;
                writes[a] += 1;
            }
            83 | 339 | 371 => {
                writes[d] += 1;
            }
            467 => {
                reads[d] += 1;
            }
            _ => {}
        },
        _ => {}
    }
}
