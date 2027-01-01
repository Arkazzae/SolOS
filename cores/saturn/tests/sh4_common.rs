//! The SH-2 against SingleStepTests/sh4, on the instructions the two share: one instruction per case in a
//! four-instruction frame (NOP, the instruction, a delay slot, a NOP) with the registers before and after and
//! the memory access it makes. The cases come from Reicast's SH-4 interpreter.
//!
//! The SH-4 has more than the SH-2 (floating point, SHAD/SHLD, banked registers, PREF, MOVCA, the exception
//! registers) and its SR has more bits, so a file is run when the SH-2 has that instruction and SR is compared
//! in the bits the SH-2 has. Cycle counts are not compared: the two chips differ.
//!
//! The suite is dev data, not in the repository: set SOL_SH4_TESTS to its folder (or put it in ~/sh4-tests).
//! Without it the test only says so. SOL_SH4_VERBOSE=1 prints the failures, SOL_SH4_ONLY=name selects files.

use saturn::sh2::{Bus, Sh2, SR_MASK};
use std::path::PathBuf;

const CASES: usize = 500;
const CASE_BYTES: usize = 788;

#[derive(Clone, Default)]
struct State {
    r: [u32; 16],
    pc: u32,
    gbr: u32,
    sr: u32,
    vbr: u32,
    macl: u32,
    mach: u32,
    pr: u32,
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
    s.pc = v[56];
    s.gbr = v[57];
    s.sr = v[58];
    s.vbr = v[61];
    s.macl = v[64];
    s.mach = v[65];
    s.pr = v[66];
    s
}

fn parse(bytes: &[u8]) -> Vec<Case> {
    assert_eq!(bytes.len(), CASES * CASE_BYTES, "unexpected file size");
    (0..CASES)
        .map(|i| {
            let base = i * CASE_BYTES;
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
            Case { initial: state_at(bytes, base + 4), fin: state_at(bytes, base + 4 + 284), cycles, opcodes }
        })
        .collect()
}

/// Memory for one case: the fetches give the frame's opcodes, and the read and the write the instruction makes
/// are checked against the case's cycles (the access is listed with the fetch after the instruction's).
struct CaseBus<'a> {
    case: &'a Case,
    fetches: usize,
    errors: Vec<String>,
    read: [bool; 4],
    wrote: [bool; 4],
}

impl CaseBus<'_> {
    fn slot(&self) -> usize {
        self.fetches.min(3)
    }
    fn read(&mut self, addr: u32, size: u32) -> u64 {
        let (c, i) = (self.case.cycles[self.slot()], self.slot());
        if c.actions & 1 == 0 {
            self.errors.push(format!("cycle {i}: unexpected read of {size} at {addr:#x}"));
            return 0;
        }
        if c.read_addr != addr || c.read_size != size {
            self.errors.push(format!("cycle {i}: read {size} at {addr:#x}, wanted {} at {:#x}", c.read_size, c.read_addr));
        }
        self.read[i] = true;
        c.read_val
    }
    fn write(&mut self, addr: u32, size: u32, value: u64) {
        let (c, i) = (self.case.cycles[self.slot()], self.slot());
        if c.actions & 2 == 0 {
            self.errors.push(format!("cycle {i}: unexpected write of {size} at {addr:#x}"));
            return;
        }
        let mut mask = if size == 8 { u64::MAX } else { (1u64 << (size * 8)) - 1 };
        // STC.L SR,@-Rn stores the SH-4's SR, which has more bits.
        if self.case.opcodes[1] & 0xf0ff == 0x4003 {
            mask &= u64::from(SR_MASK);
        }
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
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.fetches += 1;
        let off = addr.wrapping_sub(self.case.initial.pc);
        if off < 8 && off.is_multiple_of(2) { self.case.opcodes[(off / 2) as usize] } else { self.case.opcodes[4] }
    }
    fn read8(&mut self, a: u32) -> u8 {
        self.read(a, 1) as u8
    }
    fn read16(&mut self, a: u32) -> u16 {
        self.read(a, 2) as u16
    }
    fn read32(&mut self, a: u32) -> u32 {
        self.read(a, 4) as u32
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.write(a, 1, v as u64);
    }
    fn write16(&mut self, a: u32, v: u16) {
        self.write(a, 2, v as u64);
    }
    fn write32(&mut self, a: u32, v: u32) {
        self.write(a, 4, v as u64);
    }
}

fn load(cpu: &mut Sh2, s: &State) {
    cpu.r = s.r;
    cpu.pc = s.pc;
    cpu.gbr = s.gbr;
    cpu.sr = s.sr & SR_MASK;
    cpu.vbr = s.vbr;
    cpu.macl = s.macl;
    cpu.mach = s.mach;
    cpu.pr = s.pr;
    cpu.sleeping = false;
    cpu.irq_blocked = false;
}

fn compare(cpu: &Sh2, want: &State, op: u16, out: &mut Vec<String>) {
    macro_rules! eq {
        ($name:expr, $mine:expr, $theirs:expr) => {
            if $mine != $theirs {
                out.push(format!("{} = {:#x}, wanted {:#x}", $name, $mine, $theirs));
            }
        };
    }
    for i in 0..16 {
        // STC SR,Rn stores the SH-4's SR, which has more bits.
        let mask = if op & 0xf0ff == 0x0002 && i == usize::from((op >> 8) & 15) { SR_MASK } else { u32::MAX };
        eq!(format!("R{i}"), cpu.r[i] & mask, want.r[i] & mask);
    }
    eq!("PC", cpu.pc, want.pc);
    eq!("GBR", cpu.gbr, want.gbr);
    eq!("SR", cpu.sr, want.sr & SR_MASK);
    eq!("VBR", cpu.vbr, want.vbr);
    eq!("MACL", cpu.macl, want.macl);
    eq!("MACH", cpu.mach, want.mach);
    eq!("PR", cpu.pr, want.pr);
}

fn suite_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("SOL_SH4_TESTS") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME")?).join("sh4-tests"),
    };
    dir.is_dir().then_some(dir)
}

/// The SH-4 instructions the SH-2 does not have (or runs differently), by the bit pattern in the file's name
/// (n, m, d and i are fields). A file is skipped only when its pattern starts with one of these.
const SH4_ONLY: &[(&str, &str)] = &[
    ("1111", "floating point"),
    ("0000000000011011", "SLEEP: the reference does not stop (a unit test covers it)"),
    ("0000000000101011", "RTE: the SH-4 returns by SSR and SPC, the SH-2 by the stack"),
    ("0000000000111000", "LDTLB"),
    ("0000000001001000", "CLRS"),
    ("0000000001011000", "SETS"),
    ("0000nnnn00110010", "STC SSR,Rn"),
    ("0000nnnn01000010", "STC SPC,Rn"),
    ("0000nnnn00111010", "STC SGR,Rn"),
    ("0000nnnn01011010", "STS FPUL,Rn"),
    ("0000nnnn01101010", "STS FPSCR,Rn"),
    ("0000nnnn11111010", "STC DBR,Rn"),
    ("0000nnnn1mmm0010", "STC Rm_BANK,Rn"),
    ("0000nnnn10000011", "PREF"),
    ("0000nnnn10010011", "OCBI"),
    ("0000nnnn10100011", "OCBP"),
    ("0000nnnn10110011", "OCBWB"),
    ("0000nnnn11000011", "MOVCA.L"),
    ("0100nnnnmmmm1100", "SHAD"),
    ("0100nnnnmmmm1101", "SHLD"),
    ("0100mmmm00110111", "LDC.L @Rm+,SSR"),
    ("0100mmmm00111110", "LDC Rm,SSR"),
    ("0100mmmm01000111", "LDC.L @Rm+,SPC"),
    ("0100mmmm01001110", "LDC Rm,SPC"),
    ("0100mmmm01010110", "LDS.L @Rm+,FPUL"),
    ("0100mmmm01011010", "LDS Rm,FPUL"),
    ("0100mmmm01100110", "LDS.L @Rm+,FPSCR"),
    ("0100mmmm01101010", "LDS Rm,FPSCR"),
    ("0100mmmm11110110", "LDC.L @Rm+,DBR"),
    ("0100mmmm11111010", "LDC Rm,DBR"),
    ("0100mmmm1nnn0111", "LDC.L @Rm+,Rn_BANK"),
    ("0100mmmm1nnn1110", "LDC Rm,Rn_BANK"),
    ("0100nnnn00110010", "STC.L SGR,@-Rn"),
    ("0100nnnn00110011", "STC.L SSR,@-Rn"),
    ("0100nnnn01000011", "STC.L SPC,@-Rn"),
    ("0100nnnn01010010", "STS.L FPUL,@-Rn"),
    ("0100nnnn01100010", "STS.L FPSCR,@-Rn"),
    ("0100nnnn11110010", "STC.L DBR,@-Rn"),
    ("0100nnnn1mmm0011", "STC.L Rm_BANK,@-Rn"),
    ("11000011", "TRAPA: the reference runs it as a no-op (a unit test covers the real one)"),
];

fn sh4_only(file: &str) -> bool {
    let pattern = &file[..16];
    SH4_ONLY.iter().any(|(p, _)| pattern.starts_with(p))
}

/// A case in which the reference swaps the register banks (SR.RB changes), which the SH-2 does not have.
fn bank_switch(case: &Case) -> bool {
    (case.initial.sr ^ case.fin.sr) & (1 << 29) != 0
}

/// A case the reference runs where the SH-2 would take an address error: a word or long access at an odd or
/// unaligned address, or an instruction fetched from an odd one. The reference does neither check.
fn unaligned(case: &Case) -> bool {
    case.cycles.iter().any(|c| {
        (c.actions & 1 != 0 && c.read_size > 1 && c.read_addr % c.read_size.min(4) != 0)
            || (c.actions & 2 != 0 && c.write_size > 1 && c.write_addr % c.write_size.min(4) != 0)
            || (c.actions & 4 != 0 && c.fetch_addr & 1 != 0)
    })
}

#[test]
fn single_step_common_instructions() {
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
        .filter(|n| only.as_ref().is_none_or(|o| n.contains(o.as_str())))
        .collect();
    names.sort();
    let (mut ran, mut skipped, mut failed_files, mut failed_cases, mut total, mut left_out) = (0, Vec::new(), 0, 0, 0, 0);
    for name in &names {
        if sh4_only(name) {
            skipped.push(name.split('_').next().unwrap().to_owned());
            continue;
        }
        ran += 1;
        let cases = parse(&std::fs::read(dir.join(name)).unwrap());
        let (mut bad, mut first) = (0, None);
        for (index, case) in cases.iter().enumerate() {
            if unaligned(case) || bank_switch(case) {
                left_out += 1;
                continue;
            }
            let mut cpu = Sh2::new();
            load(&mut cpu, &case.initial);
            let mut bus = CaseBus { case, fetches: 0, errors: vec![], read: [false; 4], wrote: [false; 4] };
            // A delayed branch runs its slot inside the step, so the four fetches of the frame are not four steps.
            for _ in 0..16 {
                if bus.fetches >= 4 {
                    break;
                }
                cpu.step(&mut bus);
                // SLEEP waits for an interrupt; the reference runs it on.
                cpu.sleeping = false;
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
            compare(&cpu, &case.fin, case.opcodes[1], &mut problems);
            total += 1;
            if !problems.is_empty() {
                bad += 1;
                first.get_or_insert((index, problems));
            }
        }
        if bad > 0 {
            failed_files += 1;
            failed_cases += bad;
            if verbose {
                let (index, problems) = first.unwrap();
                let c = &cases[index];
                println!("{name}: {bad}/{CASES} fail; case {index}, opcodes {:04x?}, SR {:#x}", c.opcodes, c.initial.sr);
                for p in problems.iter().take(8) {
                    println!("    {p}");
                }
            }
        }
    }
    println!("{ran} files run, {} skipped as SH-4 only: {}", skipped.len(), skipped.join(" "));
    println!("{total} cases run, {left_out} left out (an unaligned access or an odd fetch the SH-2 would fault on, or a register bank switch it lacks), {failed_cases} failed in {failed_files} files");
    assert_eq!(failed_cases, 0, "SH-2 cases that disagree with the suite (SOL_SH4_VERBOSE=1 lists them)");
}
