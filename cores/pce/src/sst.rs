//! Runner for the SingleStepTests/huc6280 suite (tests only, never part of the core).
//!
//! The suite is large third-party data, kept out of the repository: point `SOL_PCE_TESTS` at a directory that holds
//! the clone `huc6280/`. Without it the test prints a note and passes, so `cargo test -p pce` works everywhere.
//!
//! - `SOL_PCE_ONLY=73,c3` limits a run to those opcodes.
//! - `SOL_PCE_EXAMPLES=n` prints n failing tests per opcode (default 2).
//! - `SOL_PCE_STRICT=0` only reports; by default a failing test fails the run.
//!
//! The tests were made with Mesen on a flat 2 MiB of memory, cycle by cycle. A block transfer is recorded for 500
//! cycles and 500 bytes at most, so of a long one only the registers, the cycle count and the addresses of those 500
//! cycles can be compared.

use crate::cpu::{Bus, Cpu, ST0_ADDRESS, ST1_ADDRESS, ST2_ADDRESS};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cycle {
    Read(u32, u8),
    Write(u32, u8),
    Idle,
}

struct Flat {
    memory: Vec<u8>,
    log: Vec<Cycle>,
    /// The instruction is ST0, ST1 or ST2, whose write reaches the VDC and so not the flat memory of the tests.
    vdc_store: bool,
}

impl Bus for Flat {
    fn read(&mut self, addr: u32) -> u8 {
        let value = self.memory[addr as usize];
        self.log.push(Cycle::Read(addr, value));
        value
    }
    fn write(&mut self, addr: u32, value: u8) {
        if self.vdc_store && matches!(addr, ST0_ADDRESS | ST1_ADDRESS | ST2_ADDRESS) {
            self.log.push(Cycle::Idle);
            return;
        }
        self.memory[addr as usize] = value;
        self.log.push(Cycle::Write(addr, value));
    }
    fn idle(&mut self) {
        self.log.push(Cycle::Idle);
    }
    fn interrupts(&self) -> u8 {
        0
    }
    fn set_high_speed(&mut self, _high: bool) {}
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> u8 {
        self.at += 1;
        self.data[self.at - 1]
    }
    fn u16(&mut self) -> u16 {
        let value = u16::from_le_bytes(self.data[self.at..self.at + 2].try_into().unwrap());
        self.at += 2;
        value
    }
    fn u32(&mut self) -> u32 {
        let value = u32::from_le_bytes(self.data[self.at..self.at + 4].try_into().unwrap());
        self.at += 4;
        value
    }
}

#[derive(Default, Debug)]
struct Machine {
    a: u8,
    x: u8,
    y: u8,
    s: u8,
    p: u8,
    pc: u16,
    mpr: [u8; 8],
    ram: Vec<(u32, u8)>,
}

fn machine(r: &mut Reader) -> Machine {
    let _size = r.u32();
    let (a, x, y, s, p) = (r.u8(), r.u8(), r.u8(), r.u8(), r.u8());
    let pc = r.u16();
    let mut mpr = [0; 8];
    for entry in &mut mpr {
        *entry = r.u8();
    }
    let pairs = r.u32();
    let ram = (0..pairs)
        .map(|_| {
            let address = r.u32();
            (address, r.u8())
        })
        .collect();
    Machine { a, x, y, s, p, pc, mpr, ram }
}

struct Test {
    name: String,
    initial: Machine,
    last: Machine,
    cycles: u32,
    record: Vec<Cycle>,
}

fn tests(data: &[u8]) -> Vec<Test> {
    let mut r = Reader { data, at: 0 };
    let count = r.u32();
    (0..count)
        .map(|_| {
            let start = r.at;
            let size = r.u32() as usize;
            let name = String::from_utf8_lossy(&data[r.at..r.at + 50]).trim_end_matches(['\0', ' ']).to_string();
            r.at += 50;
            let _opcode = r.u32();
            let initial = machine(&mut r);
            let last = machine(&mut r);
            let cycles = r.u32();
            let recorded = r.u32();
            let record = (0..recorded)
                .map(|_| {
                    let word = r.u32();
                    let (read, write, dummy) = (word & 1 != 0, word & 2 != 0, word & 4 != 0);
                    let (address, value) = ((word >> 3) & 0x1f_ffff, (word >> 24) as u8);
                    match (read && !dummy, write) {
                        (true, _) => Cycle::Read(address, value),
                        (_, true) => Cycle::Write(address, value),
                        _ => Cycle::Idle,
                    }
                })
                .collect();
            r.at = start + size;
            Test { name, initial, last, cycles, record }
        })
        .collect()
}

/// Where the byte after the opcode is in the flat memory.
fn cpu_operand(i: &Machine) -> usize {
    let pc = i.pc.wrapping_add(1);
    (usize::from(i.mpr[usize::from(pc >> 13)]) << 13) | usize::from(pc & 0x1fff)
}

fn describe(cpu: &Cpu) -> String {
    format!(
        "A:{:02x} X:{:02x} Y:{:02x} S:{:02x} P:{:02x} PC:{:04x} MPR:{:02x?}",
        cpu.a, cpu.x, cpu.y, cpu.s, cpu.p, cpu.pc, cpu.mpr
    )
}

fn expected(m: &Machine) -> String {
    format!(
        "A:{:02x} X:{:02x} Y:{:02x} S:{:02x} P:{:02x} PC:{:04x} MPR:{:02x?}",
        m.a, m.x, m.y, m.s, m.p, m.pc, m.mpr
    )
}

/// Runs a test on a machine with clean memory. What differs, or None.
fn run(test: &Test, opcode: u8, flat: &mut Flat) -> Option<String> {
    for &(address, value) in &test.initial.ram {
        flat.memory[address as usize] = value;
    }
    flat.log.clear();
    flat.vdc_store = matches!(opcode, 0x03 | 0x13 | 0x23);
    let i = &test.initial;
    let mut cpu = Cpu::new();
    (cpu.a, cpu.x, cpu.y, cpu.s, cpu.p, cpu.pc, cpu.mpr) = (i.a, i.x, i.y, i.s, i.p, i.pc, i.mpr);
    cpu.step_no_interrupts(flat);

    let long = test.cycles as usize != test.record.len() || test.initial.ram.len() >= 499;
    let mut problem = None;
    let last = &test.last;
    // A long block transfer usually runs over the stack, whose bytes then come from memory the test does not record
    // (they are what A, X and Y are pulled from). TMA with no bit set gives a value the test has no way of saying.
    let unknowable = long || (opcode == 0x43 && flat.memory[cpu_operand(i)] == 0);
    let same = (cpu.s, cpu.p, cpu.pc, cpu.mpr) == (last.s, last.p, last.pc, last.mpr)
        && (unknowable || (cpu.a, cpu.x, cpu.y) == (last.a, last.x, last.y));
    if !same {
        problem = Some(format!("state\n  got  {}\n  want {}", describe(&cpu), expected(last)));
    }
    if problem.is_none() && !long {
        for &(address, value) in &test.last.ram {
            if flat.memory[address as usize] != value {
                problem = Some(format!(
                    "memory {address:06x}: got {:02x}, want {value:02x}",
                    flat.memory[address as usize]
                ));
                break;
            }
        }
    }
    if problem.is_none() && flat.log.len() != test.cycles as usize {
        problem = Some(format!("cycles: got {}, want {}", flat.log.len(), test.cycles));
    }
    if problem.is_none() {
        for (n, (got, want)) in flat.log.iter().zip(&test.record).enumerate() {
            let same = match (got, want) {
                (Cycle::Read(a, _), Cycle::Read(b, _)) | (Cycle::Write(a, _), Cycle::Write(b, _)) if long => a == b,
                _ => got == want,
            };
            if !same {
                problem = Some(format!("cycle {n}: got {got:x?}, want {want:x?}"));
                break;
            }
        }
    }

    // Leave the memory clean for the next test.
    for cycle in &flat.log {
        if let Cycle::Read(address, _) | Cycle::Write(address, _) = cycle {
            flat.memory[*address as usize] = 0;
        }
    }
    for &(address, _) in test.initial.ram.iter().chain(&test.last.ram) {
        flat.memory[address as usize] = 0;
    }
    problem
}

#[test]
fn single_step_tests() {
    let Some(root) = std::env::var_os("SOL_PCE_TESTS").map(PathBuf::from) else {
        println!("SOL_PCE_TESTS is not set: the HuC6280 suite is skipped");
        return;
    };
    let dir = root.join("huc6280/v1");
    let only: Option<Vec<u8>> = std::env::var("SOL_PCE_ONLY")
        .ok()
        .map(|list| list.split(',').filter_map(|o| u8::from_str_radix(o.trim(), 16).ok()).collect());
    let examples: usize = std::env::var("SOL_PCE_EXAMPLES").ok().and_then(|n| n.parse().ok()).unwrap_or(2);
    let strict = std::env::var("SOL_PCE_STRICT").map_or(true, |v| v != "0");

    let mut flat = Flat { memory: vec![0; 1 << 21], log: Vec::with_capacity(1 << 20), vdc_store: false };
    let (mut total, mut failed) = (0usize, 0usize);
    let mut bad = Vec::new();
    for opcode in 0..=255u8 {
        if only.as_ref().is_some_and(|list| !list.contains(&opcode)) {
            continue;
        }
        let path = dir.join(format!("{opcode:02x}.json.bin"));
        let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut failures = 0;
        for test in tests(&data) {
            total += 1;
            if let Some(problem) = run(&test, opcode, &mut flat) {
                failures += 1;
                if failures <= examples {
                    println!("{} P:{:02x} {problem}", test.name, test.initial.p);
                }
            }
        }
        if failures > 0 {
            failed += failures;
            bad.push(format!("{opcode:02x}:{failures}"));
        }
    }
    println!("HuC6280: {} of {total} tests pass", total - failed);
    if !bad.is_empty() {
        println!("failing opcodes: {}", bad.join(" "));
    }
    assert!(!strict || failed == 0, "{failed} HuC6280 tests fail");
}
