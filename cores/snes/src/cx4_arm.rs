//! A32 translation of hot HG51B cache pages on Linux ARMv7.
//!
//! The only entries and branch targets are decoded page offsets. Before
//! each word we debit one cycle and branch out if the budget went negative.
//! A taken branch debits its extra cycles before the next check. Calls,
//! returns, page ends, bus accesses and uncommon instructions return to
//! Rust *before* execution. No native instruction can change the mapping.
use super::{Cx4, OPS, Op, SHIFTS};
use std::mem::offset_of;

#[derive(Default)]
pub(super) struct Slot {
    code: Option<Box<Code>>,
    // Games alternate several banks through one physical slot each
    // field. Keep three displaced translations, matched by *contents*.
    recent: std::collections::VecDeque<Box<Code>>,
    dirty: bool,
    hits: u8,
    failed: bool,
}

// A save-state clone gets its own, initially empty, translation cache.
impl Clone for Slot {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Slot {
    pub(super) fn invalidate(&mut self) {
        self.dirty = true;
        self.hits = 0;
    }

    #[cold]
    fn refresh(&mut self, words: &[u16; 256]) {
        self.dirty = false;
        // A preload often just fetches the very same 512 bytes again.
        if self.code.as_ref().is_some_and(|c| &c.words == words) {
            return;
        }
        let found = self
            .recent
            .iter()
            .position(|c| &c.words == words)
            .and_then(|i| self.recent.remove(i));
        if let Some(old) = self.code.take() {
            if self.recent.len() == 3 {
                self.recent.pop_back();
            }
            self.recent.push_front(old);
        }
        self.code = found;
    }

    fn lookup(&mut self, words: &[u16; 256]) -> Option<&Code> {
        if self.dirty {
            self.refresh(words);
        }
        if self.code.is_none() && !self.failed {
            // Cold code can finish in the interpreter before paying for
            // translation. A denied executable mapping is also harmless.
            self.hits += 1;
            if self.hits == 32 {
                self.code = Code::compile(words).map(Box::new);
                self.failed = self.code.is_none();
            }
        }
        self.code.as_deref()
    }
}

pub(super) fn run(chip: &mut Cx4, stop: i32) {
    let ptr = std::ptr::from_mut(chip);
    let page = &mut chip.program[usize::from(chip.cache_page)];
    let Some(code) = page.native.lookup(&page.words) else {
        return;
    };
    let entry = code.entries[usize::from(chip.pc)];
    if entry != 0 {
        // SAFETY: the page matches these exact words. The mapping stays
        // live for the call. Only fields preceding program are accessed.
        chip.left = stop + unsafe { code.invoke(ptr, chip.left - stop, chip.a, entry) };
    }
}

struct Code {
    words: [u16; 256],
    entries: [usize; 256],
    mapping: Mapping,
}

impl Code {
    #[cold]
    fn compile(words: &[u16; 256]) -> Option<Self> {
        let mut a = Assembler::default();
        // r0 = chip, r1 = cycles, r2 = A, r3 = target then scratch,
        // r4..r7 = N Z C V (each 0 or 1), ip = scratch. Leaf function.
        a.emit(0xe92d_00f0); // push {r4-r7}
        for (i, offset) in FLAGS.iter().enumerate() {
            a.emit(0xe5d0_4000 | ((i as u32) << 12) | offset);
        }
        a.emit(0xe12f_ff13); // bx r3
        let mut labels = [0; 257];
        let mut entries = [0; 256];
        for (pc, &word) in words.iter().enumerate() {
            let start = a.code.len();
            let fixups = a.branches.len();
            labels[pc] = start;
            a.emit(0xe251_1001); // subs r1,r1,#1
            a.emit(0x43a0_3000 | pc as u32); // movmi r3,#pc
            a.branch(0x4, EXIT);
            if pc != 255 && a.translate(pc, word) {
                entries[pc] = start;
            } else {
                // Discard any partial translation including its branches.
                a.code.truncate(start + 1);
                a.branches.truncate(fixups);
                a.emit(0xe3a0_3000 | pc as u32);
                a.branch(0xe, EXIT);
            }
        }
        labels[EXIT] = a.code.len();
        for (i, offset) in FLAGS.iter().enumerate() {
            a.emit(0xe5c0_4000 | ((i as u32) << 12) | offset);
        }
        a.emit(0xe580_2000 | field!(a));
        a.emit(0xe5c0_3000 | field!(pc));
        a.emit(0xe281_0001); // undo the debit of the unexecuted word
        a.emit(0xe8bd_00f0); // pop {r4-r7}
        a.emit(0xe12f_ff1e); // bx lr
        for (at, to) in a.branches {
            let delta = labels[to] as i32 - at as i32 - 2;
            assert!((-(1 << 23)..1 << 23).contains(&delta));
            a.code[at] |= delta as u32 & 0x00ff_ffff;
        }
        Some(Self {
            words: *words,
            entries,
            mapping: Mapping::publish(&a.code)?,
        })
    }

    unsafe fn invoke(&self, chip: *mut Cx4, cycles: i32, a: u32, entry: usize) -> i32 {
        type Run = unsafe extern "C" fn(*mut Cx4, i32, u32, *const u32) -> i32;
        // SAFETY: publish installed the AAPCS prologue at offset zero.
        // Entries are internal word offsets from the same translation.
        unsafe {
            let run: Run = std::mem::transmute(self.mapping.base);
            run(chip, cycles, a, self.mapping.base.add(entry))
        }
    }
}

macro_rules! field {
    ($name:ident) => {
        offset_of!(Cx4, $name) as u32
    };
}
use field;
const FLAGS: [u32; 4] = [field!(n), field!(z), field!(c), field!(v)];
const _: () = assert!(field!(data_ram) <= 255);
const EXIT: usize = 256;

#[derive(Default)]
struct Assembler {
    code: Vec<u32>,
    branches: Vec<(usize, usize)>,
}

impl Assembler {
    fn emit(&mut self, word: u32) {
        self.code.push(word);
    }

    fn branch(&mut self, cond: u32, to: usize) {
        self.branches.push((self.code.len(), to));
        self.emit((cond << 28) | 0x0a00_0000);
    }

    // Ordinary 24-bit registers only. Bus triggers and PC writes must
    // enter the interpreter even when their value appears unused.
    fn register(reg: u16) -> Option<u32> {
        Some(match reg {
            0x03 => field!(mdr),
            0x08 => field!(rom),
            0x0c => field!(ram),
            0x13 => field!(mar),
            0x1c => field!(dpr),
            0x60..=0x7f => field!(gpr) + 4 * u32::from(reg & 15),
            _ => return None,
        })
    }

    fn operand(&mut self, word: u16) -> bool {
        if word & 0x400 != 0 {
            self.emit(0xe3a0_3000 | u32::from(word & 255)); // mov r3,#imm
        } else {
            let reg = word & 0x7f;
            match reg {
                1 => {
                    self.emit(0xe590_3000 | field!(mul));
                    self.emit(0xe590_c000 | (field!(mul) + 4));
                    self.emit(0xe1a0_3c23); // mov r3,r3,lsr #24
                    self.emit(0xe183_340c); // orr r3,r3,ip,lsl #8
                }
                2 => {
                    self.emit(0xe590_3000 | field!(mul));
                    self.emit(0xe3c3_34ff); // bic r3,r3,#0xff000000
                }
                _ => {
                    let Some(offset) = Self::register(reg) else {
                        return false;
                    };
                    self.emit(0xe590_3000 | offset);
                }
            }
        }
        true
    }

    fn nz(&mut self, reg: u32) {
        self.emit(0xe1a0_4ba0 | reg); // mov r4,reg,lsr #23
        self.emit(0xe16f_5f10 | reg); // clz r5,reg
        self.emit(0xe1a0_52a5); // mov r5,r5,lsr #5
    }

    fn arithmetic(&mut self, op: Op, shift: u32) {
        use Op::*;
        // Put bit 23 at the ARM sign bit so C reflects the 24-bit ALU.
        self.emit(0xe1a0_c002 | ((8 + shift) << 7));
        match op {
            AddR | AddI => self.emit(0xe09c_c403), // adds ip,ip,r3,lsl #8
            CmpR | CmpI | SubR | SubI => self.emit(0xe07c_c403), // rsbs
            _ => self.emit(0xe05c_c403),           // subs
        }
        self.emit(0x23a0_6001); // movcs r6,#1
        self.emit(0x33a0_6000); // movcc r6,#0
        if matches!(op, AddR | AddI) {
            self.emit(0x63a0_7001);
            self.emit(0x73a0_7000);
        } else {
            // Mirror Cx4::sub's V, not the host subtraction flag.
            // Where x and y have the same sign either can stand for x.
            self.emit(0xe023_7002 | (shift << 7)); // eor r7,r3,r2,lsl #s
            self.emit(0xe023_342c); // eor r3,r3,ip,lsr #8
            self.emit(0xe1c3_7007); // bic r7,r3,r7
            self.emit(0xe7e0_7bd7); // ubfx r7,r7,#23,#1
        }
        if matches!(op, CmpR | CmpI | CmprR | CmprI) {
            self.emit(0xe1a0_c42c); // mov ip,ip,lsr #8
            self.nz(12);
        } else {
            self.emit(0xe1a0_242c);
            self.nz(2);
        }
    }

    fn ram(&mut self, op: Op, byte: u32, imm: u32) {
        if matches!(op, Op::RdRamI | Op::WrRamI) {
            self.emit(0xe590_3000 | field!(dpr));
            self.emit(0xe283_3000 | imm);
            self.emit(0xe7eb_3053); // ubfx r3,r3,#0,#12
        } else {
            self.emit(0xe7eb_3052);
        }
        // Mirror C00-FFF onto 800-BFF. Every resulting byte address
        // is within the inline data_ram array, including for bad input.
        self.emit(0xe353_0b03); // cmp r3,#0xc00
        self.emit(0x2243_3b01); // subcs r3,r3,#0x400
        self.emit(0xe283_3000 | field!(data_ram));
        if matches!(op, Op::RdRamA | Op::RdRamI) {
            self.emit(0xe7d0_c003); // ldrb ip,[r0,r3]
            self.emit(0xe5c0_c000 | (field!(ram) + byte));
        } else {
            self.emit(0xe5d0_c000 | (field!(ram) + byte));
            self.emit(0xe7c0_c003); // strb ip,[r0,r3]
        }
    }

    fn translate(&mut self, pc: usize, word: u16) -> bool {
        use Op::*;
        let op = OPS[usize::from(word >> 8)];
        let sub = (word >> 8) & 3;
        let shift = SHIFTS[usize::from(sub)];
        let imm = u32::from(word & 255);
        match op {
            Nop | Wait => {} // no pending bus transaction on entry
            Jmp | Jz | Jc | Jn | Jv if word & 0x200 == 0 => {
                let flag = match op {
                    Jz => 5,
                    Jc => 6,
                    Jn => 4,
                    Jv => 7,
                    _ => 0,
                };
                if flag == 0 {
                    self.emit(0xe241_1002);
                    self.branch(14, imm as usize);
                } else {
                    self.emit(0xe350_0001 | (flag << 16)); // cmp flag,#1
                    self.emit(0x0241_1002); // subeq r1,r1,#2
                    self.branch(0, imm as usize);
                }
            }
            Skip if pc < 254 => {
                let flag = 7 - u32::from(sub);
                self.emit(0xe350_0000 | (flag << 16) | (imm & 1));
                self.emit(0x0241_1001);
                self.branch(0, pc + 2);
            }
            LdA | LdiA | LdMar | LdiMar | LdMdr | LdiMdr => {
                if !self.operand(word) {
                    return false;
                }
                match op {
                    LdA | LdiA => self.emit(0xe1a0_2003),
                    LdMar | LdiMar => self.emit(0xe580_3000 | field!(mar)),
                    _ => self.emit(0xe580_3000 | field!(mdr)),
                }
            }
            StA => {
                let Some(offset) = Self::register(word & 127) else {
                    return false;
                };
                self.emit(0xe580_2000 | offset);
            }
            Swap => {
                let offset = field!(gpr) + 4 * (imm & 15);
                self.emit(0xe590_3000 | offset);
                self.emit(0xe580_2000 | offset);
                self.emit(0xe1a0_2003);
            }
            MulR | MulI => {
                if !self.operand(word) {
                    return false;
                }
                self.emit(0xe1a0_c402); // sign extend A and operand from bit 23
                self.emit(0xe1a0_c44c);
                self.emit(0xe1a0_3403);
                self.emit(0xe1a0_3443);
                self.emit(0xe0cc_339c); // smull r3,ip,ip,r3
                self.emit(0xe6ff_c07c); // uxth ip,ip
                self.emit(0xe580_3000 | field!(mul));
                self.emit(0xe580_c000 | (field!(mul) + 4));
            }
            AddR | AddI | CmpR | CmpI | CmprR | CmprI | SubR | SubI | SubrR | SubrI => {
                if !self.operand(word) {
                    return false;
                }
                self.arithmetic(op, shift);
            }
            AndR | AndI | OrR | OrI | XorR | XorI | XnorR | XnorI => {
                if !self.operand(word) {
                    return false;
                }
                let base = match op {
                    AndR | AndI => 0xe003_2002,
                    OrR | OrI => 0xe183_2002,
                    _ => 0xe023_2002,
                };
                self.emit(base | (shift << 7));
                if matches!(op, XnorR | XnorI) {
                    self.emit(0xe1e0_2002);
                }
                self.emit(0xe3c2_24ff);
                self.nz(2);
            }
            ShlI | ShrI | AsrI | RorI => {
                let count = imm & 31;
                if (1..=24).contains(&count) {
                    match op {
                        ShlI => self.emit(0xe1a0_2002 | (count << 7)),
                        ShrI => self.emit(0xe1a0_2022 | (count << 7)),
                        AsrI => {
                            self.emit(0xe1a0_2402);
                            self.emit(0xe1a0_2042 | (((count + 8) & 31) << 7));
                        }
                        _ => {
                            self.emit(0xe1a0_3022 | (count << 7));
                            self.emit(0xe183_2002 | ((24 - count) << 7));
                        }
                    }
                    self.emit(0xe3c2_24ff);
                }
                self.nz(2);
            }
            RdRamA | RdRamI | WrRamA | WrRamI => self.ram(op, u32::from(sub), imm),
            _ => return false,
        }
        true
    }
}

// One anonymous mapping per compiled page. Write once, flush caches,
// switch to RX, then keep it immutable until the page is dropped.
struct Mapping {
    base: *mut u32,
    bytes: usize,
}

// SAFETY: publication is complete before the mapping can leave compile().
// No mutation or unmapping is possible while a caller borrows it.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

unsafe extern "C" {
    fn mmap64(addr: *mut u32, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u32;
    fn mprotect(addr: *mut u32, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut u32, len: usize) -> i32;
}

impl Mapping {
    fn publish(words: &[u32]) -> Option<Self> {
        let bytes = std::mem::size_of_val(words);
        // SAFETY: mmap owns this range exclusively until mprotect.
        unsafe {
            let base = mmap64(std::ptr::null_mut(), bytes, 3, 0x22, -1, 0);
            if base as isize == -1 {
                return None;
            }
            let mapping = Self { base, bytes };
            if base.is_null() {
                return None;
            }
            base.copy_from_nonoverlapping(words.as_ptr(), words.len());
            let status: i32;
            core::arch::asm!("svc #0",
                in("r7") 0x0f_0002usize, // Linux ARM cacheflush
                inlateout("r0") base as usize => status,
                in("r1") base as usize + bytes,
                in("r2") 0usize,
            );
            // QEMU linux-user may leave the start address in r0.
            if (status != 0 && status as usize != base as usize) || mprotect(base, bytes, 5) != 0 {
                return None;
            }
            Some(mapping)
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: this is the sole owner of the anonymous mapping.
        unsafe {
            munmap(self.base, self.bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use savestate::State;

    fn fill(chip: &mut Cx4, seed: u32) {
        chip.a = seed;
        chip.gpr = std::array::from_fn(|i| (seed ^ (0x123456 * i as u32)) & 0xffffff);
        chip.mul = 0xff6543800071;
        chip.ram = 0xab8123;
        chip.dpr = seed;
        chip.mdr = 0x7fffab;
        chip.mar = 0xfedcba;
        chip.rom = 0x900123;
        chip.n = seed & 1 != 0;
        chip.z = seed & 2 != 0;
        chip.c = seed & 4 != 0;
        chip.v = seed & 8 != 0;
        chip.left = 1;
    }

    #[test]
    fn one_cycle_for_every_translated_encoding() {
        let mut native = Cx4::new(false);
        let mut reference = Cx4::new(false);
        for i in 0..3072 {
            native.data_ram[i] = (i ^ (i >> 8)) as u8;
        }
        reference.data_ram = native.data_ram;
        let mut count = 0;
        for start in (0..65536).step_by(254) {
            let words = std::array::from_fn(|i| (start + i) as u16);
            let code = Code::compile(&words).expect("executable ARM mapping");
            for (pc, &word) in words.iter().enumerate() {
                let entry = code.entries[pc];
                if entry == 0 || pc >= 254 || start + pc >= 65536 {
                    continue;
                }
                count += 1;
                for seed in [0, 0x7fffff, 0x800000, 0xa92c51, 0xffffff] {
                    fill(&mut native, seed);
                    fill(&mut reference, seed);
                    native.pc = pc as u8;
                    native.left = unsafe { code.invoke(&mut native, 1, seed, entry) };
                    reference.pc = (pc + 1) as u8;
                    reference.left -= 1;
                    reference.instruction(word, &[]);
                    let registers = |m: &Cx4| {
                        (
                            (m.pc, m.left, m.a, m.mul, m.c, m.n, m.v, m.z),
                            m.mdr,
                            m.mar,
                            m.ram,
                            m.rom,
                            m.dpr,
                            m.gpr,
                        )
                    };
                    assert_eq!(
                        registers(&native),
                        registers(&reference),
                        "word {word:04x} seed {seed:06x}"
                    );
                    assert!(
                        native.data_ram == reference.data_ram,
                        "RAM word {word:04x} seed {seed:06x}"
                    );
                }
            }
        }
        assert!(count > 30000, "{count} encodings");
    }

    #[test]
    fn native_loop_matches_interpreter_across_syncs_and_bus_waits() {
        let mut m = Cx4::new(false);
        m.halt = false;
        m.mar = 0x8000;
        // Accumulate, store a mirrored byte, read the bus, wait for
        // MDR, then take a conditional skip and a backwards branch.
        let ops = [
            0x8401, 0xe00c, 0xec0f, 0x612e, 0x1c00, 0x8003, 0x2601, 0x9402, 0x0800,
        ];
        m.dpr = 0xbf4;
        m.program[0].words[..ops.len()].copy_from_slice(&ops);
        let mut reference = m.clone();
        reference.program[0].native.failed = true;
        let rom = vec![0x31; 0x8000];
        let mut now = 0;
        for n in 0..400 {
            now += 1 + (n * 17) % 103;
            reference.run_until(now, &rom);
            m.run_until(now, &rom);
            let mut expected = Vec::new();
            let mut actual = Vec::new();
            reference.save(&mut expected);
            m.save(&mut actual);
            assert!(actual == expected, "diverged at master clock {now}");
        }
        assert!(m.program[0].native.code.is_some());
        assert_ne!(m.data_ram[0x803], 0);
    }

    #[test]
    fn page_reload_and_resume_discard_obsolete_code() {
        let mut m = Cx4::new(false);
        let mut saved = Vec::new();
        m.program[0].words[..2].copy_from_slice(&[0x6401, 0x0800]);
        m.save(&mut saved);
        m.program[0].words[0] = 0x6402;
        for _ in 0..32 {
            m.left = 9;
            m.pc = 0;
            run(&mut m, 0);
        }
        assert_eq!((m.a, m.left, m.pc), (2, 0, 1));
        assert!(m.program[0].native.code.is_some());
        m.load(&mut saved.as_slice()).unwrap();
        m.left = 5;
        run(&mut m, 0);
        assert!(m.program[0].native.code.is_none());
        assert_eq!(m.a, 0);
        m.run_program(0, &[]);
        assert_eq!(m.a, 1);
        m.program[0].words[0] = 0x6402;
        m.program[0].changed();
        m.pc = 0;
        m.left = 1;
        run(&mut m, 0);
        assert_eq!((m.a, m.left), (2, 0));
        assert!(m.program[0].native.code.is_some());
    }
}
