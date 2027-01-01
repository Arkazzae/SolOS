use super::*;
use crate::{Error, Snes};

fn machine(code: &[u8]) -> Snes {
    let mut rom = vec![0; 0x8000];
    rom[0x7fc0..0x7fd5].fill(b' ');
    rom[0x7fd5] = 0x20;
    rom[0x7fd7] = 5;
    rom[0x7ffd] = 0x80;
    let mut m = Snes::new(&rom).unwrap();
    m.bus.apu.cpu.r.pc = 0x200;
    m.bus.apu.bus.ram[0x200..0x200 + code.len()].copy_from_slice(code);
    m
}

#[test]
fn cpu_port_writes_straddle_the_half_cycle_and_survive_resume() {
    // MOV A,$F4 reads 2.5 APU clocks after the start. In NTSC this
    // is between master clocks 52 and 53. MOV $F5,A writes at clock 7.
    for (time, expected) in [(52, 0x42), (53, 0x11)] {
        let mut m = machine(&[0xe4, 0xf4, 0xc4, 0xf5]);
        let old_format = m.save_state();
        m.bus.write_raw(0x2140, 0x11);
        m.bus.clocks = time;
        m.bus.write_raw(0x217c, 0x42);
        assert_eq!(m.bus.apu.bus.clocks, 2);
        let saved = m.save_state();
        let spc = m.spc_snapshot();
        assert_eq!(spc[0x27], expected);
        assert_eq!(m.save_state(), saved);
        let mut copy = machine(&[]);
        copy.load_state(&saved).unwrap();
        for s in [&mut m, &mut copy] {
            s.bus.clocks = 146;
            assert_eq!(s.bus.read_raw(0x2141), 0);
            s.bus.clocks = 147;
            assert_eq!(s.bus.read_raw(0x217d), expected);
        }
        assert_eq!(m.save_state(), copy.save_state());
        copy.load_state(&saved).unwrap();
        copy.load_state(&old_format).unwrap();
        assert_eq!(copy.save_state(), old_format);
    }
}

#[test]
fn control_clear_and_two_byte_store_land_on_their_own_cycles() {
    // MOV $F1,#$10, then MOVW $F4,YA.
    let mut m = machine(&[0x8f, 0x10, 0xf1, 0xda, 0xf4]);
    let apu = &mut m.bus.apu;
    apu.cpu.r.a = 0x56;
    apu.cpu.r.y = 0x78;
    apu.bus.input = [1, 2, 3, 4];
    apu.sync(9);
    assert_eq!(apu.bus.input, [1, 2, 3, 4]);
    apu.bus.input[1] = 5;
    apu.sync(10);
    assert_eq!(apu.bus.input, [0, 0, 3, 4]);
    apu.sync(18);
    assert_eq!(apu.bus.ports, [0x56, 0, 0, 0]);
    apu.sync(20);
    assert_eq!(apu.bus.ports, [0x56, 0x78, 0, 0]);
}

#[test]
fn corrupted_or_duplicate_instruction_prefix_cannot_replace_the_machine() {
    let mut m = machine(&[0xe4, 0xf4]);
    m.bus.apu.sync(5);
    let saved = m.save_state();
    let name = b"\x06spc700";
    let at = saved.windows(name.len()).rposition(|w| w == name).unwrap();
    let data = at + name.len() + 4;
    for (offset, value) in [(0, 0x00), (1, 0xff), (MAX_CYCLES, 255), (MAX_CYCLES + 1, 1)] {
        let mut invalid = saved.clone();
        invalid[data + offset] = value;
        assert_eq!(m.load_state(&invalid), Err(Error::BadState));
        assert_eq!(m.save_state(), saved);
    }
    let mut invalid = saved.clone();
    invalid.extend_from_slice(&saved[at..data + MAX_CYCLES + 3]);
    assert_eq!(m.load_state(&invalid), Err(Error::BadState));
    assert_eq!(m.save_state(), saved);
}

#[test]
fn every_opcode_can_be_split_at_each_half_clock_without_repeating_io() {
    let mut base = Apu::new();
    base.cpu.r.pc = 0x200;
    base.cpu.r.x = 0xfd;
    base.cpu.r.a = 0x55;
    base.bus.output = [7, 1, 2];
    base.bus.input = [0x12, 0xab, 0x34, 0xcd];
    base.bus.writes = Some(Vec::new());
    let mut left = Vec::new();
    let mut right = Vec::new();
    for test in [0x0a, 0x9a, 0xfa] {
        for op in 0..=255 {
            base.bus.test = test;
            base.bus.ram[0x200..0x203].copy_from_slice(&[op, 0xfd, 0xf4]);
            let mut reference = base.clone();
            reference.run_until(1);
            let mut sliced = base.clone();
            for half in 1..=reference.bus.clocks * 2 {
                sliced.sync(half);
                assert_eq!(sliced.bus.clocks, half / 2);
                // Calling the scheduler twice at the same timestamp must be safe.
                sliced.sync(half);
                if sliced.prefix.active() {
                    let mut data = Vec::new();
                    sliced.prefix.save(&mut data);
                    sliced.clear_prefix();
                    sliced.load_prefix(&mut data.as_slice()).unwrap();
                }
            }
            assert!(!sliced.prefix.active());
            left.clear();
            right.clear();
            sliced.save(&mut left);
            reference.save(&mut right);
            assert!(left == right, "opcode {op:02x}, TEST={test:02x}");
            assert_eq!(sliced.bus.writes, reference.bus.writes);
            assert_eq!(sliced.bus.dsp.samples, reference.bus.dsp.samples);
        }
    }
}

#[test]
fn test_register_respects_page_protection_and_ram_disable() {
    // SETP, MOV !$00F0,A, CLRP, MOV !$00F0,A
    let mut m = machine(&[0x40, 0xc5, 0xf0, 0, 0x20, 0xc5, 0xf0, 0]);
    let apu = &mut m.bus.apu;
    apu.cpu.r.a = 0x0e;
    apu.sync(14);
    assert_eq!(apu.bus.test, 0x0a);
    assert_eq!(apu.bus.ram[0xf0], 0x0e);
    apu.sync(28);
    assert_eq!(apu.bus.test, 0x0e);
    apu.bus.write_raw(0x200, 0x99, false);
    assert_eq!(apu.bus.read_raw(0x200), 0x5a);
    assert_eq!(apu.bus.read_raw(0xffc0), 0xcd);
    apu.bus.write_raw(0xf0, 0x0a, false);
    assert_eq!(apu.bus.read_raw(0x200), 0x40);
}

#[test]
fn test_gate_clocks_high_lines_and_idle_uses_the_internal_wait_setting() {
    let mut bus = Bus::new();
    bus.control = 7;
    bus.target = [1, 1, 1];
    bus.tick(72);
    assert_eq!(bus.output, [0, 0, 4]);
    bus.write_raw(0xf0, 0x0b, false);
    assert_eq!(bus.output, [1, 1, 5]);
    bus.write_raw(0xf0, 0x0b, false);
    assert_eq!(bus.output, [1, 1, 5]);
    bus.write_raw(0xf0, 0xca, false);
    spc::Bus::idle(&mut bus);
    assert_eq!(bus.clocks, 82);
    assert_eq!(bus.phase, 80);
    assert_eq!(bus.output, [1, 1, 6]);
}
