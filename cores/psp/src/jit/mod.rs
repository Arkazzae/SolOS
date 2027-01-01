//! The JIT: Allegrex blocks translated to 32-bit ARM (the Pis' and other
//! armv7 builds); anywhere else the interpreter runs every instruction.
//! `compile.rs` turns MIPS as `cpu.rs` decodes it into A32, and this module
//! dispatches: it looks a block up by the current pc, compiles and files it
//! on first use (and again when the page's version says its code was
//! written over), and runs it with the machine's state in registers.
//!
//! A block returns how many instructions it ran, plus FLAG when it stopped
//! before one the interpreter must take (a fault, SYSCALL, an unsupported
//! slot); `plain_run` then runs that single instruction exactly as it always
//! has, so the batch's counts, outcomes and errors are the interpreter's.
//!
//! Compiled code reaches the machine through fixed offsets of `Cpu` (first
//! argument) and calls back into Rust (`load_slow`, `store_slow`, `divide`,
//! `fpu_execute`) for what is not plain RAM.

// `arm.rs` carries its own allow: it covers more of A32 than the compiler uses yet.
pub mod arm;
pub mod a64;
#[cfg_attr(not(target_arch = "arm"), allow(dead_code))]
mod compile;
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
mod compile_a64;

use crate::cpu::Cpu;
use crate::memory::Memory;
#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
use crate::memory;
use crate::Psp;

/// Code memory: blocks are appended until it is full, then all dropped.
#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
const CODE_BYTES: usize = 16 << 20;

/// More words than any block takes (64 instructions at a few dozen words and their cold stubs).
#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
const MAX_BLOCK_WORDS: usize = 16384;

/// The flag bit of a block's return value: the instruction it stopped
/// before is run in the interpreter before batching resumes.
pub const FLAG: u32 = 1 << 31;
/// A block's instruction count, without its flag.
pub const COUNT: u32 = !FLAG;

/// One compiled block, filed under its first word.
#[derive(Clone, Copy, Default)]
struct Entry {
    /// Where it starts, for `jit_blocks`.
    pc: u32,
    /// Its offset in words into the code memory.
    offset: u32,
    /// Instructions it declares to run | FLAG (0 = the compiler declined).
    count: u32,
    /// The page version it was compiled from, to detect overwritten code.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    version: u32,
}

/// What the dispatch needs of a compiled block, in a direct-mapped table by pc: found with one
/// comparison of its pc and, while its page's version is the one it was compiled at, run without the
/// slot tables. The AArch64 blocks look their successors up here themselves (`compile_a64::stubs`),
/// so the layout is fixed: five words the stub reads, one more for Rust, 32 bytes a slot.
#[derive(Clone, Copy)]
#[repr(C, align(32))]
struct Hot {
    /// The guest pc it is for; odd (never a pc) while the slot is empty.
    pc: u32,
    /// Its offset in words into the code memory.
    code: u32,
    /// What it needs of the budget: its instructions, and one more if the interpreter runs a step
    /// after it.
    need: u32,
    /// Its RAM page and that page's version when it was compiled.
    page: u32,
    version: u32,
    /// Instructions it declares to run | FLAG.
    count: u32,
}

pub(crate) const HOT_SLOTS: usize = 4096;
const HOT_EMPTY: Hot = Hot { pc: 1, code: 0, need: 0, page: 0, version: 0, count: 0 };

pub struct Jit {
    /// The blocks the dispatch loop reaches by pc alone, `HOT_SLOTS` of them once the JIT has run.
    hot: Vec<Hot>,
    /// Executable memory, mapped on first compile.
    code: *mut u32,
    /// Words of `code` in use.
    used: usize,
    /// Words at its start that hold shared stubs, which a flush keeps.
    reserved: usize,
    /// By 4 KiB page of RAM and word in it: an entry index + 1 (0 = none).
    pages: Vec<Option<Box<[u32; 1024]>>>,
    entries: Vec<Entry>,
    /// Off on any non-ARM build, where blocks never compile.
    pub enabled: bool,
}

// The code memory is only ever touched by the machine that owns it.
unsafe impl Send for Jit {}

impl Default for Jit {
    fn default() -> Jit {
        Jit {
            hot: Vec::new(),
            code: std::ptr::null_mut(),
            used: 0,
            reserved: 0,
            pages: Vec::new(),
            entries: Vec::new(),
            enabled: cfg!(any(target_arch = "arm", target_arch = "aarch64")),
        }
    }
}

#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
impl Jit {
    /// Drops all compiled code (on `set_jit`, or when full).
    pub fn flush(&mut self) {
        self.used = self.reserved;
        self.entries.clear();
        self.pages.clear();
        self.hot.iter_mut().for_each(|slot| *slot = HOT_EMPTY);
    }

    /// The entry holding a compiled block for the word at (page, word).
    #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
    fn slot(&self, page: usize, word: usize) -> Option<usize> {
        let index = *self.pages.get(page)?.as_ref()?.get(word)?;
        (index as usize).checked_sub(1)
    }

    /// Files `index` as the block of the word at (page, word).
    #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
    fn set_slot(&mut self, page: usize, word: usize, index: usize) {
        if self.pages.len() <= page {
            self.pages.resize(page + 1, None);
        }
        let page = self.pages[page].get_or_insert_with(|| Box::new([0; 1024]));
        page[word] = index as u32 + 1;
    }

    /// (code address, guest pc) of every compiled block, for tests.
    fn compiled(&self) -> Vec<(usize, u32)> {
        self.entries
            .iter()
            .filter(|entry| entry.count & COUNT != 0)
            .map(|entry| (self.code as usize + 4 * entry.offset as usize, entry.pc))
            .collect()
    }
}

/// Puts the calling thread in the state where it can execute compiled blocks. On macOS a fresh
/// thread starts in MAP_JIT's writable state, where those pages fault on instruction fetch, so a
/// block run there before the thread compiled one itself would kill the process; every other host
/// has code that is writable and executable at once and needs nothing. Idempotent; `plain_run`,
/// the only caller of `run_block`, asks for it before batching.
pub(crate) fn ensure_execute_mode() {
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    unsafe {
        exec::writable(false)
    }
}

/// Read, write and execute memory, from the kernel (mmap2).
#[cfg(target_arch = "arm")]
mod exec {
    pub unsafe fn map(len: usize) -> *mut u32 {
        let ret: usize;
        unsafe {
            core::arch::asm!("svc #0",
                in("r7") 192usize,
                inlateout("r0") 0usize => ret,
                in("r1") len,
                in("r2") 7usize,
                in("r3") 0x22usize,
                in("r4") usize::MAX,
                in("r5") 0usize,
            );
        }
        if ret > usize::MAX - 4096 { std::ptr::null_mut() } else { ret as *mut u32 }
    }

    /// Gives the mapping back (munmap).
    pub unsafe fn unmap(start: *mut u32, len: usize) {
        unsafe {
            core::arch::asm!("svc #0",
                in("r7") 91usize,
                inlateout("r0") start as usize => _,
                in("r1") len,
            );
        }
    }

    /// Code memory is writable and executable at once here.
    pub unsafe fn writable(_on: bool) {}

    /// Makes code written as data visible to instruction fetch.
    pub unsafe fn flush_icache(start: *const u32, words: usize) {
        unsafe {
            core::arch::asm!("svc #0",
                in("r7") 0x0f_0002usize,
                inlateout("r0") start as usize => _,
                in("r1") start as usize + 4 * words,
                in("r2") 0usize,
            );
        }
    }
}

/// Read, write and execute memory on a 64-bit host, from libc's mmap.
#[cfg(target_arch = "aarch64")]
mod exec {
    use std::ffi::c_void;

    unsafe extern "C" {
        fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> i32;
        #[cfg(target_os = "macos")]
        fn pthread_jit_write_protect_np(enabled: i32);
        #[cfg(target_os = "macos")]
        fn sys_icache_invalidate(start: *mut c_void, len: usize);
    }

    /// PROT_READ | PROT_WRITE | PROT_EXEC.
    const RWX: i32 = 7;
    /// MAP_PRIVATE | MAP_ANON | MAP_JIT on macOS (an ordinary RWX mapping is refused there, and a
    /// JIT page is writable or executable for a thread at a time), MAP_PRIVATE | MAP_ANONYMOUS on
    /// Linux; the same flags the PlayStation's JIT uses on this class of host.
    #[cfg(target_os = "macos")]
    const FLAGS: i32 = 0x0002 | 0x1000 | 0x0800;
    #[cfg(not(target_os = "macos"))]
    const FLAGS: i32 = 0x02 | 0x20;

    pub unsafe fn map(len: usize) -> *mut u32 {
        let p = unsafe { mmap(std::ptr::null_mut(), len, RWX, FLAGS, -1, 0) };
        if p as isize == -1 { std::ptr::null_mut() } else { p.cast() }
    }

    /// Gives the mapping back.
    pub unsafe fn unmap(start: *mut u32, len: usize) {
        unsafe { munmap(start.cast(), len) };
    }

    /// Code is being written (true) or run (false): on macOS a MAP_JIT page is one or the other
    /// for a thread at a time; on Linux both at once.
    pub unsafe fn writable(on: bool) {
        #[cfg(target_os = "macos")]
        unsafe {
            pthread_jit_write_protect_np(i32::from(!on))
        }
        #[cfg(not(target_os = "macos"))]
        let _ = on;
    }

    /// Makes code written as data visible to instruction fetch: on macOS libSystem's invalidate,
    /// elsewhere each data cache line cleaned to the point of unification and each instruction
    /// cache line invalidated, by the line sizes CTR_EL0 gives.
    pub unsafe fn flush_icache(start: *const u32, words: usize) {
        #[cfg(target_os = "macos")]
        unsafe {
            sys_icache_invalidate(start as *mut c_void, 4 * words)
        }
        #[cfg(not(target_os = "macos"))]
        unsafe {
            use core::arch::asm;
            let ctr: u64;
            asm!("mrs {}, ctr_el0", out(reg) ctr);
            let (dline, iline) = (4usize << (ctr >> 16 & 15), 4usize << (ctr & 15));
            let (from, to) = (start as usize, start as usize + 4 * words);
            let mut at = from & !(dline - 1);
            while at < to {
                asm!("dc cvau, {}", in(reg) at);
                at += dline;
            }
            asm!("dsb ish");
            let mut at = from & !(iline - 1);
            while at < to {
                asm!("ic ivau, {}", in(reg) at);
                at += iline;
            }
            asm!("dsb ish", "isb");
        }
    }
}

/// A machine that goes away gives its code memory back.
#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
impl Drop for Jit {
    fn drop(&mut self) {
        if !self.code.is_null() {
            unsafe { exec::unmap(self.code, CODE_BYTES) };
            self.code = std::ptr::null_mut();
        }
    }
}

/// A load the fast path did not take: the same reads `step_instruction`
/// performs, widened or sign-extended as its kind says. The status word
/// comes back in r0 (0 = a value in r1), for the caller's branch.
extern "C" fn load_slow(memory: *mut Memory, address: u32, kind: u32) -> u64 {
    let memory = unsafe { &mut *memory };
    let value = match kind {
        0 => memory.read_u8(address).map(|byte| byte as i8 as i32 as u32),
        1 => memory.read_u16(address).map(|half| half as i16 as i32 as u32),
        3 => memory.read_u8(address).map(u32::from),
        4 => memory.read_u16(address).map(u32::from),
        _ => memory.read_u32(address),
    };
    match value {
        Ok(value) => u64::from(value) << 32,
        Err(_) => 1,
    }
}

/// A store the fast path did not take (0 SB, 1 SH, 2 SW and SWC1, whose
/// writes `write_u*` perform with the same range, alignment and generation
/// rules). Nonzero in r0 means the interpreter re-runs it for the error.
extern "C" fn store_slow(memory: *mut Memory, address: u32, value: u32, kind: u32) -> u32 {
    let memory = unsafe { &mut *memory };
    let written = match kind {
        0 => memory.write_u8(address, value as u8),
        1 => memory.write_u16(address, value as u16),
        _ => memory.write_u32(address, value),
    };
    u32::from(written.is_err())
}

/// DIV/DIVU into HI and LO, with the interpreter's edge cases: division by
/// zero, and the signed minimum over -1.
extern "C" fn divide(cpu: *mut Cpu, a: u32, b: u32, signed: u32) {
    let cpu = unsafe { &mut *cpu };
    if signed != 0 {
        let (dividend, divisor) = (a as i32, b as i32);
        let (lo, hi) = if divisor == 0 {
            (if dividend < 0 { 1 } else { u32::MAX }, a)
        } else if dividend == i32::MIN && divisor == -1 {
            (i32::MIN as u32, 0)
        } else {
            ((dividend / divisor) as u32, (dividend % divisor) as u32)
        };
        cpu.lo = lo;
        cpu.hi = hi;
    } else {
        let (lo, hi) = match a.checked_div(b) {
            Some(quotient) => (quotient, a % b),
            None => (if a <= 0xffff { 0xffff } else { u32::MAX }, a),
        };
        cpu.lo = lo;
        cpu.hi = hi;
    }
}

/// COP1 arithmetic through the interpreter's own `Fpu`, so flags, rounding
/// and error cases are computed by the same code: 0 means it succeeded, and
/// a fault is rolled back so the interpreter's re-run is the single
/// execution it would have done alone.
extern "C" fn fpu_execute(cpu: *mut Cpu, instruction: u32) -> u32 {
    let cpu = unsafe { &mut *cpu };
    // Fpu::execute commits a destination only after finish succeeds. The exception
    // flags in FCR31 are the sole change to undo on a fault.
    let saved = cpu.fpu.fcr31;
    if cpu.fpu.execute(instruction).is_err() {
        cpu.fpu.fcr31 = saved;
        1
    } else {
        0
    }
}

impl Psp {
    /// Compiles and turns the block at the current pc: its instruction count
    /// and whether its last step needs the interpreter, or None when nothing
    /// runs here and `plain_run` takes one instruction as it always has.
    #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
    pub(super) fn run_block(&mut self, budget: u64) -> Option<(u64, bool)> {
        // One instruction is `plain_step`'s contract; a delay slot is only
        // ever reached through its branch, and `special` addresses (import
        // stubs, dynamic targets, the kernel's returns) are the kernel's.
        if !self.jit.enabled || budget < 2 || self.cpu.in_delay_slot() || self.special(self.cpu.pc) {
            return None;
        }
        if self.jit.hot.is_empty() {
            self.jit.hot = vec![HOT_EMPTY; HOT_SLOTS];
        }
        // The interpreter's per-instruction reservation protocol, around the
        // whole run of blocks: a stale reservation is cleared before it, and
        // a pending one follows the writes to their final generation after it
        // (nothing else can write in between: blocks never call the kernel).
        let generation = self.memory.write_generation();
        if self.cpu.reservation_stale(generation) {
            self.cpu.clear_reservation();
        }
        let ram = self.memory.ram_ptr();
        let versions = self.memory.page_versions_ptr();
        let memory = &mut self.memory as *mut Memory;
        let cpu = &mut self.cpu as *mut Cpu;
        let mut total: u64 = 0;
        let mut flagged_exit = false;
        // Block after block while the machine is where `plain_run` would carry
        // on by itself: budget left, no delay slot pending, and a block at the
        // pc (a `special` address never has one: the table is emptied
        // whenever the special words change).
        loop {
            let pc = self.cpu.pc;
            let slot = (pc >> 2) as usize & (HOT_SLOTS - 1);
            let mut hot = self.jit.hot[slot];
            // SAFETY: a hot slot's page is a RAM page, which `versions` covers.
            if hot.pc != pc || unsafe { *versions.add(hot.page as usize) } != hot.version {
                match self.hot_slot(pc) {
                    Some(found) => hot = found,
                    None => break,
                }
            }
            // A flagged block counts the interpreter's step after it, so it may
            // not fill the budget: that keeps `most` exact.
            if u64::from(hot.need) > budget - total {
                break;
            }
            #[cfg(target_arch = "arm")]
            let result = {
                let block: extern "C" fn(*mut Cpu, *mut u8, *mut Memory, *mut u32) -> u32 =
                    unsafe { std::mem::transmute(self.jit.code.add(hot.code as usize)) };
                block(cpu, ram, memory, versions)
            };
            // The blocks of one call go on to each other as the budget allows (what they have run is
            // in the result): it is handed to them with the hot table and the code memory.
            #[cfg(target_arch = "aarch64")]
            let result = {
                let block: extern "C" fn(*mut Cpu, *mut u8, *mut Memory, *mut u32, u64, *const Hot, *const u32) -> u32 =
                    unsafe { std::mem::transmute(self.jit.code.add(hot.code as usize)) };
                block(cpu, ram, memory, versions, budget - total, self.jit.hot.as_ptr(), self.jit.code)
            };
            total += u64::from(result & COUNT);
            if result & FLAG != 0 {
                flagged_exit = true;
                break;
            }
            if budget - total < 2 || self.cpu.in_delay_slot() {
                break;
            }
        }
        let generation = self.memory.write_generation();
        self.cpu.refresh_reservation(generation);
        (total != 0).then_some((total, flagged_exit))
    }

    /// The block for `pc`, found or compiled by way of the slot tables and filed in the hot table; None
    /// when `pc` is a special address, the compiler declines it, or nothing is compiled there.
    #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
    #[cold]
    fn hot_slot(&mut self, pc: u32) -> Option<Hot> {
        if self.special(pc) {
            return None;
        }
        let offset = pc.wrapping_sub(memory::RAM_BASE) as usize;
        let page = offset >> 12;
        let word = (offset >> 2) & 1023;
        let index = self.jit.slot(page, word);
        // An entry from an older version of the page is compiled again; the
        // compiler's decision (including declining) is only reconsidered
        // when the page changes underneath it.
        let index = match index {
            Some(index) if self.jit.entries[index].version == self.memory.page_version(page) => index,
            _ => self.compile_block(pc, page, word)?,
        };
        let entry = self.jit.entries[index];
        if entry.count & COUNT == 0 {
            return None;
        }
        let need = (entry.count & COUNT) + (entry.count >> 31);
        let hot = Hot { pc, code: entry.offset, need, page: page as u32, version: entry.version, count: entry.count };
        // A full code memory flushed everything while compiling, the hot
        // table included: the slot is filed after that.
        let slot = (pc >> 2) as usize & (HOT_SLOTS - 1);
        self.jit.hot[slot] = hot;
        Some(hot)
    }

    #[cfg(not(any(target_arch = "arm", target_arch = "aarch64")))]
    pub(super) fn run_block(&mut self, _budget: u64) -> Option<(u64, bool)> {
        None
    }

    /// Compiles the block at `pc` and files it under (page, word): its
    /// entry, or None when the interpreter runs this address (then a
    /// zero-count entry waits for the page to change before it is tried
    /// again, and nothing is marked as compiled source).
    #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
    fn compile_block(&mut self, pc: u32, page: usize, word: usize) -> Option<usize> {
        if self.jit.code.is_null() {
            self.jit.code = unsafe { exec::map(CODE_BYTES) };
            if self.jit.code.is_null() {
                self.jit.enabled = false;
                return None;
            }
            // The AArch64 blocks jump to shared stubs at the start of code memory.
            #[cfg(target_arch = "aarch64")]
            {
                let stubs = compile_a64::stubs();
                unsafe {
                    exec::writable(true);
                    std::ptr::copy_nonoverlapping(stubs.as_ptr(), self.jit.code, stubs.len());
                    exec::writable(false);
                    exec::flush_icache(self.jit.code, stubs.len());
                }
                self.jit.used = stubs.len();
                self.jit.reserved = stubs.len();
            }
        }
        // A block's jumps to the stubs are relative, so it must be compiled for the place it will
        // have: room for the largest is made first (the code memory dropped when it is not there).
        if self.jit.used + MAX_BLOCK_WORDS > CODE_BYTES / 4 {
            self.jit.flush();
        }
        #[cfg(target_arch = "arm")]
        let compiled = compile::block(&*self, pc);
        #[cfg(target_arch = "aarch64")]
        let compiled = compile_a64::block(&*self, pc, self.jit.used);
        let (count, version, offset) = match compiled {
            Some((code, count, flagged)) => {
                assert!(code.len() <= MAX_BLOCK_WORDS, "a block of {} words", code.len());
                // Mark the page as holding compiled source before filing the
                // block: a later write then bumps its version and the block
                // is compiled again from the new words.
                let version = self.memory.mark_code(page);
                let offset = self.jit.used;
                unsafe {
                    let at = self.jit.code.add(offset);
                    exec::writable(true);
                    std::ptr::copy_nonoverlapping(code.as_ptr(), at, code.len());
                    exec::writable(false);
                    exec::flush_icache(at, code.len());
                }
                self.jit.used += code.len();
                (count | (u32::from(flagged) << 31), version, offset)
            }
            None => (0, self.memory.page_version(page), 0),
        };
        let index = match self.jit.slot(page, word) {
            Some(index) => index,
            None => {
                self.jit.entries.push(Entry::default());
                self.jit.entries.len() - 1
            }
        };
        self.jit.entries[index] = Entry { pc, offset: offset as u32, count, version };
        self.jit.set_slot(page, word, index);
        (count & COUNT != 0).then_some(index)
    }

    /// Turns the JIT on or off (only ever on where blocks compile); a change
    /// drops every compiled block, so the next run compiles under the
    /// machine's current state again.
    pub fn set_jit(&mut self, on: bool) {
        let enabled = on && cfg!(any(target_arch = "arm", target_arch = "aarch64"));
        if self.jit.enabled != enabled {
            self.jit.enabled = enabled;
            self.jit.flush();
        }
    }

    /// Whether blocks compile and run (always off on non-ARM builds).
    pub fn jit_enabled(&self) -> bool {
        self.jit.enabled
    }

    /// (code address, guest pc) of every block compiled so far, for tests.
    pub fn jit_blocks(&self) -> Vec<(usize, u32)> {
        self.jit.compiled()
    }
}

#[test]
fn a_faulting_compiled_fpu_instruction_leaves_the_interpreter_the_original_state() {
    let mut cpu = Cpu::new(0x0880_0000);
    cpu.fpu.fcr31 = 1 << 11; // trap invalid operations
    cpu.fpu.r[1] = (-1.0_f32).to_bits();
    cpu.fpu.r[2] = 123;
    let before = cpu.fpu.clone();
    let sqrt = 0x4600_0884; // sqrt.s f2, f1
    assert_eq!(fpu_execute(&mut cpu, sqrt), 1);
    assert_eq!(cpu.fpu, before);
    assert!(cpu.fpu.execute(sqrt).is_err());
    assert_ne!(cpu.fpu.fcr31, before.fcr31);
}
