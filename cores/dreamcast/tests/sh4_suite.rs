//! The SH-4 interpreter against SingleStepTests/sh4: 236 files of 500 cases, one instruction each, in a
//! four-instruction frame (NOP, the instruction, a delay slot, a NOP) with its fetches, one read or write
//! and the registers before and after. The cases come from Reicast's interpreter.
//!
//! The suite is dev data, not in the repository: set SOL_SH4_TESTS to its folder (or put it in ~/sh4-tests).
//! Without it the test only says so. SOL_SH4_VERBOSE=1 prints the failures, SOL_SH4_ONLY=name selects files.

use dreamcast::{Bus, Fault, Sh4};
use std::path::PathBuf;

const CASES: usize = 500;
const CASE_BYTES: usize = 788;

#[derive(Clone, Default)]
struct State {
    r: [u32; 16],
    r_: [u32; 8],
    fp: [[u32; 16]; 2],
    pc: u32,
    gbr: u32,
    sr: u32,
    ssr: u32,
    spc: u32,
    vbr: u32,
    sgr: u32,
    dbr: u32,
    macl: u32,
    mach: u32,
    pr: u32,
    fpscr: u32,
    fpul: u32,
}

#[derive(Clone, Copy, Default)]
struct Cycle {
    actions: u32,
    fetch_addr: u32,
    write_addr: u32,
    write_val: u64,
    write_size: u32,
    read_addr: u32,
    read_val: u64,
    read_size: u32,
}

struct Case {
    initial: State,
    fin: State,
    cycles: [Cycle; 4],
    opcodes: [u16; 5],
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn state_at(b: &[u8], at: usize) -> State {
    let v: Vec<u32> = (0..69).map(|i| u32_at(b, at + 8 + i * 4)).collect();
    let mut s = State::default();
    s.r.copy_from_slice(&v[0..16]);
    s.r_.copy_from_slice(&v[16..24]);
    s.fp[0].copy_from_slice(&v[24..40]);
    s.fp[1].copy_from_slice(&v[40..56]);
    s.pc = v[56];
    s.gbr = v[57];
    s.sr = v[58];
    s.ssr = v[59];
    s.spc = v[60];
    s.vbr = v[61];
    s.sgr = v[62];
    s.dbr = v[63];
    s.macl = v[64];
    s.mach = v[65];
    s.pr = v[66];
    s.fpscr = v[67];
    s.fpul = v[68];
    s
}

fn parse(bytes: &[u8]) -> Vec<Case> {
    assert_eq!(bytes.len(), CASES * CASE_BYTES, "unexpected file size");
    (0..CASES)
        .map(|i| {
            let base = i * CASE_BYTES;
            let initial = state_at(bytes, base + 4);
            let fin = state_at(bytes, base + 4 + 284);
            let cyc = base + 4 + 568 + 12;
            let mut cycles = [Cycle::default(); 4];
            for (k, c) in cycles.iter_mut().enumerate() {
                let p = cyc + k * 44;
                *c = Cycle {
                    actions: u32_at(bytes, p),
                    fetch_addr: u32_at(bytes, p + 4),
                    write_addr: u32_at(bytes, p + 12),
                    write_val: u64_at(bytes, p + 16),
                    write_size: u32_at(bytes, p + 24),
                    read_addr: u32_at(bytes, p + 28),
                    read_val: u64_at(bytes, p + 32),
                    read_size: u32_at(bytes, p + 40),
                };
            }
            let op = base + 4 + 568 + 188 + 8;
            let mut opcodes = [0u16; 5];
            for (k, o) in opcodes.iter_mut().enumerate() {
                *o = u32_at(bytes, op + k * 4) as u16;
            }
            Case { initial, fin, cycles, opcodes }
        })
        .collect()
}

/// Memory for one case: instruction fetches, reads and writes are checked against the case's cycles.
struct CaseBus<'a> {
    case: &'a Case,
    fetches: usize,
    read: [bool; 4],
    wrote: [bool; 4],
    errors: Vec<String>,
}

impl CaseBus<'_> {
    /// The cycle that carries an access of the instruction just fetched: the suite lists it with the next fetch.
    fn slot(&self) -> usize {
        self.fetches.min(3)
    }

    fn cycle(&self) -> Cycle {
        self.case.cycles[self.slot()]
    }

    fn read(&mut self, addr: u32, size: u32) -> u64 {
        let c = self.cycle();
        let i = self.slot();
        if c.actions & 1 == 0 {
            self.errors.push(format!("cycle {i}: unexpected read of {size} at {addr:#x}"));
            return 0;
        }
        if c.read_addr != addr || c.read_size != size {
            self.errors.push(format!(
                "cycle {i}: read {size} at {addr:#x}, wanted {} at {:#x}",
                c.read_size, c.read_addr
            ));
        }
        self.read[i] = true;
        c.read_val
    }

    fn write(&mut self, addr: u32, size: u32, value: u64) {
        let c = self.cycle();
        let i = self.slot();
        if c.actions & 2 == 0 {
            self.errors.push(format!("cycle {i}: unexpected write of {size} at {addr:#x}"));
            return;
        }
        let mask = if size == 8 { u64::MAX } else { (1u64 << (size * 8)) - 1 };
        if c.write_addr != addr || c.write_size != size || c.write_val & mask != value & mask {
            self.errors.push(format!(
                "cycle {i}: wrote {value:#x} ({size}) at {addr:#x}, wanted {:#x} ({}) at {:#x}",
                c.write_val, c.write_size, c.write_addr
            ));
        }
        self.wrote[i] = true;
    }
}

impl Bus for CaseBus<'_> {
    fn fetch(&mut self, addr: u32) -> Result<u16, Fault> {
        let i = self.fetches;
        self.fetches += 1;
        if i < 4 && (self.case.cycles[i].actions & 4 == 0 || self.case.cycles[i].fetch_addr != addr) {
            self.errors.push(format!("cycle {i}: fetched {addr:#x}, wanted {:#x}", self.case.cycles[i].fetch_addr));
        }
        let off = addr.wrapping_sub(self.case.initial.pc);
        Ok(if off < 8 && off.is_multiple_of(2) { self.case.opcodes[(off / 2) as usize] } else { self.case.opcodes[4] })
    }
    fn read8(&mut self, a: u32) -> Result<u8, Fault> {
        Ok(self.read(a, 1) as u8)
    }
    fn read16(&mut self, a: u32) -> Result<u16, Fault> {
        Ok(self.read(a, 2) as u16)
    }
    fn read32(&mut self, a: u32) -> Result<u32, Fault> {
        Ok(self.read(a, 4) as u32)
    }
    fn read64(&mut self, a: u32) -> Result<u64, Fault> {
        Ok(self.read(a, 8))
    }
    fn write8(&mut self, a: u32, v: u8) -> Result<(), Fault> {
        self.write(a, 1, v as u64);
        Ok(())
    }
    fn write16(&mut self, a: u32, v: u16) -> Result<(), Fault> {
        self.write(a, 2, v as u64);
        Ok(())
    }
    fn write32(&mut self, a: u32, v: u32) -> Result<(), Fault> {
        self.write(a, 4, v as u64);
        Ok(())
    }
    fn write64(&mut self, a: u32, v: u64) -> Result<(), Fault> {
        self.write(a, 8, v);
        Ok(())
    }
}

fn load(cpu: &mut Sh4, s: &State) {
    cpu.r = s.r;
    cpu.r_bank = s.r_;
    // The suite lists the registers by role, not by bank: FP1 is FR0-FR15 and FP0 is XF0-XF15 whatever
    // FPSCR.FR says (its interpreter swaps the arrays when FR changes).
    let fr = (s.fpscr >> 21) as usize & 1;
    cpu.fp[fr] = s.fp[1];
    cpu.fp[fr ^ 1] = s.fp[0];
    cpu.pc = s.pc;
    cpu.gbr = s.gbr;
    cpu.sr = s.sr;
    cpu.ssr = s.ssr;
    cpu.spc = s.spc;
    cpu.vbr = s.vbr;
    cpu.sgr = s.sgr;
    cpu.dbr = s.dbr;
    cpu.macl = s.macl;
    cpu.mach = s.mach;
    cpu.pr = s.pr;
    cpu.fpscr = s.fpscr & 0x003F_FFFF;
    cpu.fpul = s.fpul;
    cpu.set_delay(None);
    cpu.sleeping = false;
    cpu.relaxed = true;
}

/// Two float registers agree when they are the same bits, both NaN, or within a few units in the last place:
/// the suite's own comparison allows for the host FPU the cases were made on.
fn float_close(mine: u32, theirs: u32) -> bool {
    if mine == theirs {
        return true;
    }
    let (a, b) = (f32::from_bits(mine), f32::from_bits(theirs));
    if a.is_nan() && b.is_nan() {
        return true;
    }
    let d = mine.wrapping_sub(theirs);
    !(5..=0xFFFF_FFFB).contains(&d)
}

/// FSCA's results come from a table with 26 fractional bits; ours are within a step or two of it.
fn fsca_close(mine: u32, theirs: u32) -> bool {
    float_close(mine, theirs) || (f32::from_bits(mine) - f32::from_bits(theirs)).abs() <= 2.0f32.powi(-24)
}

/// FIPR and FTRV sum four products; the console rounds once, the reference after every step, and what is
/// left after a cancellation differs by a few dozen units in the last place.
fn vector_close(mine: u32, theirs: u32) -> bool {
    let d = mine.wrapping_sub(theirs) as i32;
    d.unsigned_abs() <= 64 && (mine ^ theirs) >> 31 == 0
}

/// The two registers of a double that are both NaN agree, whatever their payloads: the reference makes the
/// ARM default NaN, the console its own.
fn double_nan(a: [u32; 2], b: [u32; 2]) -> bool {
    f64::from_bits((a[0] as u64) << 32 | a[1] as u64).is_nan() && f64::from_bits((b[0] as u64) << 32 | b[1] as u64).is_nan()
}

fn compare(cpu: &Sh4, want: &State, case: &Case, out: &mut Vec<String>) {
    let op = case.opcodes[1] as u32;
    let fsca = op & 0xF1FF == 0xF0FD;
    let vector_op = op & 0xF0FF == 0xF0ED || op & 0xF3FF == 0xF1FD;
    let ftrc_nan = op & 0xF0FF == 0xF03D && f32::from_bits(case.initial.fp[1][(op >> 8) as usize & 15]).is_nan();
    macro_rules! eq {
        ($name:expr, $mine:expr, $theirs:expr) => {
            if $mine != $theirs {
                out.push(format!("{} = {:#x}, wanted {:#x}", $name, $mine, $theirs));
            }
        };
    }
    for i in 0..16 {
        eq!(format!("R{i}"), cpu.r[i], want.r[i]);
    }
    for i in 0..8 {
        eq!(format!("R{i}'"), cpu.r_bank[i], want.r_[i]);
    }
    let fr = (cpu.fpscr >> 21) as usize & 1;
    for b in 0..2 {
        for i in 0..16 {
            let (mine, theirs) = (cpu.fp[fr ^ b ^ 1][i], want.fp[b][i]);
            let pair = i & !1;
            let nan_pair = double_nan(
                [cpu.fp[fr ^ b ^ 1][pair], cpu.fp[fr ^ b ^ 1][pair + 1]],
                [want.fp[b][pair], want.fp[b][pair + 1]],
            );
            // Overflow ends in an infinity or a number near the largest, depending on the order of the sums.
            let huge = |x: u32| f32::from_bits(x).abs() >= 1.0e38;
            let both_huge = vector_op && huge(mine) && huge(theirs);
            let close = if fsca {
                fsca_close(mine, theirs)
            } else if vector_op {
                vector_close(mine, theirs) || float_close(mine, theirs)
            } else {
                float_close(mine, theirs)
            };
            if !(close || nan_pair || both_huge) {
                out.push(format!("FP{b}[{i}] = {:#x}, wanted {:#x}", cpu.fp[fr ^ b ^ 1][i], want.fp[b][i]));
            }
        }
    }
    eq!("PC", cpu.pc, want.pc);
    eq!("GBR", cpu.gbr, want.gbr);
    eq!("SR", cpu.sr, want.sr);
    eq!("SSR", cpu.ssr, want.ssr);
    eq!("SPC", cpu.spc, want.spc);
    eq!("VBR", cpu.vbr, want.vbr);
    eq!("SGR", cpu.sgr, want.sgr);
    eq!("DBR", cpu.dbr, want.dbr);
    eq!("MACL", cpu.macl, want.macl);
    eq!("MACH", cpu.mach, want.mach);
    eq!("PR", cpu.pr, want.pr);
    eq!("FPSCR", cpu.fpscr, want.fpscr & 0x003F_FFFF);
    // Reicast clamps FTRC of a float at or above 2^31 to 0x7fffff80; the console saturates to 0x7fffffff.
    if !(ftrc_nan || cpu.fpul == 0x7FFF_FFFF && want.fpul == 0x7FFF_FF80) {
        eq!("FPUL", cpu.fpul, want.fpul);
    }
}

fn suite_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("SOL_SH4_TESTS") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME")?).join("sh4-tests"),
    };
    dir.is_dir().then_some(dir)
}

#[test]
fn single_step_suite() {
    let Some(dir) = suite_dir() else {
        eprintln!("SingleStepTests/sh4 not found (SOL_SH4_TESTS): skipped");
        return;
    };
    let verbose = std::env::var_os("SOL_SH4_VERBOSE").is_some();
    let only = std::env::var("SOL_SH4_ONLY").ok();
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".json.bin"))
        // The reference runs TRAPA as a no-op, with no exception; our own tests cover the real one.
        .filter(|n| !n.starts_with("11000011iiiiiiii"))
        .filter(|n| only.as_ref().is_none_or(|o| n.contains(o.as_str())))
        .collect();
    names.sort();
    assert!(!names.is_empty(), "no test files in {}", dir.display());
    let (mut failed_files, mut failed_cases, mut total) = (0, 0, 0);
    for name in &names {
        let cases = parse(&std::fs::read(dir.join(name)).unwrap());
        let mut bad = 0;
        let mut first: Option<(usize, Vec<String>)> = None;
        for (index, case) in cases.iter().enumerate() {
            let mut cpu = Sh4::new();
            load(&mut cpu, &case.initial);
            let mut bus = CaseBus { case, fetches: 0, read: [false; 4], wrote: [false; 4], errors: vec![] };
            for _ in 0..4 {
                cpu.step(&mut bus);
            }
            // The reference runs a delayed branch's slot inside the branch, so a branch that is the
            // fourth instruction (one that jumps back onto itself) takes its slot too.
            if cpu.in_delay_slot() {
                cpu.step(&mut bus);
            }
            let mut problems = std::mem::take(&mut bus.errors);
            for (i, c) in case.cycles.iter().enumerate() {
                if c.actions & 1 != 0 && !bus.read[i] {
                    problems.push(format!("cycle {i}: the read at {:#x} never came", c.read_addr));
                }
                if c.actions & 2 != 0 && !bus.wrote[i] {
                    problems.push(format!("cycle {i}: the write at {:#x} never came", c.write_addr));
                }
            }
            compare(&cpu, &case.fin, case, &mut problems);
            if !problems.is_empty() && std::env::var_os("SOL_SH4_ALL").is_some() {
                let m = (case.opcodes[1] >> 8) as usize & 15;
                println!(
                    "  {name} #{index}: {:04x} FR[{m}] in {:#x} fpul {:#x} -> {:#x}; {}",
                    case.opcodes[1],
                    case.initial.fp[1][m],
                    case.initial.fpul,
                    case.fin.fpul,
                    problems.join("; ")
                );
            }
            total += 1;
            if !problems.is_empty() {
                bad += 1;
                if first.is_none() {
                    first = Some((index, problems));
                }
            }
        }
        if bad > 0 {
            failed_files += 1;
            failed_cases += bad;
            if verbose {
                let (index, problems) = first.unwrap();
                let c = &cases[index];
                println!("{name}: {bad}/{CASES} fail; case {index}, opcodes {:04x?}", c.opcodes);
                println!("    SR {:#x}, FPSCR {:#x}, PC {:#x}", c.initial.sr, c.initial.fpscr, c.initial.pc);
                let mut changed = Vec::new();
                macro_rules! ch {
                    ($n:expr, $a:expr, $b:expr) => {
                        if $a != $b {
                            changed.push(format!("{} {:#x}->{:#x}", $n, $a, $b));
                        }
                    };
                }
                for i in 0..16 {
                    ch!(format!("R{i}"), c.initial.r[i], c.fin.r[i]);
                }
                for i in 0..8 {
                    ch!(format!("R{i}'"), c.initial.r_[i], c.fin.r_[i]);
                }
                ch!("PC", c.initial.pc, c.fin.pc);
                ch!("SR", c.initial.sr, c.fin.sr);
                ch!("SSR", c.initial.ssr, c.fin.ssr);
                ch!("SPC", c.initial.spc, c.fin.spc);
                ch!("SGR", c.initial.sgr, c.fin.sgr);
                ch!("PR", c.initial.pr, c.fin.pr);
                ch!("FPSCR", c.initial.fpscr, c.fin.fpscr);
                ch!("FPUL", c.initial.fpul, c.fin.fpul);
                ch!("MACL", c.initial.macl, c.fin.macl);
                ch!("MACH", c.initial.mach, c.fin.mach);
                ch!("GBR", c.initial.gbr, c.fin.gbr);
                for b in 0..2 {
                    for i in 0..16 {
                        ch!(format!("FP{b}[{i}]"), c.initial.fp[b][i], c.fin.fp[b][i]);
                    }
                }
                println!("    expected changes: {}", changed.join(", "));
                println!("    VBR {:#x}", c.initial.vbr);
                if std::env::var_os("SOL_SH4_FP").is_some() {
                    println!("    FP0 {:x?}", c.initial.fp[0]);
                    println!("    FP1 {:x?}", c.initial.fp[1]);
                }
                for p in problems.iter().take(8) {
                    println!("    {p}");
                }
            } else {
                println!("{name}: {bad}/{CASES} fail");
            }
        }
    }
    println!("{total} cases in {} files, {failed_cases} fail in {failed_files} files", names.len());
    assert_eq!(failed_cases, 0, "{failed_cases} cases of {failed_files} files fail");
}
