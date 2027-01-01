//! The SH-4 recompiler: blocks of guest code in main RAM translated to A64, run in place of the interpreter on a
//! 64-bit ARM host (the Pi 5). Anywhere else `Jit::run` never runs a block, so the interpreter does everything; the
//! translator itself is plain Rust that is tested on any host.
//!
//! `Dreamcast::run` offers each turn to `Jit::run` first. It runs a block when one starts at the PC (translating it
//! when it has none) and tells how many cycles it took, or declines: the CPU is between a branch and its slot, or asleep,
//! or the PC is not main RAM (or is the page of the boot ROM's stubs), or the block's first instruction is one the
//! interpreter has to do, and the interpreter steps that one instruction. The RAM pages blocks were made from are marked
//! in `Machine::code_pages`; a write into one is logged in `Machine::code_dirty` and the blocks it touched are dropped
//! before the next run.

pub mod a64;
pub mod compile;

use crate::cpu::{Bus, Sh4};
use crate::machine::Machine;
use compile::{Helpers, Offsets};

/// Entries of the block table, by the guest address.
const SLOTS: usize = compile::CHAIN_SLOTS;
/// Bytes of executable memory.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
const CODE_BYTES: usize = 64 << 20;
/// Words that must be free before another block is translated.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
const ROOM: usize = 16 << 10;

/// Counters: blocks translated, block runs, guest instructions run natively, blocks dropped because the code under
/// them was written to, whole-cache flushes, and turns left to the interpreter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub translated: u64,
    pub runs: u64,
    pub instructions: u64,
    pub invalidated: u64,
    pub flushes: u64,
    pub declined: u64,
}

/// What a running block is given besides the CPU and the machine: where main RAM is and the two tables it checks.
#[repr(C)]
struct Context {
    ram: *mut u8,
    areas: *const u8,
    pages: *const u8,
    chain: *const ChainEntry,
}

/// What a block reads to go on to the next one by itself: the guest address (`u32::MAX` for none) and where that
/// block's body is.
#[derive(Clone, Copy)]
#[repr(C)]
struct ChainEntry {
    pc: u32,
    _pad: u32,
    code: u64,
}

const NO_BLOCK: ChainEntry = ChainEntry { pc: u32::MAX, _pad: 0, code: 0 };

#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
struct Info {
    pc: u32,
    /// Where the code is, in words from the start of the code memory; `usize::MAX` for a block the interpreter does.
    code: usize,
    length: u32,
    ranges: Vec<(u32, u32)>,
    alive: bool,
}

#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub struct Jit {
    pub enabled: bool,
    /// Debugging: print each block before it runs and the pc it leaves.
    pub trace: bool,
    /// Debugging: the first blocks dropped and the writes that dropped them.
    pub dropped: Vec<String>,
    pub stats: Stats,
    /// Block ids plus one by the guest address; 0 for none.
    table: Vec<u32>,
    /// The same slots as `table`, for the blocks themselves to read.
    chain: Vec<ChainEntry>,
    infos: Vec<Info>,
    /// The ids of the blocks that have bytes in each 4 KiB page of main RAM.
    by_page: Vec<Vec<u32>>,
    areas: Box<[u8; 64]>,
    context: Box<Context>,
    offsets: Offsets,
    helpers: Helpers,
    #[cfg(target_arch = "aarch64")]
    code: Option<native::CodeMemory>,
}

impl Jit {
    pub fn new(enabled: bool) -> Jit {
        let mut areas = Box::new([0u8; 64]);
        for a in [0x03, 0x23, 0x2B, 0x33] {
            areas[a] = 1;
        }
        Jit {
            enabled,
            trace: false,
            dropped: Vec::new(),
            stats: Stats::default(),
            table: vec![0; SLOTS],
            chain: vec![NO_BLOCK; SLOTS],
            infos: Vec::new(),
            by_page: vec![Vec::new(); crate::machine::RAM_SIZE >> 12],
            areas,
            context: Box::new(Context { ram: std::ptr::null_mut(), areas: std::ptr::null(), pages: std::ptr::null(), chain: std::ptr::null() }),
            offsets: Offsets::new(),
            helpers: Helpers {
                read: jit_read as usize,
                write: jit_write as usize,
                pref: jit_pref as usize,
                interp: jit_interp as usize,
                fpu: jit_fpu as usize,
                slot: jit_slot as usize,
                delay: jit_delay as usize,
            },
            #[cfg(target_arch = "aarch64")]
            code: None,
        }
    }

    /// Whether this host can run translated code at all.
    pub fn supported() -> bool {
        cfg!(target_arch = "aarch64")
    }

    /// Runs the block at the CPU's PC if there is one: the cycles it took. None leaves the turn to the interpreter.
    #[cfg(not(target_arch = "aarch64"))]
    pub fn run(&mut self, _cpu: &mut Sh4, _m: &mut Machine, _budget: u64) -> Option<u64> {
        None
    }

    #[cfg(target_arch = "aarch64")]
    pub fn run(&mut self, cpu: &mut Sh4, m: &mut Machine, budget: u64) -> Option<u64> {
        if !self.enabled || cpu.delay.is_some() || cpu.sleeping {
            return None;
        }
        let pc = cpu.pc;
        if pc & 1 != 0 || !compile::is_ram(pc) || pc & 0x1FFF_F000 == 0x0C00_0000 {
            return None;
        }
        if self.code.is_none() {
            self.code = Some(native::CodeMemory::new()?);
        }
        if !m.code_dirty.is_empty() {
            self.invalidate(m);
        }
        let slot = (pc >> 1) as usize & (SLOTS - 1);
        let id = match self.table[slot] {
            0 => self.compile(pc, m),
            id if self.infos[id as usize - 1].pc == pc => id as usize - 1,
            _ => self.compile(pc, m),
        };
        let info = &self.infos[id];
        if info.code == usize::MAX {
            self.stats.declined += 1;
            return None;
        }
        self.context.ram = m.ram.as_mut_ptr();
        self.context.areas = self.areas.as_ptr();
        self.context.pages = m.code_pages.as_ptr();
        self.context.chain = self.chain.as_ptr();
        let entry = self.code.as_ref()?.at(info.code);
        // Safety: the block was made by `compile::translate` for this host and its code memory is executable.
        let block: extern "C" fn(*mut Sh4, *mut Machine, *const Context, u64) -> u64 = unsafe { std::mem::transmute(entry) };
        if self.trace {
            println!("  block at {pc:08x} ({} instructions)", info.length);
        }
        let cycles = block(cpu, m, &*self.context, budget.max(1)) as u32 as u64;
        if self.trace {
            println!("    -> {cycles} cycles, pc {:08x}", cpu.pc);
        }
        self.stats.runs += 1;
        self.stats.instructions += cycles;
        // A block that left before its first instruction (an access it cannot do in line, which the interpreter
        // must raise or do) has made no progress: the interpreter's turn.
        (cycles > 0).then_some(cycles)
    }

    /// Translates the block at `pc` and puts it in the table: its id.
    #[cfg(target_arch = "aarch64")]
    fn compile(&mut self, pc: u32, m: &mut Machine) -> usize {
        if !self.code.as_ref().is_some_and(|c| c.fits(ROOM)) {
            self.flush(m);
        }
        let block = {
            let ram = &m.ram;
            let mem = |a: u32| -> Option<u16> {
                if !compile::is_ram(a) {
                    return None;
                }
                let at = (a & 0x00FF_FFFF) as usize;
                let b = ram.get(at..at + 2)?;
                Some(u16::from_le_bytes([b[0], b[1]]))
            };
            compile::translate(pc, &mem, &self.offsets, &self.helpers)
        };
        let slot = (pc >> 1) as usize & (SLOTS - 1);
        let (code, length, ranges) = match block {
            Some(b) => {
                let code_memory = self.code.as_mut().expect("code memory");
                let at = code_memory.append(&b.words);
                self.chain[slot] = ChainEntry { pc, _pad: 0, code: code_memory.at(at + b.body) as u64 };
                (at, b.length, b.ranges)
            }
            None => {
                self.chain[slot] = NO_BLOCK;
                let at = pc & 0x00FF_FFFF;
                (usize::MAX, 0, vec![(at, at + 4)])
            }
        };
        let id = self.infos.len();
        for &(start, end) in &ranges {
            for page in (start >> 12)..=((end.max(start + 1) - 1) >> 12) {
                let page = page as usize % self.by_page.len();
                self.by_page[page].push(id as u32);
                m.code_pages[page] = 1;
            }
        }
        self.infos.push(Info { pc, code, length, ranges, alive: true });
        self.table[(pc >> 1) as usize & (SLOTS - 1)] = id as u32 + 1;
        self.stats.translated += 1;
        id
    }

    /// Drops every block.
    #[cfg(target_arch = "aarch64")]
    fn flush(&mut self, m: &mut Machine) {
        self.table.fill(0);
        self.chain.fill(NO_BLOCK);
        self.infos.clear();
        for p in &mut self.by_page {
            p.clear();
        }
        m.code_pages.fill(0);
        m.code_dirty.clear();
        if let Some(c) = &mut self.code {
            c.reset();
        }
        self.stats.flushes += 1;
    }

    /// Drops the blocks the logged writes landed in.
    #[cfg(target_arch = "aarch64")]
    fn invalidate(&mut self, m: &mut Machine) {
        let dirty = std::mem::take(&mut m.code_dirty);
        if dirty.len() > 4096 {
            self.flush(m);
            return;
        }
        for w in dirty {
            let (lo, size) = (w & 0x00FF_FFFF, w >> 24);
            let hi = lo + size.max(1);
            let page = (lo >> 12) as usize;
            let ids = std::mem::take(&mut self.by_page[page]);
            let mut keep = Vec::with_capacity(ids.len());
            for id in ids {
                let info = &mut self.infos[id as usize];
                if !info.alive {
                    continue;
                }
                if info.ranges.iter().any(|&(s, e)| s < hi && lo < e) {
                    info.alive = false;
                    self.stats.invalidated += 1;
                    if self.dropped.len() < 40 {
                        self.dropped.push(format!("block at {:08x} ({} instructions, ranges {:x?}) dropped by a write of {size} bytes at RAM offset {lo:06x}", info.pc, info.length, info.ranges));
                    }
                    let slot = (info.pc >> 1) as usize & (SLOTS - 1);
                    if self.table[slot] == id + 1 {
                        self.table[slot] = 0;
                        self.chain[slot] = NO_BLOCK;
                    }
                } else {
                    keep.push(id);
                }
            }
            if keep.is_empty() {
                m.code_pages[page] = 0;
            }
            self.by_page[page] = keep;
        }
    }

    /// Guest instructions in the block at `pc`, if there is one (for the tests and the statistics).
    pub fn block_length(&self, pc: u32) -> Option<u32> {
        let id = *self.table.get((pc >> 1) as usize & (SLOTS - 1))? as usize;
        let info = self.infos.get(id.checked_sub(1)?)?;
        (info.pc == pc && info.alive).then_some(info.length)
    }
}

// ---- what the blocks call ----

/// How often each helper was called (read, write, pref, interp, fpu): for finding what the blocks leave to Rust.
pub static HELPER_CALLS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

fn count(helper: usize) {
    HELPER_CALLS[helper].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}


extern "C" fn jit_read(m: *mut Machine, addr: u32, size: u32) -> u32 {
    // Safety: the block was given this machine and nothing else holds it while the block runs.
    count(0);
    let m = unsafe { &mut *m };
    match size {
        1 => m.read8(addr).unwrap_or(0) as u32,
        2 => m.read16(addr).unwrap_or(0) as u32,
        _ => m.read32(addr).unwrap_or(0),
    }
}

extern "C" fn jit_write(m: *mut Machine, addr: u32, value: u32, size: u32) {
    count(1);
    let m = unsafe { &mut *m };
    let _ = match size {
        1 => m.write8(addr, value as u8),
        2 => m.write16(addr, value as u16),
        _ => m.write32(addr, value),
    };
}

extern "C" fn jit_pref(m: *mut Machine, addr: u32) {
    count(2);
    let m = unsafe { &mut *m };
    m.pref(addr);
}

/// One instruction by the interpreter; not 0 when the next one is not the one after it.
extern "C" fn jit_interp(cpu: *mut Sh4, m: *mut Machine) -> u32 {
    count(3);
    let (cpu, m) = unsafe { (&mut *cpu, &mut *m) };
    let pc = cpu.pc;
    m.pc = pc;
    cpu.step(m);
    (cpu.pc != pc.wrapping_add(2) || cpu.delay.is_some() || cpu.sleeping) as u32
}

/// One floating-point instruction; not 0 when it raised an exception.
extern "C" fn jit_fpu(cpu: *mut Sh4, m: *mut Machine, op: u32, pc: u32, t: u32) -> u32 {
    count(4);
    let (cpu, m) = unsafe { (&mut *cpu, &mut *m) };
    cpu.sr = cpu.sr & !1 | t & 1;
    m.pc = pc;
    !cpu.jit_fpu(m, op, pc) as u32
}

/// The delay slot at `pc` of a branch to `target`; not 0 when it raised an exception.
extern "C" fn jit_slot(cpu: *mut Sh4, m: *mut Machine, op: u32, pc: u32, target: u32) -> u32 {
    count(3);
    let (cpu, m) = unsafe { (&mut *cpu, &mut *m) };
    cpu.pc = pc;
    cpu.delay = Some(target);
    m.pc = pc;
    !cpu.step_op(m, op) as u32
}

extern "C" fn jit_delay(cpu: *mut Sh4, target: u32) {
    unsafe { (*cpu).delay = Some(target) };
}

#[cfg(target_arch = "aarch64")]
mod native {
    use super::CODE_BYTES;
    use std::ffi::c_void;

    unsafe extern "C" {
        fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> i32;
    }

    /// Executable storage, mapped on first use.
    pub struct CodeMemory {
        pointer: *mut u32,
        used: usize,
    }

    impl CodeMemory {
        pub fn new() -> Option<Self> {
            // PROT_READ | PROT_WRITE | PROT_EXEC; MAP_PRIVATE | MAP_ANONYMOUS.
            let p = unsafe { mmap(std::ptr::null_mut(), CODE_BYTES, 7, 0x02 | 0x20, -1, 0) };
            (p as isize != -1).then_some(Self { pointer: p.cast(), used: 0 })
        }

        pub fn fits(&self, words: usize) -> bool {
            words <= CODE_BYTES / 4 - self.used
        }

        /// Empties it; every block translated so far must be translated again.
        pub fn reset(&mut self) {
            self.used = 0;
        }

        /// Puts `words` (which fit) in and makes them runnable; where they are, in words from the start.
        pub fn append(&mut self, words: &[u32]) -> usize {
            assert!(self.fits(words.len()), "code past its memory");
            let at = self.used;
            let destination = unsafe { self.pointer.add(at) };
            unsafe {
                std::ptr::copy_nonoverlapping(words.as_ptr(), destination, words.len());
                publish(destination, words.len());
            }
            self.used += words.len();
            at
        }

        /// The address of the code `offset` words from the start.
        pub fn at(&self, offset: usize) -> *const u32 {
            unsafe { self.pointer.add(offset) }
        }
    }

    impl Drop for CodeMemory {
        fn drop(&mut self) {
            unsafe { munmap(self.pointer.cast(), CODE_BYTES) };
        }
    }

    /// Makes code written as data visible to instruction fetch.
    unsafe fn publish(start: *const u32, words: usize) {
        use core::arch::asm;
        unsafe {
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
