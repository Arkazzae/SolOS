//! The DS dynarec: guest ARM and Thumb blocks translated to the host's A32 (the Zero 2 W's
//! Cortex-A53, and the Pi 5 running the 32-bit build) or A64 (the 64-bit Pi 5 and the TrimUI).
//! Elsewhere the interpreter runs alone; the translators themselves are plain Rust that any host
//! can run (they are tested here).
//!
//! `Nds::run_until` offers each instruction's turn to `Jit::run` first: when a block starts at
//! the PC and its worst-case cycles end before the next event the machine must handle (a due
//! service, the other CPU's turn, the frame's edge), the block runs, the CPU's registers and
//! flags updated as stepping its instructions would have, and its cycles are the interpreter's.
//! A block holds only instructions the translator handles; anything else, and any code outside
//! RAM, is left to the interpreter, which steps one instruction and offers the next PC again.
//! The 4 KiB RAM pages blocks come from are watched: after a write into one (by a CPU, a DMA or a
//! decompressor; often only data next to the code) its blocks compare the guest bytes they were
//! made from with RAM before they run again, and a block whose bytes changed is translated anew.

pub mod arm;
pub mod a64;
pub mod compile;
pub mod compile_a64;
pub mod decode;

use crate::cpu::Cpu;
use crate::hardware::BusView;
#[cfg(not(target_arch = "aarch64"))]
#[cfg_attr(not(target_arch = "arm"), allow(unused_imports))]
use compile::{chain_stub, translate};
#[cfg(target_arch = "aarch64")]
use compile_a64::{chain_stub, translate};
use decode::Helpers;

/// Counters: blocks translated, block runs, instructions run natively, blocks found stale (their
/// source had changed), blocks whose page was written to but whose source had not changed, blocks
/// held back because an event was due, and offers with nothing to run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub translated: u64,
    pub runs: u64,
    pub instructions: u64,
    pub stale: u64,
    pub rechecked: u64,
    pub declined: u64,
    pub left: u64,
}

/// Instructions in a block at most.
const LIMIT: u32 = 24;
/// Entries of each core's block table (the generated chain code hashes the same way).
const SLOTS: usize = 1 << 16;
/// Guest bytes kept for the source checks before the code memory is emptied with them.
#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
const SOURCE_BYTES: usize = 4 << 20;

/// What every lookup reads of a block, packed into 32 bytes: the table is walked once per block
/// run, and on the Zero a bigger one costs a cache and TLB miss nearly every time.
#[derive(Clone, Copy)]
#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
#[repr(C)]
struct Entry {
    /// The guest address with the Thumb state in bit 0 (`EMPTY.key` for no block).
    key: u32,
    /// The host code as a word offset into the code memory, plus one; 0 for an instruction left
    /// to the interpreter.
    code: u32,
    /// The two pages its bytes sit in (`Hardware::code_versions` indices, 11 bits each), its
    /// instruction count above them and, in the top bit, whether it may write memory.
    packed: u32,
    /// Those pages' versions and `Hardware::code_epoch` when its bytes were last known unchanged.
    versions: [u32; 2],
    epoch: u32,
    /// `Chain::stamp` when Rust last looked at it: translated code that jumps to blocks by itself
    /// takes this entry only while it is the current stamp, and goes through Rust otherwise.
    chain: u32,
    _pad: u32,
}

/// An entry no address matches (instructions are never fetched from the top of memory).
const EMPTY: Entry = Entry { key: u32::MAX, code: 0, packed: 0, versions: [0; 2], epoch: 0, chain: 0, _pad: 0 };

/// Where a block's guest bytes are kept in `Jit::kept`, and how many: read only to check them.
#[derive(Clone, Copy, Default)]
#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
struct Origin {
    start: u32,
    bytes: u32,
}

/// One core's blocks, by a hash of their address; allocated on first use.
#[derive(Default)]
#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
struct Table {
    entries: Vec<Entry>,
    origins: Vec<Origin>,
}

pub struct Jit {
    pub enabled: bool,
    pub stats: Stats,
    /// Whether the block `run` last ran may have written memory.
    pub stored: bool,
    tables: [Table; 2],
    /// Every block's guest bytes, in the order they were translated.
    kept: Vec<u8>,
    /// The translator's output buffer, handed back after each block is copied out.
    words: Vec<u32>,
    #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
    code: Option<native::CodeMemory>,
    /// Whether blocks may jump to the block after them by themselves, while the scheduler would
    /// have run it next anyway (the default where the translator supports it).
    pub chaining: bool,
    /// Where each core's chain code is in the code memory (its address), 0 when there is none.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    stubs: [usize; 2],
    /// Loops (the address of their head, per core) that change something on every trip, whose
    /// blocks chain through their jump back instead of returning to the scheduler each time.
    heads: [Vec<u32>; 2],
    /// How often the scheduler found the loop at a head (per core) had changed something.
    changes: std::collections::HashMap<(bool, u32), u8>,
}

impl Jit {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            stats: Stats::default(),
            stored: false,
            tables: Default::default(),
            kept: Vec::new(),
            words: Vec::new(),
            #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
            code: None,
            chaining: true,
            stubs: [0; 2],
            heads: Default::default(),
            changes: Default::default(),
        }
    }

    /// The scheduler saw the loop at `head` change something on a trip. After a few such trips its
    /// blocks are translated to chain through the jump back (the loop is no idle loop to skip), and
    /// the blocks that may jump to it are dropped to be translated again.
    pub fn loop_changed(&mut self, arm9: bool, head: u32) {
        const TRIPS: u8 = 4;
        const HEADS: usize = 256;
        if self.changes.len() > 4096 {
            self.changes.clear();
        }
        let count = self.changes.entry((arm9, head)).or_insert(0);
        *count = count.saturating_add(1);
        if *count != TRIPS || !self.chaining {
            return;
        }
        let core = usize::from(arm9);
        if self.heads[core].len() >= HEADS || self.stubs[core] == 0 {
            return;
        }
        self.heads[core].push(head);
        // (The blocks within a jump back of the head, in either state.)
        let entries = &mut self.tables[core].entries;
        if entries.is_empty() {
            return;
        }
        for offset in (0..=128u32).step_by(2) {
            for thumb in 0..2u32 {
                let pc = head.wrapping_add(offset);
                let slot = ((pc >> 1) as usize ^ (pc >> 17) as usize) & (SLOTS - 1);
                if entries[slot].key == pc | thumb {
                    entries[slot] = EMPTY;
                }
            }
        }
    }

    /// Whether this host can run translated code at all.
    pub fn supported() -> bool {
        cfg!(any(target_arch = "arm", target_arch = "aarch64"))
    }

    /// The block at `pc` (translated if need be), known good, or None if there is none.
    #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
    fn lookup(&mut self, arm9: bool, pc: u32, thumb: bool, bus: &mut BusView<'_>) -> Option<Entry> {
        let key = pc | u32::from(thumb);
        let core = usize::from(arm9);
        let slot = ((pc >> 1) as usize ^ (pc >> 17) as usize) & (SLOTS - 1);
        if self.tables[core].entries.is_empty() {
            for table in &mut self.tables {
                if table.entries.is_empty() {
                    *table = Table { entries: vec![EMPTY; SLOTS], origins: vec![Origin::default(); SLOTS] };
                }
            }
        }
        let mut entry = self.tables[core].entries[slot];
        let hw = &*bus.hw;
        let stamp = hw.chain.stamp;
        let current = entry.key == key
            && entry.epoch == hw.code_epoch
            && hw.code_versions[(entry.packed & 0x7ff) as usize] == entry.versions[0]
            && hw.code_versions[(entry.packed >> 11 & 0x7ff) as usize] == entry.versions[1];
        if !current {
            entry = self.refresh(core, slot, key, entry, arm9, bus)?;
        } else if entry.chain != stamp {
            // Known good now: translated code may jump to it without asking.
            entry.chain = stamp;
            self.tables[core].entries[slot].chain = stamp;
        }
        if entry.code == 0 {
            self.stats.left += 1;
            return None;
        }
        Some(entry)
    }

    /// Translates the block at `pc` without running it (for tests).
    #[cfg(all(test, any(target_arch = "arm", target_arch = "aarch64")))]
    pub fn prepare(&mut self, arm9: bool, pc: u32, bus: &mut BusView<'_>) {
        let _ = self.lookup(arm9, pc, false, bus);
    }

    /// Runs the block at the CPU's PC if there is one that fits in `budget` cycles; its cycles.
    /// Blocks may go on by themselves into the blocks they lead to, while their cycles are fewer
    /// than `deadline`.
    #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
    pub fn run(&mut self, arm9: bool, cpu: &mut Cpu, bus: &mut BusView<'_>, budget: u32, deadline: u32) -> Option<u32> {
        let core = usize::from(arm9);
        let entry = self.lookup(arm9, cpu.r[15], cpu.thumb(), bus)?;
        // Only an event due this very cycle holds a block back: one that ends a few dozen cycles
        // past the next event just lets it happen a little late, the way a coarser slice would.
        if budget == 0 {
            self.stats.declined += 1;
            return None;
        }
        self.stats.runs += 1;
        self.stats.instructions += u64::from(entry.packed >> 22 & 127);
        // Safety: `entry.code` is a block this module translated, in memory it maps, with the
        // entry convention `translate` wrote: the CPU and the bus in the first two argument
        // registers, the cycles in the first result register.
        let memory = self.code.as_ref()?;
        if let Some((read, write)) = if arm9 { bus.hw.fast_pages() } else { bus.hw.fast_pages7() } {
            cpu.fast = [read, write];
        }
        // The chain this run may become: how long it may go on, and the clock it starts from.
        let chain = &mut bus.hw.chain;
        chain.deadline = if self.stubs[core] != 0 { deadline } else { 0 };
        (chain.spent, chain.shift, chain.stored) = (0, u32::from(!arm9), 0);
        chain.base = bus.hw.now;
        let run: extern "C" fn(*mut Cpu, *mut std::ffi::c_void) -> u32 =
            unsafe { std::mem::transmute(memory.at(entry.code as usize - 1)) };
        let cycles = run(cpu, (bus as *mut BusView<'_>).cast());
        // The clock as the scheduler would have left it at the start of the last block that ran.
        let chain = &bus.hw.chain;
        bus.hw.now = chain.base + (u64::from(chain.spent) << chain.shift);
        self.stored = entry.packed >> 31 != 0 || bus.hw.chain.stored != 0;
        Some(cycles)
    }

    /// The block at `key` once its slot's `entry` is not known good: kept if its bytes are still
    /// in RAM (a write into its pages, or a remapping, often leaves them alone), else translated.
    #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
    fn refresh(&mut self, core: usize, slot: usize, key: u32, entry: Entry, arm9: bool, bus: &mut BusView<'_>) -> Option<Entry> {
        let (pc, thumb) = (key & !1, key & 1 != 0);
        let unit = if thumb { 2 } else { 4 };
        let memory = match &mut self.code {
            Some(memory) => memory,
            slot => {
                let memory = slot.insert(native::CodeMemory::new()?);
                install_stubs(memory, &self.tables, &mut self.stubs, self.chaining);
                memory
            }
        };
        if arm9 && bus.hw.fast_pages().is_none() {
            bus.hw.build_fast_pages(bus.tcm);
        }
        if !arm9 && bus.hw.fast_pages7().is_none() {
            bus.hw.build_fast_pages7();
        }
        let pages = if arm9 { bus.hw.fast_pages() } else { bus.hw.fast_pages7() }.unwrap_or_default();
        let source = bus.code(pc, LIMIT as usize * unit)?;
        let origin = self.tables[core].origins[slot];
        let (start, bytes) = (origin.start as usize, origin.bytes as usize);
        let mut entry = entry;
        if entry.key == key && source.get(..bytes) == self.kept.get(start..start + bytes) {
            self.stats.rechecked += 1;
        } else {
            if entry.key == key {
                self.stats.stale += 1;
            }
            let mut helpers = native::helpers(pages, self.stubs[core]);
            helpers.chain_loops = self.heads[core].iter().any(|&head| pc.wrapping_sub(head) <= 128);
            let t = translate(source, pc, thumb, arm9, &helpers, LIMIT, std::mem::take(&mut self.words));
            // The bytes the decision rests on: those translated, or the instruction left over.
            let length = t.bytes.max(unit);
            if !memory.fits(t.words.len()) || self.kept.len() + length > SOURCE_BYTES {
                // Every block's code is gone with it.
                memory.reset();
                install_stubs(memory, &self.tables, &mut self.stubs, self.chaining);
                self.kept.clear();
                for table in &mut self.tables {
                    table.entries.fill(EMPTY);
                }
            }
            #[cfg(test)]
            if std::env::var_os("JIT_DUMP").is_some() {
                let words: Vec<String> = t.words.iter().map(|w| format!("{w:08x}")).collect();
                eprintln!("BLOCK {pc:08x} thumb {thumb} arm9 {arm9}: {}", words.join(" "));
            }
            let code = if t.words.is_empty() { 0 } else { memory.append(&t.words) as u32 + 1 };
            self.tables[core].origins[slot] = Origin { start: self.kept.len() as u32, bytes: length as u32 };
            self.kept.extend_from_slice(&source[..length]);
            self.words = t.words;
            self.stats.translated += 1;
            entry = Entry { key, code, packed: t.instructions << 22 | u32::from(t.stores) << 31, ..EMPTY };
        }
        // From now on a write into these pages makes the block check its bytes again.
        let pages = bus.watch_code(pc, self.tables[core].origins[slot].bytes as usize)?;
        entry.packed = entry.packed & !0x3f_ffff | pages[0] as u32 | (pages[1] as u32) << 11;
        entry.versions = pages.map(|p| bus.hw.code_versions[p]);
        entry.epoch = bus.hw.code_epoch;
        entry.chain = bus.hw.chain.stamp;
        self.tables[core].entries[slot] = entry;
        Some(entry)
    }

    #[cfg(not(any(target_arch = "arm", target_arch = "aarch64")))]
    pub fn run(&mut self, _arm9: bool, _cpu: &mut Cpu, _bus: &mut BusView<'_>, _budget: u32, _deadline: u32) -> Option<u32> {
        let _ = (&mut self.tables, &mut self.kept, &mut self.words, LIMIT, SLOTS, Helpers::default(), EMPTY);
        let _ = translate;
        None
    }
}

/// Puts each core's chain code at the start of the (empty) code memory.
#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
fn install_stubs(memory: &mut native::CodeMemory, tables: &[Table; 2], stubs: &mut [usize; 2], chaining: bool) {
    *stubs = [0; 2];
    if !chaining {
        return;
    }
    for core in 0..2 {
        let words = chain_stub(tables[core].entries.as_ptr() as usize, memory.base(), core == 1);
        if !words.is_empty() {
            let at = memory.append(&words);
            stubs[core] = memory.at(at) as usize;
        }
    }
}

impl Clone for Jit {
    /// A copy has the same switch but starts with no blocks (they live in memory of the original).
    fn clone(&self) -> Self {
        let mut jit = Self::new(self.enabled);
        jit.chaining = self.chaining;
        jit
    }
}

/// Memory access for translated code: the interpreter's own accesses, one at a time (the cycles
/// are counted by the block).
#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
mod native {
    use super::Helpers;
    use crate::cpu::{Bus, Cpu};
    use crate::hardware::BusView;
    use std::ffi::c_void;

    /// Safety (all helpers): `bus` is the `BusView` the running block was given, which nothing
    /// else holds while the block runs.
    fn view<'a>(bus: *mut c_void) -> &'a mut BusView<'static> {
        let view = unsafe { &mut *bus.cast::<BusView<'static>>() };
        // Blocks that ran one after another since the scheduler's last turn each see the clock at
        // their own start, as if the scheduler had started each of them.
        let chain = &view.hw.chain;
        view.hw.now = chain.base + (u64::from(chain.spent) << chain.shift);
        view
    }

    /// After an access: if it touched the I/O registers the scheduler has to see the machine
    /// before the next block of a chain.
    #[inline(always)]
    fn watched(view: &mut BusView<'static>, before: u32) {
        if view.hw.io_touch != before {
            view.hw.chain.deadline = 0;
        }
    }

    extern "C" fn ld8(bus: *mut c_void, a: u32) -> u32 {
        let v = view(bus);
        let before = v.hw.io_touch;
        let r = u32::from(v.read8(a));
        watched(v, before);
        r
    }
    extern "C" fn ld8s(bus: *mut c_void, a: u32) -> u32 {
        let v = view(bus);
        let before = v.hw.io_touch;
        let r = v.read8(a) as i8 as u32;
        watched(v, before);
        r
    }
    extern "C" fn ld16_arm7(bus: *mut c_void, a: u32) -> u32 {
        let v = view(bus);
        let before = v.hw.io_touch;
        let r = u32::from(v.read16(a & !1)).rotate_right((a & 1) * 8);
        watched(v, before);
        r
    }
    extern "C" fn ld16_arm9(bus: *mut c_void, a: u32) -> u32 {
        let v = view(bus);
        let before = v.hw.io_touch;
        let r = u32::from(v.read16(a & !1));
        watched(v, before);
        r
    }
    extern "C" fn ld16s_arm7(bus: *mut c_void, a: u32) -> u32 {
        let v = view(bus);
        let before = v.hw.io_touch;
        let r = if a & 1 != 0 { v.read8(a) as i8 as u32 } else { v.read16(a) as i16 as u32 };
        watched(v, before);
        r
    }
    extern "C" fn ld16s_arm9(bus: *mut c_void, a: u32) -> u32 {
        let v = view(bus);
        let before = v.hw.io_touch;
        let r = v.read16(a & !1) as i16 as u32;
        watched(v, before);
        r
    }
    extern "C" fn ld32(bus: *mut c_void, a: u32) -> u32 {
        let v = view(bus);
        let before = v.hw.io_touch;
        let r = v.read32(a & !3).rotate_right((a & 3) * 8);
        watched(v, before);
        r
    }
    extern "C" fn st8(bus: *mut c_void, a: u32, v: u32) {
        let view = view(bus);
        let before = view.hw.io_touch;
        view.write8(a, v as u8);
        watched(view, before);
    }
    extern "C" fn st16(bus: *mut c_void, a: u32, v: u32) {
        let view = view(bus);
        let before = view.hw.io_touch;
        view.write16(a & !1, v as u16);
        watched(view, before);
    }
    extern "C" fn st32(bus: *mut c_void, a: u32, v: u32) {
        let view = view(bus);
        let before = view.hw.io_touch;
        view.write32(a & !3, v);
        watched(view, before);
    }
    /// Runs one instruction the translator left to the interpreter; its cycles. (Instructions that
    /// trap are never handed over.)
    extern "C" fn interp(cpu: *mut Cpu, bus: *mut c_void, opcode: u32, address: u32) -> u32 {
        // Safety: the block's caller passed its CPU and bus.
        let cpu = unsafe { &mut *cpu };
        let view = view(bus);
        let thumb = address & 1 != 0;
        let touched = view.hw.io_touch;
        let cycles = cpu.run_opcode(view, address & !1, opcode, address & 1 != 0).cycles;
        // Whatever it was (a coprocessor register, the wait for an interrupt), the scheduler looks
        // next. A status register, or the registers of the user mode, leave it nothing to do
        // unless an interrupt can come in now.
        if thumb || view.hw.io_touch != touched || !status_or_user_registers(opcode) || interrupt_ready(cpu, view) {
            view.hw.chain.deadline = 0;
        }
        cycles
    }

    /// MRS, MSR, and LDM and STM of the user mode's registers (the S bit set).
    fn status_or_user_registers(opcode: u32) -> bool {
        matches!(opcode >> 20 & 0xff, 0x10 | 0x14 | 0x12 | 0x16 | 0x32 | 0x36)
            || opcode >> 25 & 7 == 0b100 && opcode & 1 << 22 != 0 && opcode & 1 << 15 == 0
    }

    /// Whether the scheduler would let an interrupt in before the next instruction.
    fn interrupt_ready(cpu: &Cpu, view: &BusView<'_>) -> bool {
        let port = &view.hw.ports[view.core];
        cpu.cpsr & 0x80 == 0 && port.ime && port.requested & port.ie != 0
    }

    /// MRS or MSR that the block does not do itself (a mode switch, the SPSR, the flags).
    extern "C" fn psr(cpu: *mut Cpu, bus: *mut c_void, opcode: u32, _address: u32) -> u32 {
        let cpu = unsafe { &mut *cpu };
        let view = view(bus);
        cpu.psr_op(opcode);
        // A status register may let an interrupt in: then the scheduler looks next.
        if interrupt_ready(cpu, view) {
            view.hw.chain.deadline = 0;
        }
        1
    }

    /// A plain LDM or STM that missed the fast path (registers, an unmapped page): the words one at a
    /// time through the bus, as the interpreter does them, without the interpreter. Cycles as it
    /// counts them (one, one for each word, one more for a load).
    extern "C" fn block(cpu: *mut Cpu, bus: *mut c_void, opcode: u32, _address: u32) -> u32 {
        let cpu = unsafe { &mut *cpu };
        let view = view(bus);
        let before = view.hw.io_touch;
        let (pre, up, writeback, load) = (opcode & 1 << 24 != 0, opcode & 1 << 23 != 0, opcode & 1 << 21 != 0, opcode & 1 << 20 != 0);
        let (rn, list) = ((opcode >> 16 & 15) as usize, opcode & 0xffff);
        let words = list.count_ones();
        let base = cpu.r[rn];
        let end = if up { base.wrapping_add(4 * words) } else { base.wrapping_sub(4 * words) };
        // The lowest address first, whichever way the base moves.
        let mut address = match (pre, up) {
            (false, true) => base,
            (true, true) => base.wrapping_add(4),
            (false, false) => end.wrapping_add(4),
            (true, false) => end,
        };
        if load {
            if writeback {
                cpu.r[rn] = end;
            }
            for n in (0..15).filter(|n| list & 1 << n != 0) {
                cpu.r[n] = view.read32(address & !3);
                address = address.wrapping_add(4);
            }
        } else {
            for (i, n) in (0..15).filter(|n| list & 1 << n != 0).enumerate() {
                view.write32(address & !3, cpu.r[n]);
                address = address.wrapping_add(4);
                if i == 0 && writeback {
                    cpu.r[rn] = end;
                }
            }
            cpu.seq = false;
        }
        watched(view, before);
        1 + words + u32::from(load)
    }

    pub fn helpers(pages: (usize, usize), stub: usize) -> Helpers {
        Helpers {
            stub,
            block: block as usize,
            psr: psr as usize,
            read_pages: pages.0,
            write_pages: pages.1,
            chain_loops: false,
            ld8: ld8 as usize,
            ld8s: ld8s as usize,
            ld16: [ld16_arm7 as usize, ld16_arm9 as usize],
            ld16s: [ld16s_arm7 as usize, ld16s_arm9 as usize],
            ld32: ld32 as usize,
            st8: st8 as usize,
            st16: st16 as usize,
            st32: st32 as usize,
            interp: interp as usize,
        }
    }

    const CODE_BYTES: usize = 24 << 20;

    /// Executable storage, mapped on first use.
    pub struct CodeMemory {
        pointer: *mut u32,
        used: usize,
    }

    impl CodeMemory {
        pub fn new() -> Option<Self> {
            Some(Self { pointer: memory::map(CODE_BYTES)?, used: 0 })
        }

        pub fn fits(&self, words: usize) -> bool {
            words <= CODE_BYTES / 4 - self.used
        }

        /// Empties it; every block translated so far must be translated again.
        pub fn reset(&mut self) {
            self.used = 0;
        }

        /// Puts `words` (which fit) in and makes them runnable; where they are, in words from the
        /// start.
        pub fn append(&mut self, words: &[u32]) -> usize {
            assert!(self.fits(words.len()), "code past its memory");
            let at = self.used;
            let destination = unsafe { self.pointer.add(at) };
            unsafe {
                std::ptr::copy_nonoverlapping(words.as_ptr(), destination, words.len());
                memory::publish(destination, words.len());
            }
            self.used += words.len();
            at
        }

        /// Where the code memory starts.
        pub fn base(&self) -> usize {
            self.pointer as usize
        }

        /// The address of the code `offset` words from the start.
        pub fn at(&self, offset: usize) -> *const u32 {
            debug_assert!(offset < self.used);
            unsafe { self.pointer.add(offset) }
        }
    }

    impl Drop for CodeMemory {
        fn drop(&mut self) {
            unsafe { memory::unmap(self.pointer, CODE_BYTES) };
        }
    }

    #[cfg(target_arch = "arm")]
    mod memory {
        /// Linux AArch32 mmap2: anonymous private read-write-execute storage.
        pub fn map(bytes: usize) -> Option<*mut u32> {
            let result: usize;
            unsafe {
                core::arch::asm!("svc #0",
                    in("r7") 192usize,
                    inlateout("r0") 0usize => result,
                    in("r1") bytes,
                    in("r2") 7usize,
                    in("r3") 0x22usize,
                    in("r4") usize::MAX,
                    in("r5") 0usize,
                );
            }
            (result != 0 && result < usize::MAX - 4095).then_some(result as *mut u32)
        }

        /// Linux's ARM cacheflush makes data writes visible to instruction fetch.
        pub unsafe fn publish(start: *const u32, words: usize) {
            unsafe {
                core::arch::asm!("svc #0",
                    in("r7") 0x0f_0002usize,
                    inlateout("r0") start as usize => _,
                    in("r1") start as usize + words * 4,
                    in("r2") 0usize,
                );
            }
        }

        /// munmap.
        pub unsafe fn unmap(pointer: *mut u32, bytes: usize) {
            unsafe {
                core::arch::asm!("svc #0",
                    in("r7") 91usize,
                    inlateout("r0") pointer as usize => _,
                    in("r1") bytes,
                );
            }
        }
    }

    #[cfg(target_arch = "aarch64")]
    mod memory {
        use std::ffi::c_void;

        unsafe extern "C" {
            fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
            fn munmap(addr: *mut c_void, len: usize) -> i32;
        }

        /// Anonymous private read-write-execute storage.
        pub fn map(bytes: usize) -> Option<*mut u32> {
            // PROT_READ | PROT_WRITE | PROT_EXEC; MAP_PRIVATE | MAP_ANONYMOUS.
            let p = unsafe { mmap(std::ptr::null_mut(), bytes, 7, 0x02 | 0x20, -1, 0) };
            (p as isize != -1).then_some(p.cast())
        }

        /// Makes code written as data visible to instruction fetch.
        pub unsafe fn publish(start: *const u32, words: usize) {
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

        pub unsafe fn unmap(pointer: *mut u32, bytes: usize) {
            unsafe { munmap(pointer.cast(), bytes) };
        }
    }
}
