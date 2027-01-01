use super::*;
use savestate::State;

fn run(program: &[u8]) -> Gsu {
    let mut rom = vec![1; 0x8000];
    rom[..program.len()].copy_from_slice(program);
    let mut ram = vec![0; 0x20000];
    let mut chip = Gsu::new(false);
    chip.r[15] = 0x8000;
    chip.flags = GO;
    chip.scmr = 0x18;
    chip.run_until(10000, &rom, &mut ram);
    assert_eq!(chip.flags & GO, 0);
    chip
}

#[test]
fn arithmetic_carry_overflow_compare_and_prefix_reset() {
    let mut chip = Gsu::new(false);
    let mut ram = vec![0; 0x20000];
    let mut memory = Memory {
        rom: &[0; 0x8000],
        ram: &mut ram,
    };
    chip.r[0] = 0x7fff;
    chip.r[1] = 1;
    chip.dest = 2;
    chip.run_instruction(0x51, &mut memory);
    assert_eq!(chip.r[2], 0x8000);
    assert_eq!(chip.flags & (C | V | S | Z), V | S);
    chip.r[0] = 0;
    chip.run_instruction(0x61, &mut memory);
    assert_eq!(chip.r[0], 0xffff);
    assert_eq!(chip.flags & (C | V | S | Z), S);
    chip.r[0] = 0;
    chip.r[1] = 0;
    chip.flags = ALT1;
    chip.run_instruction(0x61, &mut memory); // SBC with borrow
    assert_eq!(chip.r[0], 0xffff);
    chip.r[0] = 3;
    chip.r[1] = 4;
    chip.r[2] = 0xbeef;
    chip.dest = 2;
    chip.flags = ALT1 | ALT2 | B;
    chip.run_instruction(0x61, &mut memory); // CMP leaves destination intact
    assert_eq!(chip.r[2], 0xbeef);
    assert_eq!(chip.flags & (S | C), S);
    assert_eq!(
        (chip.source, chip.dest, chip.flags & (ALT1 | ALT2 | B)),
        (0, 0, 0)
    );
    chip.r[0] = 0xfff1;
    chip.flags = ALT2;
    chip.run_instruction(0x5f, &mut memory); // ADD #15
    assert_eq!(chip.r[0], 0);
    assert_eq!(chip.flags & (C | Z | S | V), C | Z);
}

#[test]
fn byte_operations_moves_and_merge_have_special_flags() {
    let mut chip = Gsu::new(false);
    let mut ram = vec![0; 0x20000];
    let mut memory = Memory {
        rom: &[0; 0x8000],
        ram: &mut ram,
    };
    for (op, value, result, sign) in [
        (0x95, 0xab80, 0xff80, true),
        (0x9e, 0xab80, 0x80, true),
        (0xc0, 0x80ab, 0x80, true),
        (0x4d, 0x1234, 0x3412, false),
        (0x96, 0xffff, 0xffff, true),
    ] {
        chip.r[0] = value;
        chip.run_instruction(op, &mut memory);
        assert_eq!(chip.r[0], result);
        assert_eq!(chip.flags & S != 0, sign);
    }
    chip.r[0] = 0xffff;
    chip.flags |= ALT1;
    chip.run_instruction(0x96, &mut memory);
    assert_eq!(chip.r[0], 0, "DIV2 special case for -1");
    chip.r[3] = 0x0080;
    chip.flags = B;
    chip.dest = 2;
    chip.run_instruction(0xb3, &mut memory);
    assert_eq!(chip.r[2], 0x0080);
    assert_eq!(chip.flags & (V | S), V, "MOVES V comes from bit 7");
    chip.r[7] = 0x80ab;
    chip.r[8] = 0xc012;
    chip.run_instruction(0x70, &mut memory);
    assert_eq!(chip.r[0], 0x80c0);
    assert_eq!(chip.flags & (V | S | C | Z), V | S | C | Z);
    chip.r[7] = 0;
    chip.r[8] = 0;
    chip.run_instruction(0x70, &mut memory);
    assert_eq!(chip.flags & Z, 0, "MERGE Z is deliberately inverted");
}

#[test]
fn signed_unsigned_and_long_multiplication_preserve_low_high_and_carry() {
    let mut chip = Gsu::new(false);
    let mut ram = vec![0; 0x20000];
    let mut memory = Memory {
        rom: &[0; 0x8000],
        ram: &mut ram,
    };
    for (a, b, signed, unsigned) in [
        (0x80, 2, 0xff00, 256),
        (0xff, 0xff, 1, 65025),
        (127, 127, 16129, 16129),
        (0, 255, 0, 0),
    ] {
        for (flags, expected) in [(0, signed), (ALT1, unsigned)] {
            chip.r[0] = a;
            chip.r[1] = b;
            chip.flags = flags;
            chip.run_instruction(0x81, &mut memory);
            assert_eq!(chip.r[0], expected);
        }
    }
    chip.r[0] = 0x8001;
    chip.r[6] = 0xfffe;
    chip.flags = ALT1;
    chip.run_instruction(0x9f, &mut memory);
    assert_eq!((chip.r[0], chip.r[4]), (0, 0xfffe));
    assert_eq!(chip.flags & C, C);
}

#[test]
fn pipeline_executes_delay_slot_and_takes_multibyte_operands_from_target() {
    let chip = run(&[0xa0, 9, 0x3e, 5, 4, 0x51, 0, 0, 0, 0xf3, 0xef, 0xbe, 0]);
    assert_eq!(chip.r[0], 10, "ALT2 survives BRA and applies to delay slot");
    assert_eq!(chip.r[3], 0xbeef);
    assert!(chip.irq());
    let mut program = vec![1; 32];
    program[..7].copy_from_slice(&[0xf8, 0x10, 0x80, 0x98, 0xf0, 0xaa, 0xbb]);
    program[16..19].copy_from_slice(&[0x34, 0x12, 0]);
    let chip = run(&program);
    assert_eq!(
        chip.r[0], 0x1234,
        "IWT delay slot reads operands at jump destination"
    );
    assert_eq!(
        chip.r[15], 0x8014,
        "STOP leaves PC two bytes past its opcode"
    );
    let mut chip = Gsu::new(false);
    chip.r[12] = 3;
    chip.r[13] = 0x8000;
    chip.r[15] = 0x8000;
    chip.flags = GO;
    chip.scmr = 0x18;
    let mut rom = vec![1; 0x8000];
    rom[..4].copy_from_slice(&[0xd1, 0x3c, 1, 0]);
    chip.run_until(1000, &rom, &mut vec![0; 0x8000]);
    assert_eq!((chip.r[1], chip.r[12]), (3, 0));
}

#[test]
fn odd_words_use_xor_one_and_ram_buffer_finishes_after_stop() {
    let mut chip = Gsu::new(false);
    chip.scmr = 0x18;
    let mut ram = vec![0; 0x20000];
    let mut memory = Memory {
        rom: &[0; 0x8000],
        ram: &mut ram,
    };
    chip.write_word(0x1001, 0xabcd, &mut memory);
    assert_eq!(memory.ram[0x1001], 0xcd);
    assert_eq!(memory.ram[0x1000], 0);
    chip.tick(4, &mut memory);
    assert_eq!(memory.ram[0x1000], 0);
    chip.tick(2, &mut memory);
    assert_eq!(memory.ram[0x1000], 0xab);
    assert_eq!(chip.read_word(0x1001, &mut memory), 0xabcd);
    chip.ramaddr = 0xffff;
    chip.r[0] = 0x1234;
    chip.run_instruction(0x90, &mut memory);
    chip.tick(6, &mut memory);
    assert_eq!((memory.ram[0xffff], memory.ram[0xfffe]), (0x34, 0x12));
}

#[test]
fn mirrored_word_accesses_match_the_byte_buffers_on_all_boards() {
    for len in [0x8000, 0x10000, 0x20000] {
        for (bank, address) in [(0, 0x7ffeu16), (0, 0xffff), (1, 0), (1, 0xffff)] {
            let mut ram = vec![0x5a; len];
            let mut bytes = ram.clone();
            let mut word = Gsu::new(false);
            word.scmr = 0x18;
            word.rambr = bank;
            word.rombr = 0x70 + bank;
            word.r[14] = address;
            word.start_rom();
            let mut byte = word.clone();
            let mut a = Memory { rom: &[], ram: &mut ram };
            let mut b = Memory { rom: &[], ram: &mut bytes };
            word.write_word(address, 0xabcd, &mut a);
            byte.write_ram(address, 0xcd, &mut b);
            byte.write_ram(address ^ 1, 0xab, &mut b);
            // ROM data read from the same address finishes before the store.
            assert_eq!(word.rom_data, 0x5a);
            let i = (usize::from(bank) * 65536 + usize::from(address)) % len;
            assert_eq!((a.ram[i], a.ram[i ^ 1]), (0xcd, 0x5a));
            assert_eq!(word.read_word(address, &mut a), 0xabcd);
            assert_eq!(byte.read_ram(address, &mut b), 0xcd);
            assert_eq!(byte.read_ram(address ^ 1, &mut b), 0xab);
            assert_eq!(word.left, byte.left);
            assert!(ram == bytes);
        }
    }
}

#[test]
fn code_cache_fill_rotation_and_ownership_waits_are_observable() {
    let mut chip = Gsu::new(false);
    let mut rom = vec![0; 0x8000];
    rom[..16].fill(0xd0); // INC R0
    let mut ram = vec![0; 0x8000];
    chip.write(0x301e, 0, &mut ram);
    chip.write(0x301f, 0x80, &mut ram);
    chip.run_until(100, &rom, &mut ram);
    assert_eq!(chip.r[15], 0x8000, "ROM owner blocks opcode fetch");
    chip.write(0x303a, 0x18, &mut ram);
    chip.run_until(106, &rom, &mut ram); // initial NOP prefetch, uncached
    assert_eq!(chip.pipeline, 0xd0);
    assert_eq!(chip.clocks, 106);
    chip.cbr = 0x8000;
    chip.run_until(107, &rom, &mut ram);
    assert_eq!(chip.clocks, 202, "first cached line costs 16 memory reads");
    assert_eq!(chip.r[0], 1);
    chip.run_until(203, &rom, &mut ram);
    assert_eq!(chip.clocks, 204, "cached byte costs two master clocks");
    chip.write(0x303a, 0, &mut ram);
    chip.run_until(206, &rom, &mut ram);
    assert_eq!(chip.r[0], 3, "valid cache runs without cartridge buses");
    chip.cbr = 16;
    chip.write(0x310f, 0x5a, &mut ram);
    assert_eq!(chip.cache[31], 0x5a);
    assert!(chip.valid[1]);
    assert_eq!(chip.read(0x310f, &rom, &ram), Some(0x5a));
    chip.write(0x3030, 0, &mut ram);
    assert_eq!(chip.cbr, 0);
    assert!(!chip.valid.iter().any(|v| *v));
}

#[test]
fn cpu_reads_fixed_vectors_open_ram_and_acknowledges_only_status_high() {
    let mut chip = Gsu::new(false);
    let rom = vec![0xab; 0x8000];
    let ram = vec![0xcd; 0x8000];
    chip.flags = GO | IRQ;
    chip.scmr = 0x18;
    assert_eq!(chip.read_cpu(0xffea, &rom, &ram), Some(8));
    assert_eq!(chip.read_cpu(0xffeb, &rom, &ram), Some(1));
    assert_eq!(chip.read_cpu(0x700000, &rom, &ram), None);
    assert_eq!(chip.read(0x700000, &rom, &ram), Some(0xcd));
    assert_eq!(chip.read_cpu(0x3030, &rom, &ram), Some(GO as u8));
    assert!(chip.irq());
    assert_eq!(chip.read(0x3031, &rom, &ram), Some(0x80));
    assert!(chip.irq(), "peek has no IRQ side effect");
    assert_eq!(chip.read_cpu(0x803031, &rom, &ram), Some(0x80));
    assert!(!chip.irq());
    assert_eq!(chip.read(0x30fb, &rom, &ram), Some(4));
}

#[test]
fn pixel_buffers_preserve_partial_rows_depth_layouts_and_transparent_pixels() {
    for mode in [0, 1, 3] {
        for (height, tile) in [(0, 16), (4, 20), (32, 24), (36, 1)] {
            let mut chip = Gsu::new(false);
            chip.scmr = 0x18 | mode | height;
            chip.scbr = 1;
            let mut ram = vec![0; 0x20000];
            let mut memory = Memory {
                rom: &[0; 0x8000],
                ram: &mut ram,
            };
            for x in 8..16 {
                chip.color = if x & 1 == 0 { 1 } else { 2 };
                chip.plot(x, 0, &mut memory);
            }
            assert!(
                memory.ram.iter().all(|&v| v == 0),
                "full row waits in second pixel cache"
            );
            assert_eq!(chip.rpix(8, 0, &mut memory), 1);
            let base = 1024 + tile * chip.bpp() * 8;
            assert_eq!(&memory.ram[base..base + 2], &[0xaa, 0x55]);
            chip.color = 0;
            chip.plot(8, 0, &mut memory);
            assert_eq!(chip.rpix(8, 0, &mut memory), 1, "zero is transparent");
            chip.por = 1;
            chip.plot(8, 0, &mut memory);
            assert_eq!(chip.rpix(8, 0, &mut memory), 0);
            assert_eq!(&memory.ram[base..base + 2], &[0x2a, 0x55]);
        }
    }
    let mut chip = Gsu::new(false);
    chip.scmr = 0x19;
    chip.por = 2;
    chip.color = 0x21;
    let mut ram = vec![0; 0x8000];
    let mut memory = Memory {
        rom: &[0; 0x8000],
        ram: &mut ram,
    };
    for x in 0..8 {
        chip.plot(x, 0, &mut memory);
    }
    assert_eq!(chip.rpix(1, 0, &mut memory), 2);
    assert_eq!(&memory.ram[..2], &[0xaa, 0x55]);
    chip.color = 0xa5;
    chip.por = 4;
    assert_eq!(chip.convert_color(0x31), 0xa3);
    chip.por = 8;
    assert_eq!(chip.convert_color(0x31), 0xa1);
}

#[test]
fn snapshot_keeps_pending_rom_ram_and_partially_drawn_pixels() {
    let mut chip = Gsu::new(false);
    let mut rom = vec![0; 0x10000];
    rom[0x9234] = 0xb7;
    let mut ram = vec![0; 0x20000];
    chip.scmr = 0x19;
    chip.rombr = 1;
    chip.r[14] = 0x1234;
    chip.start_rom();
    let mut memory = Memory {
        rom: &rom,
        ram: &mut ram,
    };
    chip.write_ram(0x5678, 0x9a, &mut memory);
    chip.color = 3;
    for x in 0..3 {
        chip.plot(x, 0, &mut memory);
    }
    chip.tick(2, &mut memory);
    let mut bytes = Vec::new();
    chip.save(&mut bytes);
    let mut restored = Gsu::new(false);
    restored.load(&mut bytes.as_slice()).unwrap();
    assert!(restored.valid_state());
    let mut other = memory.ram.to_vec();
    chip.tick(4, &mut memory);
    let _ = chip.rpix(0, 0, &mut memory);
    let mut memory2 = Memory {
        rom: &rom,
        ram: &mut other,
    };
    restored.tick(4, &mut memory2);
    let _ = restored.rpix(0, 0, &mut memory2);
    let mut a = Vec::new();
    let mut b = Vec::new();
    chip.save(&mut a);
    restored.save(&mut b);
    assert_eq!(a, b);
    assert_eq!(memory.ram, memory2.ram);
    assert_eq!(chip.rom_data, 0xb7);
    assert_eq!(memory.ram[0x5678], 0x9a);
    assert_eq!(chip.flags & ROM_BUSY, 0);
}

#[test]
fn rom_buffer_modes_bank_switch_and_short_long_ram_transfers() {
    let program = [
        0xfe, 0x34, 0x92, 0x11, 0xef, // IWT R14; TO R1; GETB
        0xf0, 0x34, 0x12, 0x12, 0x3d, 0xef, // GETBH -> R2
        0xf0, 0x34, 0x12, 0x13, 0x3e, 0xef, // GETBL -> R3
        0x14, 0x3f, 0xef, // GETBS -> R4
        0xa0, 1, 0x3f, 0xdf, 0xfe, 0x34, 0x92, 0x15, 0xef, // ROMB 1, GETB -> R5
        0xa0, 1, 0x3e, 0xdf, // RAMB 1
        0xf0, 0xef, 0xbe, 0xf8, 1, 0x10, 0x38, // STW (R8), R0
        0x3e, 0xa0, 0x7f, // SMS ($fe), R0
        0x3d, 0xa6, 0x7f, // LMS R6, ($fe)
        0x3d, 0xf7, 1, 0x10, // LM R7, ($1001)
        0x3e, 0xf6, 3, 0x10, 0, // SM ($1003), R6; STOP
    ];
    let mut rom = vec![1; 0x10000];
    rom[..program.len()].copy_from_slice(&program);
    rom[0x1234] = 0xa5;
    rom[0x9234] = 0x7e;
    let mut ram = vec![0; 0x20000];
    let mut chip = Gsu::new(false);
    chip.r[15] = 0x8000;
    chip.scmr = 0x18;
    chip.flags = GO;
    chip.run_until(10000, &rom, &mut ram);
    assert_eq!(
        &chip.r[1..8],
        &[0xa5, 0xa534, 0x12a5, 0xffa5, 0x7e, 0xbeef, 0xbeef]
    );
    assert_eq!(chip.rambr, 1);
    assert_eq!(&ram[0x11000..0x11004], &[0xbe, 0xef, 0xbe, 0xef]);
    assert_eq!(&ram[0x100fe..0x10100], &[0xef, 0xbe]);
    assert!(ram[..0x10000].iter().all(|&v| v == 0));
}

#[test]
fn long_jump_changes_bank_and_cache_base_and_stop_can_mask_irq() {
    let mut rom = vec![1; 0x8000];
    rom[..9].copy_from_slice(&[0xf8, 0x70, 0, 0xf0, 0, 1, 0x3d, 0x98, 1]);
    let mut ram = vec![1; 0x20000];
    ram[0x100..0x103].copy_from_slice(&[0xa1, 42, 0]);
    let mut chip = Gsu::new(false);
    chip.r[15] = 0x8000;
    chip.flags = GO;
    chip.scmr = 0x18;
    chip.cfgr = 0x80;
    chip.run_until(10000, &rom, &mut ram);
    assert_eq!(chip.r[1], 42);
    assert_eq!((chip.pbr, chip.cbr, chip.r[15]), (0x70, 0x100, 0x104));
    assert_eq!(chip.flags & (GO | IRQ), 0);
}

#[test]
fn page_reads_match_decoding_each_read_on_both_boards_running_or_not() {
    for (legacy, rom_bytes, ram_bytes) in [(false, 0x200000, 0x10000), (false, 0x180000, 0x8000), (true, 0x100000, 0x8000)] {
        let rom: Vec<u8> = (0..rom_bytes).map(|i: usize| (i ^ i >> 8 ^ i >> 16) as u8).collect();
        let ram: Vec<u8> = (0..ram_bytes).map(|i: usize| (i * 7 ^ i >> 8) as u8).collect();
        let mut paged = Gsu::new(legacy);
        paged.map_pages(rom_bytes);
        for (flags, scmr) in [(0, 0), (GO, 0), (GO, 0x08), (GO, 0x10), (GO, 0x18), (0, 0x18)] {
            paged.flags = flags;
            paged.scmr = scmr;
            let mut decoded = paged.clone();
            decoded.pages.fill(DECODED);
            for page in 0..2048u32 {
                for offset in [0, 1, 0x0f, 0x1a, 0xfff, 0x1fff] {
                    let addr = page << 13 | offset;
                    assert_eq!(
                        paged.read_cpu(addr, &rom, &ram),
                        decoded.read_cpu(addr, &rom, &ram),
                        "legacy {legacy}, ROM {rom_bytes:x}, flags {flags:x}, SCMR {scmr:x}, {addr:06x}"
                    );
                }
            }
        }
    }
}
