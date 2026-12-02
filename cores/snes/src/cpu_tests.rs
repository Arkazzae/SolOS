//! External single-instruction tests: registers, memory, ordered writes,
//! and total CPU cycles. These do not assert every idle bus signal.
use super::*;

struct Ram {
    data: Vec<u8>,
    cycles: u32,
    writes: Vec<(u32, u8)>,
}

impl Bus for Ram {
    fn read(&mut self, addr: u32) -> u8 {
        self.cycles += 1;
        self.data[addr as usize]
    }
    fn write(&mut self, addr: u32, value: u8) {
        self.cycles += 1;
        self.data[addr as usize] = value;
        self.writes.push((addr, value));
    }
    fn idle(&mut self) {
        self.cycles += 1;
    }
}

fn byte(input: &mut &[u8]) -> u8 {
    let n = input[0];
    *input = &input[1..];
    n
}
fn word(input: &mut &[u8]) -> u16 {
    u16::from(byte(input)) | u16::from(byte(input)) << 8
}
fn dword(input: &mut &[u8]) -> u32 {
    u32::from(word(input)) | u32::from(word(input)) << 16
}
fn regs(input: &mut &[u8]) -> Registers {
    Registers {
        a: word(input),
        x: word(input),
        y: word(input),
        s: word(input),
        d: word(input),
        pc: word(input),
        dbr: byte(input),
        pbr: byte(input),
        p: byte(input),
        e: byte(input) != 0,
    }
}
fn memory(input: &mut &[u8]) -> Vec<(u32, u8)> {
    let n = dword(input);
    (0..n).map(|_| (dword(input), byte(input))).collect()
}

#[test]
#[ignore = "download the public vectors with cores/snes/tests/roms/fetch.sh"]
fn single_step_vectors() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/roms/65816.bin");
    let data = std::fs::read(path).expect("run cores/snes/tests/roms/fetch.sh first");
    assert_eq!(&data[..7], b"SOL816\x01");
    let mut input = &data[7..];
    let mut ram = Ram {
        data: vec![0; 1 << 24],
        cycles: 0,
        writes: Vec::new(),
    };
    let mut failures = Vec::new();
    let mut bad_opcodes = std::collections::BTreeMap::<String, usize>::new();
    let mut count = 0;
    let mut oracle_differences = 0;
    let mut covered = std::collections::BTreeSet::new();
    while !input.is_empty() {
        let len = usize::from(byte(&mut input));
        let name = std::str::from_utf8(&input[..len]).unwrap();
        input = &input[len..];
        let initial = regs(&mut input);
        let before = memory(&mut input);
        let expected = regs(&mut input);
        let after = memory(&mut input);
        let cycles = dword(&mut input);
        let writes = memory(&mut input);
        for &(addr, value) in &before {
            ram.data[addr as usize] = value;
        }
        ram.cycles = 0;
        ram.writes.clear();
        let mut cpu = Cpu {
            r: initial,
            waiting: false,
            stopped: false,
        };
        cpu.stack_page();
        let opcode = ram.data[(u32::from(initial.pbr) << 16 | u32::from(initial.pc)) as usize];
        let operand = ram.data
            [(u32::from(initial.pbr) << 16 | u32::from(initial.pc.wrapping_add(1))) as usize];
        // This pinned corpus does not model the SNES (d,X) page-wrap bug
        // with E=1 and an unaligned D. gilyon's hardware-oriented full ROM
        // covers it, as does ares' readDirectX. Exclude only that exact
        // address boundary, report the count, and still check its timing.
        // https://github.com/gilyon/snes-tests/tree/main/cputest#faq
        let oracle_diff = initial.e
            && opcode & 0x1f == 1
            && initial.d & 0xff != 0
            && initial
                .d
                .wrapping_add(initial.x)
                .wrapping_add(u16::from(operand))
                & 0xff
                == 0xff;
        covered.insert((opcode, initial.e));
        cpu.step(&mut ram);
        // Upstream runs MVN/MVP to completion, while the core exposes one
        // byte at a time so interrupts can break into a long block move.
        if matches!(opcode, 0x44 | 0x54) {
            for _ in 0..65536 {
                if ram.cycles >= cycles {
                    break;
                }
                cpu.step(&mut ram);
            }
        }
        let bad_mem = after.iter().find(|&&(a, v)| ram.data[a as usize] != v);
        if oracle_diff {
            oracle_differences += 1;
        }
        if ram.cycles != cycles
            || !oracle_diff && (cpu.r != expected || bad_mem.is_some() || ram.writes != writes)
        {
            let key = format!("{opcode:02x}.{}", if initial.e { "e" } else { "n" });
            let n = bad_opcodes.entry(key).or_default();
            *n += 1;
            if *n == 1 {
                failures.push(format!("{name}:\n initial {initial:?}\n expected {expected:?}\n actual   {:?}\n cycles {}/{cycles}, bad memory {bad_mem:?}, writes match {}",cpu.r,ram.cycles,ram.writes==writes));
            }
        }
        // Keep the reusable flat bus deterministic without clearing 16 MB
        // per case. Instructions only alter the listed writes.
        for &(addr, _) in &before {
            ram.data[addr as usize] = 0;
        }
        for &(addr, _) in &ram.writes {
            ram.data[addr as usize] = 0;
        }
        count += 1;
    }
    eprintln!(
        "{} instruction vectors checked; {oracle_differences} excluded (SNES (d,X) wrap differs from oracle; cycles checked); failing opcodes: {bad_opcodes:?}",
        count - oracle_differences
    );
    assert_eq!(
        covered.len(),
        512,
        "fixture must cover every opcode in both modes"
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
