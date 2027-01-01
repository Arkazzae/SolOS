use super::*;

struct Ram {
    data: Vec<u8>,
    cycles: u32,
    writes: Vec<(u16, u8)>,
}
impl Bus for Ram {
    fn read(&mut self, a: u16) -> u8 {
        self.cycles += 1;
        self.data[usize::from(a)]
    }
    fn write(&mut self, a: u16, v: u8, _page_one: bool) {
        self.cycles += 1;
        self.data[usize::from(a)] = v;
        self.writes.push((a, v));
    }
    fn idle(&mut self) {
        self.cycles += 1;
    }
}
fn byte(input: &mut &[u8]) -> u8 {
    let b = input[0];
    *input = &input[1..];
    b
}
fn word(input: &mut &[u8]) -> u16 {
    u16::from(byte(input)) | u16::from(byte(input)) << 8
}
fn dword(input: &mut &[u8]) -> u32 {
    u32::from(word(input)) | u32::from(word(input)) << 16
}
fn regs(input: &mut &[u8]) -> Registers {
    Registers {
        pc: word(input),
        a: byte(input),
        x: byte(input),
        y: byte(input),
        sp: byte(input),
        psw: byte(input),
    }
}
fn memory(input: &mut &[u8]) -> Vec<(u16, u8)> {
    (0..dword(input))
        .map(|_| (word(input), byte(input)))
        .collect()
}

#[test]
#[ignore = "download SPC vectors with cores/snes/tests/roms/fetch-spc-vectors.py"]
fn single_step_vectors() {
    let data = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/roms/spc700.bin"
    ))
    .expect("run cores/snes/tests/roms/fetch-spc-vectors.py first");
    assert_eq!(&data[..7], b"SOLSPC\x01");
    let mut input = &data[7..];
    let mut bus = Ram {
        data: vec![0; 65536],
        cycles: 0,
        writes: Vec::new(),
    };
    let mut covered = std::collections::BTreeSet::new();
    let mut failures = Vec::new();
    let mut bad = std::collections::BTreeMap::<u8, u32>::new();
    let mut count = 0;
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
        for &(a, v) in &before {
            bus.data[usize::from(a)] = v;
        }
        let opcode = bus.data[usize::from(initial.pc)];
        covered.insert(opcode);
        bus.cycles = 0;
        bus.writes.clear();
        let mut cpu = Cpu {
            r: initial,
            halted: false,
        };
        cpu.step(&mut bus);
        // The corpus includes two iterations of the halted read/wait loop.
        if matches!(opcode, 0xef | 0xff) {
            cpu.step(&mut bus);
            cpu.step(&mut bus);
        }
        let bad_mem = after.iter().find(|&&(a, v)| bus.data[usize::from(a)] != v);
        if cpu.r != expected || bus.cycles != cycles || bad_mem.is_some() || bus.writes != writes {
            let n = bad.entry(opcode).or_default();
            *n += 1;
            if *n == 1 {
                failures.push(format!("{name}: initial {initial:?}\n expected {expected:?}\n actual   {:?}\n cycles {}/{cycles}, bad memory {bad_mem:?}, writes {:?}/{writes:?}",cpu.r,bus.cycles,bus.writes));
            }
        }
        for &(a, _) in &before {
            bus.data[usize::from(a)] = 0;
        }
        for &(a, _) in &bus.writes {
            bus.data[usize::from(a)] = 0;
        }
        count += 1;
    }
    eprintln!(
        "{count} SPC700 vectors, {} opcodes; failures {bad:?}",
        covered.len()
    );
    assert_eq!(covered.len(), 256);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
