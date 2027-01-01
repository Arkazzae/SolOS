//! Blocks of Gekko code translated to ARM, AArch64 or Linux x86-64.
//! Other targets use the interpreter.
//!
//! `GameCube::run_slice` hands the PC to `run_blocks` before each instruction it would step: the
//! blocks there run one straight after another, each only whole and only when its clocks end
//! before the devices' next catch-up, so catch-ups, interrupts and everything a host sees happen at
//! the instruction they would happen at stepping. A block checks on each entry that RAM still
//! holds its source, so code written over by the CPU or any DMA is translated again. Blocks hold
//! only instructions that touch nothing but the CPU, the FPU and RAM and raise no exception; they
//! leave the others to the interpreter. With `verify` blocks run one at a time, each checked
//! against the interpreter running the same instructions.

pub mod arm;
#[cfg_attr(not(any(target_arch = "arm", test)), allow(dead_code))]
mod compile;
pub mod a64;
#[cfg_attr(not(any(target_arch = "aarch64", test)), allow(dead_code))]
mod compile_a64;
pub mod shared;
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
mod compile_x64;
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
mod x64_integer;
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
mod x64_float;
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
mod x64_memory;

/// Instruction set required by the native block emitter.
pub fn supported() -> bool {
    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    {
        is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")
            && is_x86_feature_detected!("movbe") && is_x86_feature_detected!("lzcnt")
            && is_x86_feature_detected!("sse4.2") && is_x86_feature_detected!("bmi1")
            && is_x86_feature_detected!("bmi2")
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
    { cfg!(any(target_arch = "arm", target_arch = "aarch64")) }
}

pub use shared::{ends, helped, translated};
#[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
pub(crate) use native::Stop;

/// Counters, host state: blocks translated, times the code was entered, instructions it ran,
/// blocks translated again for changed source, and branches linked straight to their block; the
/// instructions the interpreter stepped meanwhile, and how often the code stopped because a
/// block did not fit before the catch-up or the budget (`refused`), left before an instruction
/// for the interpreter (`left`), or there was no block at the PC (`no_block`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub compiled_blocks: u64,
    pub entries: u64,
    pub instructions: u64,
    pub source_changes: u64,
    pub links: u64,
    pub stepped: u64,
    pub refused: u64,
    pub left: u64,
    pub no_block: u64,
}

pub struct Jit {
    pub enabled: bool,
    /// Checks every block against the interpreter (slow).
    pub verify: bool,
    pub stats: Stats,
    /// Whether a new block may start at the PC: after a branch (taken or not) or an instruction
    /// without a translation. Elsewhere, as where a catch-up or an instruction left to the
    /// interpreter leaves the machine, the code is entered in the middle of the block the PC is
    /// in (a block of its own there would be one more to translate for each place the clocks
    /// happen to run out).
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux"))), allow(dead_code))]
    pub(crate) boundary: bool,
    #[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
    native: native::Native,
}

impl Default for Jit {
    fn default() -> Self {
        Self {
            enabled: false,
            verify: false,
            stats: Stats::default(),
            boundary: true,
            #[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
            native: native::Native::default(),
        }
    }
}

/// A copy starts with no code of its own.
impl Clone for Jit {
    fn clone(&self) -> Self {
        Jit { enabled: self.enabled, verify: self.verify, ..Jit::default() }
    }
}

impl PartialEq for Jit {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Jit {}

impl std::fmt::Debug for Jit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Jit {{ enabled: {}, stats: {:?} }}", self.enabled, self.stats)
    }
}

#[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
mod native {
    #[cfg(target_arch = "arm")]
    use super::compile as native_compile;
    #[cfg(target_arch = "aarch64")]
    use super::compile_a64 as native_compile;
    #[cfg(target_arch = "x86_64")]
    use super::compile_x64 as native_compile;
    use super::shared::*;
    use crate::GameCube;
    use std::collections::HashMap;
    use std::hash::{BuildHasherDefault, Hasher};

    /// Room for the code (address space: pages come as code is written); a full cache is
    /// emptied. Blocks link to each other only within a relative branch's reach.
    const CODE_BYTES: usize = 128 << 20;

    /// A block, by its physical start: its code (null when its first instruction has no
    /// translation), the RAM bytes it was translated from, the clocks before each instruction,
    /// each instruction's code, and the prologue that enters it in the middle.
    struct Block {
        code: *const u32,
        source: Box<[u8]>,
        clocks: Box<[u32]>,
        bodies: Box<[usize]>,
        resume: usize,
        flags_dead: bool,
    }

    /// Where the code is entered: a block's start, or an instruction in its middle (the block's
    /// physical start and the instruction's index), through its `resume` prologue.
    #[derive(Clone, Copy)]
    enum Entry {
        Start(*const u32),
        Middle { start: u32, index: u32 },
    }

    /// Why `run_blocks` stopped with the PC at an instruction for the interpreter: no block may
    /// run there now (`Refused`, also for no block at all), a block left before it (`Left`), or
    /// the clocks reached the devices' catch-up, which is due before anything else runs.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Stop {
        Refused,
        Left,
        CaughtUp,
    }

    impl Block {
        fn words(&self) -> Vec<u32> {
            self.source.chunks_exact(4).map(|word| u32::from_be_bytes(word.try_into().unwrap())).collect()
        }
    }

    const BLOCK_CACHE_SIZE: usize = 16384;

    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug)]
    struct BlockCacheEntry {
        physical: u32,
        code: *const u32,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = {
        assert!(std::mem::size_of::<BlockCacheEntry>() == 16);
        assert!(std::mem::offset_of!(BlockCacheEntry, physical) == 0);
        assert!(std::mem::offset_of!(BlockCacheEntry, code) == 8);
    };

    pub(super) struct Native {
        verifying: bool,
        memory: Option<CodeMemory>,
        blocks: HashMap<u32, Block, BuildHasherDefault<AddressHasher>>,
        /// The blocks' instructions past their first, by physical address: (start, index).
        middles: HashMap<u32, (u32, u32), BuildHasherDefault<AddressHasher>>,
        block_cache: Box<[BlockCacheEntry; BLOCK_CACHE_SIZE]>,
        /// The running blocks' state, for the helpers they call.
        state: *mut State,
    }

    impl Default for Native {
        fn default() -> Self {
            Self {
                verifying: false,
                memory: None,
                blocks: HashMap::default(),
                middles: HashMap::default(),
                block_cache: vec![BlockCacheEntry::default(); BLOCK_CACHE_SIZE]
                    .into_boxed_slice()
                    .try_into()
                    .unwrap(),
                state: std::ptr::null_mut(),
            }
        }
    }

    // The code memory is only touched by the machine that owns it.
    unsafe impl Send for Native {}

    /// Block addresses hashed by one multiplication.
    #[derive(Default)]
    struct AddressHasher(u64);

    impl Hasher for AddressHasher {
        fn finish(&self) -> u64 {
            self.0
        }

        fn write(&mut self, bytes: &[u8]) {
            for &byte in bytes {
                self.0 = (self.0 << 8 | u64::from(byte)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            }
        }

        fn write_u32(&mut self, value: u32) {
            self.0 = u64::from(value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }

    impl GameCube {
        /// Runs the translated blocks from the PC, one straight after another, for as long as
        /// each may run (see `compile`) within `budget` instructions: how many ran, and why they
        /// stopped. The PC is left at an instruction for the interpreter, or where the devices'
        /// catch-up is due.
        pub(crate) fn run_blocks(&mut self, budget: u64) -> (u64, Stop) {
            // Verified code returns after one block and has no inline device
            // accesses. Never reuse direct links when that mode changes.
            if self.jit.native.verifying != self.jit.verify {
                self.jit.native = Native { verifying: self.jit.verify, ..Native::default() };
                self.jit.boundary = true;
            }
            let machine: *mut GameCube = self;
            let leave = self.jit.native.memory.as_ref().map_or(0, |memory| memory.leave);
            let mut state = State {
                lag: self.lag,
                budget: budget.min(u64::from(u32::MAX)) as u32,
                machine: machine as usize,
                leave,
                ..State::default()
            };
            if !self.jit.verify {
                state.ticks_left = self.quiet_ticks();
                state.cp_status = u32::from(self.memory.devices.cp_status());
            }
            self.jit.native.state = &mut state;
            let mut total = 0;
            // A block just translated again, whose source check must then pass.
            let mut fresh = None;
            // Whether a new block may start at the PC: at a block boundary (`Jit::boundary`), and
            // where a branch went.
            let mut boundary = self.jit.boundary;
            let stop = loop {
                let pc = self.cpu.pc;
                let Some(entry) = self.entry(pc, boundary) else {
                    self.jit.stats.no_block += 1;
                    break Stop::Refused;
                };
                let (start, index) = match entry {
                    Entry::Start(code) => {
                        state.target = code as usize;
                        (pc & 0x01ff_ffff, 0)
                    }
                    Entry::Middle { start, index } => {
                        let block = &self.jit.native.blocks[&start];
                        state.target = block.resume;
                        state.resume = block.bodies[index as usize];
                        state.skipped = index;
                        state.skipped_clocks = block.clocks[index as usize];
                        (start, index)
                    }
                };
                let expected = self.jit.verify.then(|| self.interpret_block(start, index));
                state.slot = 0;
                state.leave = self.jit.native.memory.as_ref().map_or(0, |memory| memory.leave);
                let reason = self.enter(&mut state);
                self.lag = state.lag;
                let ran = u64::from(state.ran);
                self.instructions += ran;
                total += ran;
                self.jit.stats.entries += 1;
                self.jit.stats.instructions += ran;
                if let Some(expected) = expected
                    && matches!(reason, LEFT | NEXT | CAUGHT_UP_BOUNDARY)
                {
                    self.check_block(start, ran, expected);
                }
                match reason {
                    NEXT => {
                        if state.slot != 0 && !self.jit.verify {
                            self.link(state.slot);
                        }
                        fresh = None;
                        boundary = true;
                    }
                    STALE => {
                        // A direct link can reach a stale block after the entry
                        // block has already run. Its guard left the PC at that
                        // target. A failed middle entry still needs its prefix.
                        let start = if ran == 0 { start } else { self.cpu.pc & 0x01ff_ffff };
                        assert!(fresh != Some(start), "the block at {start:#x} fails its own source check");
                        self.translate(start | 0x8000_0000);
                        fresh = Some(start);
                    }
                    LEFT => {
                        self.jit.stats.left += 1;
                        boundary = false;
                        break Stop::Left;
                    }
                    CAUGHT_UP_BOUNDARY => {
                        boundary = true;
                        break Stop::CaughtUp;
                    }
                    _ => {
                        self.jit.stats.refused += 1;
                        boundary = false;
                        break Stop::Refused;
                    }
                }
            };
            self.jit.boundary = boundary;
            self.jit.native.state = std::ptr::null_mut();
            self.owe_clocks(state.pending);
            (total, stop)
        }

        /// Where to enter the code at `pc`: a block starting there (translated if there is none
        /// and `boundary` allows a new one), else the block it is the middle of (not when a new
        /// block may start there, so that branches get blocks of their own). None outside the
        /// fixed RAM mapping and where the instruction has no translation.
        fn entry(&mut self, pc: u32, boundary: bool) -> Option<Entry> {
            if pc & 3 != 0 || !(0x8000_0000..0x8180_0000).contains(&pc) {
                return None;
            }
            let physical = pc & 0x01ff_ffff;
            if boundary {
                let slot = ((physical >> 2) as usize) & (BLOCK_CACHE_SIZE - 1);
                let cached = self.jit.native.block_cache[slot];
                if cached.physical == physical && !cached.code.is_null() {
                    return Some(Entry::Start(cached.code));
                }
            }
            let native = &mut self.jit.native;
            match native.blocks.get(&physical) {
                Some(block) if !block.code.is_null() => {
                    let slot = ((physical >> 2) as usize) & (BLOCK_CACHE_SIZE - 1);
                    native.block_cache[slot] = BlockCacheEntry { physical, code: block.code };
                    return Some(Entry::Start(block.code));
                }
                // Untranslated until the instruction changes.
                Some(block) if self.memory.ram()[physical as usize..physical as usize + 4] == block.source[..] => return None,
                _ => {}
            }
            if !boundary {
                if let Some(&(start, index)) = native.middles.get(&physical) {
                    let block = native.blocks.get(&start)?;
                    return (!block.code.is_null() && (index as usize) < block.bodies.len()).then_some(Entry::Middle { start, index });
                }
            }
            let code = self.translate(pc)?;
            if !code.is_null() {
                let slot = ((physical >> 2) as usize) & (BLOCK_CACHE_SIZE - 1);
                self.jit.native.block_cache[slot] = BlockCacheEntry { physical, code };
                Some(Entry::Start(code))
            } else {
                None
            }
        }

        /// Translates the block at `pc` (in the fixed RAM mapping) from what RAM holds now; a
        /// block it replaces goes on to it, for the links into that. Its code, null where the
        /// first instruction has no translation; None without code memory.
        fn translate(&mut self, pc: u32) -> Option<*const u32> {
            let physical = pc & 0x01ff_ffff;
            let slot = ((physical >> 2) as usize) & (BLOCK_CACHE_SIZE - 1);
            if self.jit.native.block_cache[slot].physical == physical {
                self.jit.native.block_cache[slot] = BlockCacheEntry::default();
            }
            let native = &mut self.jit.native;
            let old = native.blocks.remove(&physical);
            if old.is_some() {
                self.jit.stats.source_changes += 1;
            }
            let memory = match &mut native.memory {
                Some(memory) => memory,
                empty => empty.insert(CodeMemory::new()?),
            };
            let ram = self.memory.ram();
            let available = ((0x0180_0000 - physical) / 4).min(MAX_INSTRUCTIONS as u32) as usize;
            let bytes = &ram[physical as usize..physical as usize + 4 * available];
            let words: Vec<u32> = bytes.chunks_exact(4).map(|word| u32::from_be_bytes(word.try_into().unwrap())).collect();
            #[cfg(target_arch = "x86_64")]
            let (helper, interpret) = (x64_slow as *const () as usize, x64_slow as *const () as usize);
            #[cfg(not(target_arch = "x86_64"))]
            let (helper, interpret) = (run_floating as *const () as usize, interpret as *const () as usize);
            let gqrs: [u32; 8] = std::array::from_fn(|n| self.cpu.spr[912 + n]);
            let code_epoch = self.cpu.code_epoch.get();
            let fast_devices = !self.jit.verify;
            let sticky_inexact = self.fpu.fpscr & XX != 0;
            let layout = |memory: &CodeMemory| Layout { at: memory.next() as usize, helper, interpret, gqrs, code_epoch, fast_devices, sticky_inexact };
            let block = match native_compile::compile(pc, &words, layout(memory)) {
                Some(mut compiled) => {
                    let generation = memory.generation;
                    if !memory.fits(compiled.code.len()) {
                        // Full: start again, every block and link gone.
                        memory.reset();
                        native.blocks.clear();
                        native.middles.clear();
                        native.block_cache.fill(BlockCacheEntry::default());
                        compiled = native_compile::compile(pc, &words, layout(memory)).unwrap();
                    }
                    let code = memory.append(&compiled.code);
                    if let Some(old) = &old
                        && !old.code.is_null()
                        && memory.generation == generation
                        && native_compile::reaches(old.code as usize, code as usize)
                    {
                        #[cfg(target_arch = "x86_64")]
                        // Safety: the old block is from this generation and
                        // execution is outside the cache while linking.
                        unsafe { native_compile::redirect(old.code, code) };
                        #[cfg(not(target_arch = "x86_64"))]
                        {
                            let at = old.code as usize;
                            #[cfg(target_arch = "arm")]
                            let branch = 0xea00_0000;
                            #[cfg(target_arch = "aarch64")]
                            let branch = 0x1400_0000;
                            memory.patch(old.code, native_compile::retarget(branch, at, code as usize));
                        }
                    }
                    self.jit.stats.compiled_blocks += 1;
                    for index in 1..compiled.instructions as u32 {
                        native.middles.insert(physical + 4 * index, (physical, index));
                    }
                    let unit = if cfg!(target_arch = "x86_64") { 1 } else { 4 };
                    let address = |offset: u32| (code as usize) + unit * offset as usize;
                    Block {
                        code,
                        source: bytes[..4 * compiled.instructions].into(),
                        clocks: compiled.clocks.into(),
                        bodies: compiled.bodies.iter().map(|&offset| address(offset)).collect(),
                        resume: address(compiled.resume),
                        flags_dead: compiled.flags_dead,
                    }
                }
                None => Block { code: std::ptr::null(), source: bytes[..4].into(), clocks: [0].into(), bodies: [].into(), resume: 0, flags_dead: false },
            };
            let code = block.code;
            native.blocks.insert(physical, block);
            Some(code)
        }

        /// Points the slot at `slot` (an address in the code) at the block at the PC, its target.
        fn link(&mut self, slot: usize) {
            let Some(generation) = self.jit.native.memory.as_ref().map(|memory| memory.generation) else { return };
            let Some(Entry::Start(target)) = self.entry(self.cpu.pc, true) else { return };
            let memory = self.jit.native.memory.as_mut().unwrap();
            // Translating the target may have emptied the code, slot and all.
            if memory.generation == generation
                && let Some(site) = native_compile::link_site(slot, target as usize)
            {
                let slot = site as *const u32;
                // Safety: a slot is a word of published code.
                let word = unsafe { slot.read() };
                memory.patch(slot, native_compile::retarget(word, slot as usize, target as usize));
                self.jit.stats.links += 1;
            }
        }

        /// Runs the code from the state's target until it returns: why it did.
        fn enter(&mut self, state: &mut State) -> u32 {
            let enter = self.jit.native.memory.as_ref().unwrap().pointer;
            type Enter = extern "C" fn(*mut crate::cpu::Cpu, *mut u8, *mut crate::Fpu, *mut State) -> u32;
            // Safety: the trampoline and blocks this cache published for the layouts of Cpu, Fpu
            // and State; they read and write only the registers, RAM within its 24 MB, the state,
            // and the machine (the state's) through `floating`, and raise nothing. Every pointer
            // comes from the one to the machine.
            unsafe {
                let machine: *mut GameCube = self;
                state.machine = machine as usize;
                let cpu = &raw mut (*machine).cpu;
                let fpu = &raw mut (*machine).fpu;
                state.fpu = fpu as usize;
                state.block_cache = if self.jit.verify {
                    0
                } else {
                    self.jit.native.block_cache.as_ptr() as usize
                };
                let ram = (*machine).memory.ram_mut().as_mut_ptr();
                let enter: Enter = std::mem::transmute(enter);
                enter(cpu, ram, fpu, state)
            }
        }

        /// What the interpreter does with the block's instructions from the same registers,
        /// stopping where the block's code leaves (before a load or store outside the fixed RAM
        /// mapping): its registers, the count, and each RAM range its stores wrote with the bytes
        /// it holds after. RAM and the registers are put back as they were.
        fn interpret_block(&mut self, physical: u32, index: u32) -> Interpreted {
            let (before, fpu_before) = (self.cpu.clone(), self.fpu.clone());
            let source = self.jit.native.blocks[&physical].words();
            let mut saved: Vec<(usize, Vec<u8>)> = Vec::new();
            let mut ran = 0;
            let mut lag = self.lag;
            // The idle loop's block goes round again straight away (counting laps to the
            // catch-up), as stepping would.
            let idle = idle_loop(&source);
            let mut from = index as usize;
            'laps: loop {
                for &word in &source[from..] {
                    // mtmsr changing more than the interrupt enable is left to the interpreter, as the block leaves it.
                    if word >> 26 == 31 && xo(word) == 146 && (self.cpu.gpr[(word >> 21) as usize & 31] ^ self.cpu.msr) & !crate::cpu::MSR_EE != 0 {
                        break 'laps;
                    }
                    let reach = match access(word) {
                        Some(access) => {
                            Some((effective_address(word, access, &self.cpu.gpr), access.size as usize, !access.load))
                        }
                        None if floating(word) => crate::fpu::memory_access(word, &self.cpu),
                        // lmw, stmw: an unaligned one is the interpreter's, as the block leaves it.
                        None if matches!(word >> 26, 46 | 47) => {
                            let a = ((word >> 16) & 31) as usize;
                            let address = (if a == 0 { 0 } else { self.cpu.gpr[a] }).wrapping_add(word as i16 as i32 as u32);
                            if address & 3 != 0 {
                                break 'laps;
                            }
                            Some((address, 4 * (32 - ((word >> 21) & 31) as usize), word >> 26 == 47))
                        }
                        None => None,
                    };
                    if let Some((address, size, store)) = reach {
                        let offset = address.wrapping_sub(0x8000_0000) as usize;
                        if offset + size > 0x0180_0000 {
                            break 'laps;
                        }
                        if store {
                            saved.push((offset, self.memory.ram()[offset..offset + size].to_vec()));
                        }
                    }
                    if floating(word) {
                        if self.fpu.execute(&mut self.cpu, &mut self.memory, word).is_err() {
                            break 'laps;
                        }
                        self.cpu.pc = self.cpu.pc.wrapping_add(4);
                    } else {
                        self.cpu.execute(&mut self.memory, word).expect("a block's instruction runs");
                    }
                    ran += 1;
                    // The catch-up at a branch once the slice's clocks have passed.
                    lag += crate::clocks(word);
                    if lag >= crate::SLICE && crate::is_branch(word) {
                        break 'laps;
                    }
                }
                if !(idle && self.cpu.pc == physical | 0x8000_0000) {
                    break;
                }
                from = 0;
            }
            let ram = self.memory.ram_mut();
            let written = saved.iter().map(|(at, old)| (*at, ram[*at..*at + old.len()].to_vec())).collect();
            for (at, old) in saved.iter().rev() {
                ram[*at..*at + old.len()].copy_from_slice(old);
            }
            let cpu = std::mem::replace(&mut self.cpu, before);
            let fpu = std::mem::replace(&mut self.fpu, fpu_before);
            Interpreted { cpu, fpu, ran, written, fpu_before: self.fpu.clone() }
        }

        /// The block's run must be the interpreter's: its count, registers and stores.
        fn check_block(&mut self, physical: u32, ran: u64, expected: Interpreted) {
            let ram = self.memory.ram();
            let stores_match = expected.written.iter().all(|(at, bytes)| ram[*at..*at + bytes.len()] == bytes[..]);
            // A block may leave out flags nothing can see, and the interpreter's run has them.
            let mut expected = expected;
            if self.jit.native.blocks[&physical].flags_dead {
                const UNSEEN: u32 = FR | FI | 0x1f000;
                expected.fpu.fpscr = (expected.fpu.fpscr & !UNSEEN) | (self.fpu.fpscr & UNSEEN);
            }
            if ran != expected.ran || self.cpu != expected.cpu || self.fpu != expected.fpu || !stores_match {
                let source = self.jit.native.blocks[&physical].words();
                let (block, interpreter) = (&self.cpu, &expected.cpu);
                // The floating-point registers that differ: (n, block's, interpreter's).
                let fprs: Vec<_> = (0..32)
                    .filter(|&n| self.fpu.registers[n] != expected.fpu.registers[n])
                    .map(|n| (n, self.fpu.registers[n], expected.fpu.registers[n]))
                    .collect();
                // Before: the FPSCR and the floating-point registers the block's instructions name.
                let named: std::collections::BTreeSet<usize> = source
                    .iter()
                    .filter(|&&word| floating(word))
                    .flat_map(|&word| [21, 16, 11, 6].map(|shift| ((word >> shift) & 31) as usize))
                    .collect();
                let before: Vec<_> = named.iter().map(|&n| (n, expected.fpu_before.registers[n])).collect();
                panic!(
                    "JIT block at {physical:#x} ({source:08x?}) differs from the interpreter: ran {ran} against {}, \
                     stores match {stores_match}, FPRs {fprs:016x?}, FPSCR {:#010x} against {:#010x}; before: FPSCR \
                     {:#010x}, {before:016x?}\n block {:08x?}\n interpreter {:08x?}",
                    expected.ran,
                    self.fpu.fpscr,
                    expected.fpu.fpscr,
                    expected.fpu_before.fpscr,
                    (block.pc, block.gpr, block.cr, block.xer, block.lr, block.ctr),
                    (interpreter.pc, interpreter.gpr, interpreter.cr, interpreter.xer, interpreter.lr, interpreter.ctr)
                );
            }
        }
    }

    struct Interpreted {
        cpu: crate::cpu::Cpu,
        fpu: crate::Fpu,
        fpu_before: crate::Fpu,
        ran: u64,
        written: Vec<(usize, Vec<u8>)>,
    }

    // A translated access to the games' virtual memory still needs the page
    // table walk and its access checks. Keep the block live on success.
    #[cfg(target_arch = "x86_64")]
    extern "C" fn x64_slow(ptr: *mut GameCube, w: u32, pc: u32) -> u32 {
        // Safety: the block caller exclusively owns this machine.
        let cpu = unsafe { &(*ptr).cpu };
        let through_memory = if let Some(op) = access(w) {
            let addr = effective_address(w, op, &cpu.gpr);
            (op.load && addr.wrapping_sub(DEVICES) < DEVICES_SIZE)
                || (!op.load && addr.wrapping_sub(FIFO) < FIFO_SIZE)
                || addr.wrapping_sub(FAKE_VMEM) < FAKE_VMEM_SIZE
        } else {
            crate::fpu::memory_access(w, cpu).is_some_and(|(addr, _, store)| {
                (store && addr.wrapping_sub(FIFO) < FIFO_SIZE) || addr.wrapping_sub(FAKE_VMEM) < FAKE_VMEM_SIZE
            })
        };
        if through_memory {
            interpret(ptr, w, pc)
        } else if floating(w) {
            run_floating(ptr, w)
        } else {
            1
        }
    }

    /// A block's floating-point instruction, run by the interpreter's FPU as stepping runs it
    /// (MSR[FP] was checked on entry): 0, or 1 without having changed anything when the
    /// interpreter should take it: a load or store reaching outside RAM (devices, the write-gather
    /// pipe), or an instruction the FPU refuses (which it does before changing anything).
    extern "C" fn run_floating(machine: *mut GameCube, instruction: u32) -> u32 {
        // Safety: the block's caller passed the machine it runs on, which nothing else holds.
        let machine = unsafe { &mut *machine };
        if let Some((address, size, _)) = crate::fpu::memory_access(instruction, &machine.cpu)
            && address.wrapping_sub(0x8000_0000) as usize + size > 0x0180_0000
        {
            return 1;
        }
        match machine.fpu.execute(&mut machine.cpu, &mut machine.memory, instruction) {
            Ok(()) => 0,
            Err(_) => 1,
        }
    }

    /// A block's load from a device register or store to the write-gather pipe at guest address
    /// `pc`, run by the interpreter's code as stepping runs it (its clocks are the block's): 0, or 1 without having changed
    /// anything when the interpreter should take it, which is always while blocks are verified
    /// (the interpreter's run of the block could not be undone).
    extern "C" fn interpret(machine: *mut GameCube, instruction: u32, pc: u32) -> u32 {
        // Safety: the block's caller passed the machine it runs on, which nothing else holds.
        let machine = unsafe { &mut *machine };
        if machine.jit.verify {
            return 1;
        }
        // A load reads what the devices have counted (and may change them, as reading a mailbox does);
        // of the stores only one that fills the pipe reaches the graphics processor, which it may wake.
        // The devices first get the clocks owed. Other stores stay in the pipe.
        // The fake virtual memory is only memory. (No `access` means a floating-point store: to the FIFO.)
        let (load, device) = match access(instruction) {
            Some(access) => (access.load, effective_address(instruction, access, &machine.cpu.gpr) >> 24 == 0xcc),
            None => (false, true),
        };
        let reaches_devices = device && (load || machine.memory.devices.gather_pipe_may_fill());
        // Safety: the pointer is the state of the blocks that called this, alive and not in use meanwhile.
        if reaches_devices && let Some(state) = unsafe { machine.jit.native.state.as_mut() } {
            machine.settle_clocks(std::mem::take(&mut state.pending));
        }
        machine.cpu.pc = pc;
        let result = if floating(instruction) {
            machine.fpu.execute(&mut machine.cpu, &mut machine.memory, instruction)
        } else {
            machine.cpu.execute(&mut machine.memory, instruction)
        };
        // The store may have woken the graphics processor, which has a time of its own now. A load
        // changes nothing but where it acknowledges something, and games spin on such loads.
        if if load && device { machine.memory.devices.read_left_work() } else { reaches_devices } {
            let quiet = machine.quiet_ticks();
            // Safety: as above.
            if let Some(state) = unsafe { machine.jit.native.state.as_mut() } {
                state.ticks_left = quiet;
            }
        }
        if reaches_devices {
            let status = u32::from(machine.memory.devices.cp_status());
            // Safety: as above.
            if let Some(state) = unsafe { machine.jit.native.state.as_mut() } {
                state.cp_status = status;
            }
        }
        u32::from(result.is_err())
    }

    /// Executable storage, mapped on first use, the trampoline first (the N64 core's mapping):
    /// `generation` counts the times it was emptied.
    struct CodeMemory {
        pointer: *mut u32,
        used: usize,
        trampoline: usize,
        leave: usize,
        generation: u64,
    }

    impl CodeMemory {
        fn new() -> Option<Self> {
            let pointer = memory::map(CODE_BYTES)?;
            let mut memory = Self { pointer, used: 0, trampoline: 0, leave: 0, generation: 0 };
            let (code, leave) = native_compile::trampoline(pointer as usize);
            memory.append(&code);
            memory.trampoline = code.len();
            memory.leave = leave;
            Some(memory)
        }

        /// Where the next code goes.
        fn next(&self) -> *const u32 {
            unsafe { self.pointer.add(self.used) }
        }

        fn fits(&self, words: usize) -> bool {
            words <= CODE_BYTES / 4 - self.used
        }

        /// Empties it but for the trampoline.
        fn reset(&mut self) {
            self.used = self.trampoline;
            self.generation += 1;
        }

        /// Publishes `words` (which fit) at `next`.
        fn append(&mut self, words: &[u32]) -> *const u32 {
            assert!(self.fits(words.len()), "code past its memory");
            let destination = unsafe { self.pointer.add(self.used) };
            unsafe {
                std::ptr::copy_nonoverlapping(words.as_ptr(), destination, words.len());
                memory::publish(destination, words.len());
            }
            self.used += words.len();
            destination
        }

        /// Rewrites one published word.
        fn patch(&mut self, at: *const u32, word: u32) {
            unsafe {
                (at as *mut u32).write(word);
                memory::publish(at, 1);
            }
        }
    }

    impl Drop for CodeMemory {
        fn drop(&mut self) {
            unsafe { memory::unmap(self.pointer, CODE_BYTES) };
        }
    }

    #[cfg(target_arch = "arm")]
    mod memory {
        /// Linux AArch32 mmap2: anonymous/private RWX storage. The cache is
        /// not exposed as a mutable byte slice while native code runs.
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

        /// Linux's ARM cacheflush makes data writes visible to fetch.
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

    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    mod memory {
        use std::ffi::c_void;

        unsafe extern "C" {
            fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
            fn munmap(addr: *mut c_void, len: usize) -> i32;
        }

        /// PROT_READ | PROT_WRITE | PROT_EXEC.
        const RWX: i32 = 7;
        /// MAP_PRIVATE | MAP_ANONYMOUS.
        const FLAGS: i32 = 0x02 | 0x20;

        pub fn map(bytes: usize) -> Option<*mut u32> {
            let p = unsafe { mmap(std::ptr::null_mut(), bytes, RWX, FLAGS, -1, 0) };
            (p as isize != -1).then_some(p.cast())
        }

        // x86 has coherent instruction and data caches. The single emulation
        // thread always returns to Rust before patching or entering new code.
        #[cfg(target_arch = "x86_64")]
        pub unsafe fn publish(_: *const u32, _: usize) {}

        #[cfg(target_arch = "aarch64")]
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
