use super::*;
use cpu::Bus;
use savestate::State;

fn view<'a>(chip: &'a mut Sa1, rom: &'a [u8], ram: &'a mut [u8]) -> View<'a> {
    View {
        bus: &mut chip.bus,
        rom,
        ram,
    }
}
fn host(chip: &mut Sa1, ram: &mut [u8], addr: u32, value: u8) {
    chip.write(addr, value, &[0; 0x8000], ram);
}

#[test]
fn mmc_banks_native_vectors_and_side_effect_free_peeks() {
    let mut rom = vec![0; 0x800000];
    for (i, megabyte) in rom.chunks_mut(0x100000).enumerate() {
        megabyte.fill(i as u8);
    }
    let mut chip = Sa1::new(false);
    let mut ram = vec![0; 0x8000];
    for (address, expected) in [
        (0x008000, 0),
        (0x208000, 1),
        (0x808000, 2),
        (0xa08000, 3),
        (0xc00000, 0),
        (0xf00000, 3),
    ] {
        assert_eq!(chip.read(address, &rom, &ram), Some(expected));
    }
    chip.write(0x2220, 7, &rom, &mut ram);
    assert_eq!(chip.read(0xc00000, &rom, &ram), Some(7));
    assert_eq!(chip.read(0x008000, &rom, &ram), Some(0));
    chip.write(0x802220, 0x86, &rom, &mut ram);
    assert_eq!(chip.read(0x008000, &rom, &ram), Some(6));
    assert_eq!(chip.read(0xc00000, &rom, &ram), Some(6));
    assert_eq!(chip.read(0x408000, &rom, &ram), Some(0)); // BW-RAM, never ROM
    let mut v = view(&mut chip, &rom, &mut ram);
    for (reg, value) in [
        (9, 0x50),
        (0x0c, 0x34),
        (0x0d, 0x12),
        (0x0e, 0x78),
        (0x0f, 0x56),
    ] {
        v.io_write(reg, value, false);
    }
    assert_eq!(chip.read(0xffea, &rom, &ram), Some(0x34));
    assert_eq!(chip.read(0xffef, &rom, &ram), Some(0x56));
    assert_eq!(chip.read(0x80ffea, &rom, &ram), Some(2)); // only bank 00 vectors
    assert_eq!(chip.read(0xfffa, &rom, &ram), Some(6)); // E-mode vector stays ROM
    assert_eq!(view(&mut chip, &rom, &mut ram).read(0xffea), 6); // SA-1 data read stays ROM
}

#[test]
fn shared_ram_protection_windows_and_bitmap_read_modify_write() {
    let mut chip = Sa1::new(false);
    let mut ram = vec![0; 0x40000];
    host(&mut chip, &mut ram, 0x3000, 0xaa);
    assert_eq!(chip.bus.iram[0], 0);
    host(&mut chip, &mut ram, 0x2229, 2);
    host(&mut chip, &mut ram, 0x803100, 0xaa);
    assert_eq!(chip.bus.iram[256], 0xaa);
    let rom = [0; 0x8000];
    let mut v = view(&mut chip, &rom, &mut ram);
    v.write(0x100, 0xbb);
    assert_eq!(v.bus.iram[256], 0xaa, "SA-1 has separate IRAM protection");
    v.io_write(0x2a, 1, false);
    v.write(0, 0xcc);
    assert_eq!(v.read(0x3000), 0xcc);
    v.io_write(0x28, 2, true); // first 1 KiB protected
    v.write(0x400100, 1);
    v.write(0x400400, 2);
    assert_eq!(v.ram[0x100], 0);
    assert_eq!(v.ram[0x400], 2);
    v.io_write(0x26, 0x80, true);
    v.write(0x400100, 3); // either enable lifts protection for both CPUs
    assert_eq!(v.ram[0x100], 3);
    v.io_write(0x25, 3, false);
    v.write(0x6000, 0x5a);
    assert_eq!(v.ram[0x6000], 0x5a);
    v.io_write(0x26, 0, true);
    v.write(0x600000, 9);
    v.write(0x600001, 6);
    assert_eq!(v.ram[0], 0x69, "bitmap bypasses linear write protection");
    v.io_write(0x3f, 0x80, false);
    for (i, pixel) in [3, 2, 1, 0].into_iter().enumerate() {
        v.write(0x600004 + i as u32, pixel);
        assert_eq!(v.read(0x600004 + i as u32), pixel);
    }
    assert_eq!(v.ram[1], 0x1b);
    v.io_write(0x25, 0x80, false);
    assert_eq!(v.read(0x6004), 3, "bitmap window uses pixel addresses");
    host(&mut chip, &mut ram, 0x2224, 3);
    assert_eq!(chip.read(0x6000, &rom, &ram), Some(0x5a));
}

#[test]
fn second_cpu_reset_wait_irq_vectors_and_host_ack_are_independent() {
    let mut rom = vec![0xea; 0x8000];
    // Enable IRAM writes, native mode, CLI; WAI; BRA WAI.
    rom[..14].copy_from_slice(&[
        0xa9, 0xff, 0x8d, 0x2a, 0x22, 0x18, 0xfb, 0x58, 0xcb, 0x80, 0xfd, 0xea, 0xea, 0xea,
    ]);
    // INC $00; acknowledge IRQ, signal S-CPU, return.
    rom[0x100..0x10e].copy_from_slice(&[
        0xe6, 0, 0xa9, 0x80, 0x8d, 0x0b, 0x22, 0x8d, 9, 0x22, 0x40, 0xea, 0xea, 0xea,
    ]);
    let mut chip = Sa1::new(false);
    let mut ram = vec![0; 0x8000];
    chip.run_until(100, &rom, &mut ram);
    assert_eq!(chip.cpu.r.pc, 0);
    for (addr, value) in [
        (0x2203, 0),
        (0x2204, 0x80),
        (0x2207, 0),
        (0x2208, 0x81),
        (0x2201, 0x80),
        (0x2200, 0),
    ] {
        chip.write(addr, value, &rom, &mut ram);
    }
    chip.run_until(300, &rom, &mut ram);
    assert!(chip.cpu.waiting);
    chip.write(0x2200, 0x80, &rom, &mut ram);
    chip.run_until(600, &rom, &mut ram);
    assert_eq!(chip.bus.iram[0], 1);
    assert!(chip.cpu.waiting);
    assert!(chip.irq());
    assert_eq!(chip.read(0x2300, &rom, &ram), Some(0x80));
    chip.write(0x2202, 0x80, &rom, &mut ram);
    assert!(!chip.irq());
    assert_eq!(chip.bus.flags & 0x80, 0);
    chip.write(0x2200, 0x40, &rom, &mut ram);
    let pc = chip.cpu.r.pc;
    chip.run_until(1000, &rom, &mut ram);
    assert_eq!(chip.cpu.r.pc, pc);
    // A reset clears STP/WAI and E/native state, retaining shared IRAM.
    chip.write(0x2200, 0x20, &rom, &mut ram);
    chip.write(0x2200, 0, &rom, &mut ram);
    assert!(chip.cpu.r.e);
    assert_eq!(chip.cpu.r.pc, 0x8000);
    assert_eq!(chip.bus.iram[0], 1);
}

#[test]
fn arithmetic_latency_signed_products_euclidean_division_and_40_bit_sum() {
    let mut chip = Sa1::new(false);
    let mut ram = vec![0; 0x8000];
    let mut v = view(&mut chip, &[0; 0x8000], &mut ram);
    for (mode, a, b, expected) in [
        (0, -7i16, 9u16, 0xffffffc1u64),
        (1, -7, 3, 0x0002fffd),
        (1, -32768, 65535, 0x7fffffff),
        (1, 17, 0, 0),
        (0, -32768, 32768, 0x40000000),
    ] {
        v.io_write(0x50, mode, false);
        v.bus.set_word(0x51, a as u16);
        v.io_write(0x53, b as u8, false);
        v.io_write(0x54, (b >> 8) as u8, false);
        let previous = v.bus.result;
        v.bus.tick(8);
        assert_eq!(v.bus.result, previous);
        v.bus.tick(2);
        assert_eq!(v.bus.result, expected);
        assert_eq!(v.bus.word(0x53), 0);
        assert_eq!(v.bus.word(0x51), if mode == 1 { 0 } else { a as u16 });
    }
    v.io_write(0x50, 2, false);
    for (a, b) in [(1000, 1000), (2000, 1000), (1000, -500i16)] {
        v.bus.set_word(0x51, a);
        v.io_write(0x53, b as u8, false);
        v.io_write(0x54, (b as u16 >> 8) as u8, false);
        v.bus.tick(12);
    }
    assert_eq!(v.bus.result, 2_500_000);
    v.bus.result = (1 << 40) - 1;
    v.bus.set_word(0x51, 1);
    v.io_write(0x53, 1, false);
    v.io_write(0x54, 0, false);
    v.bus.tick(12);
    assert_eq!(v.bus.result, 0);
    assert_eq!(v.io_read(0x230b), 0x80);
}

#[test]
fn timer_latches_hv_and_linear_wrap_and_rearms_irq() {
    let mut chip = Sa1::new(false);
    let mut ram = [];
    let mut v = view(&mut chip, &[0; 0x8000], &mut ram);
    v.io_write(0x0a, 0x40, false);
    v.io_write(0x12, 3, false);
    v.io_write(0x10, 1, false);
    v.bus.tick(10);
    assert_eq!(v.bus.flags, 0);
    v.bus.tick(2);
    assert_eq!(v.bus.flags, 0x40);
    assert_eq!(v.io_read(0x2302), 3);
    v.io_write(0x0b, 0x40, false);
    v.bus.tick(1364);
    assert_eq!(v.bus.flags, 0x40);
    assert_eq!(v.io_read(0x2304), 0, "counter read is latched");
    assert_eq!(v.io_read(0x2302), 3);
    assert_eq!(v.io_read(0x2304), 1);
    v.io_write(0x11, 0, false);
    v.io_write(0x10, 0x80, false);
    v.bus.tick(2048 * 512 - 2);
    assert_eq!((v.bus.h, v.bus.v), (2046, 511));
    v.bus.tick(2);
    assert_eq!((v.bus.h, v.bus.v), (0, 0));
}

#[test]
fn bit_reader_manual_auto_width_zero_and_byte_boundary() {
    let mut chip = Sa1::new(false);
    let mut rom = vec![0; 0x8000];
    rom[..4].copy_from_slice(&[0x67, 0x45, 0x23, 0x01]);
    let mut ram = [];
    let mut v = view(&mut chip, &rom, &mut ram);
    for (reg, value) in [(0x59, 0), (0x5a, 0x80), (0x5b, 0)] {
        v.io_write(reg, value, false);
    }
    v.io_write(0x58, 4, false); // manually skip 4 bits
    assert_eq!(v.io_read(0x230c), 0x56);
    assert_eq!(v.io_read(0x230d), 0x34);
    assert_eq!(v.bus.bit, 4);
    v.io_write(0x58, 0x84, false);
    assert_eq!(v.io_read(0x230c), 0x56);
    assert_eq!(v.io_read(0x230d), 0x34);
    assert_eq!(v.bus.long(0x59), 0x8001);
    assert_eq!(v.bus.bit, 0);
    assert_eq!(v.io_read(0x230c), 0x45);
    v.io_write(0x58, 0x80, false); // zero means 16 bits
    assert_eq!(v.io_read(0x230d), 0x23);
    assert_eq!(v.bus.long(0x59), 0x8003);
    v.io_write(0x5b, 0, false);
    assert_eq!(v.bus.bit, 0);
}

#[test]
fn hardware_interrupt_uses_register_vector_but_brk_reads_rom() {
    let mut chip = Sa1::new(false);
    let mut ram = [];
    let mut rom = vec![0; 0x8000];
    rom[0x7ffe..].copy_from_slice(&[0x34, 0x12]);
    chip.bus.set_word(5, 0x8345);
    chip.bus.set_word(7, 0xabcd);
    chip.bus.regs[0x2a] = 0xff;
    let mut v = View {
        bus: &mut chip.bus,
        rom: &rom,
        ram: &mut ram,
    };
    chip.cpu.r.pc = 0x8000;
    chip.cpu.interrupt(&mut v, 0xffea);
    assert_eq!(chip.cpu.r.pc, 0x8345);
    assert_eq!(v.bus.clocks, 10, "no ROM vector fetch for hardware NMI");
    chip.cpu.r.pc = 0x8000;
    chip.cpu.step(&mut v); // BRK $00
    assert_eq!(chip.cpu.r.pc, 0x1234);
    assert_eq!(chip.cpu.r.pbr, 0);
    chip.bus.regs[0] = 0x10;
    let next = chip.bus.clocks + 2;
    chip.run_until(next, &rom, &mut ram);
    assert_eq!(chip.cpu.r.pc, 0x8345, "NMI ignores I");
    view(&mut chip, &rom, &mut ram).io_write(0x0b, 0x10, false);
    assert_eq!(chip.bus.flags & 0x10, 0);
    view(&mut chip, &rom, &mut ram).io_write(0x0b, 0, false);
    let next = chip.bus.clocks + 2;
    chip.run_until(next, &rom, &mut ram);
    assert_eq!(
        chip.bus.flags & 0x10,
        0x10,
        "rearming a held NMI sets its flag again"
    );
}

#[test]
fn memory_dma_is_incremental_bypasses_protection_and_resumes_in_flight() {
    let mut chip = Sa1::new(false);
    let mut rom = vec![0; 0x8000];
    rom[..8].copy_from_slice(&[3, 1, 4, 1, 5, 9, 2, 6]);
    let mut ram = vec![0; 0x8000];
    {
        let mut v = view(&mut chip, &rom, &mut ram);
        v.io_write(0x30, 0x80, false);
        v.bus.set_word(0x38, 8);
        v.bus.set_long(0x32, 0); // ROM device offset, not CPU IRAM
        v.io_write(0x35, 0xfc, false);
        v.io_write(0x36, 7, false);
    }
    chip.run_until(6, &rom, &mut ram);
    assert_eq!(chip.bus.word(0x38), 5);
    let mut state = Vec::new();
    chip.save(&mut state);
    let mut clone = Sa1::new(false);
    clone.load(&mut state.as_slice()).unwrap();
    chip.run_until(20, &rom, &mut ram);
    clone.run_until(20, &rom, &mut ram.clone());
    let mut result = Vec::new();
    let mut restored = Vec::new();
    chip.save(&mut result);
    clone.save(&mut restored);
    assert_eq!(result, restored);
    assert_eq!(&chip.bus.iram[2044..], &[3, 1, 4, 1]);
    assert_eq!(&chip.bus.iram[..4], &[5, 9, 2, 6]);
    assert_eq!(chip.bus.flags & 0x20, 0x20);
    let mut v = view(&mut chip, &rom, &mut ram);
    v.io_write(0x30, 0x86, false); // IRAM -> BW-RAM
    v.bus.set_word(0x38, 4);
    v.bus.set_long(0x32, 0);
    v.bus.set_long(0x35, 0);
    v.io_write(0x37, 0, false);
    chip.run_until(40, &rom, &mut ram);
    assert_eq!(&ram[..4], &[5, 9, 2, 6]);
}

#[test]
fn both_character_dma_modes_convert_all_depths_and_wrap_iram() {
    for (depth, pixels, planes) in [
        (2, [1, 2, 3, 0, 3, 2, 1, 0], vec![0xaa, 0x6c]),
        (1, [1, 2, 4, 8, 15, 0, 5, 10], vec![0x8a, 0x49, 0x2a, 0x19]),
        (
            0,
            [1, 2, 4, 8, 16, 32, 64, 128],
            vec![0x80, 0x40, 0x20, 0x10, 8, 4, 2, 1],
        ),
    ] {
        let mut chip = Sa1::new(false);
        let mut ram = vec![0; 0x8000];
        let rom = [0; 0x8000];
        let mut v = view(&mut chip, &rom, &mut ram);
        v.io_write(0x31, depth, false);
        v.io_write(0x30, 0xa0, false);
        v.bus.set_long(0x35, 0x7ff); // align down to double tile boundary
        let base = 2048 - planes.len() * 16;
        for row in 0..16 {
            for (x, pixel) in pixels.into_iter().enumerate() {
                v.io_write(0x40 + (row & 1) * 8 + x, pixel, false);
            }
            for (plane, expected) in planes.iter().enumerate() {
                assert_eq!(
                    v.bus.iram[View::plane_address(
                        base + row / 8 * planes.len() * 8 + (row & 7) * 2,
                        plane
                    )],
                    *expected
                );
            }
        }
        assert_eq!(v.bus.conversion_line, 0);
        // CC1 reads packed BW-RAM and returns planar tile bytes to S-CPU.
        v.bus.iram.fill(0);
        let bpp = planes.len();
        let packed = pixels
            .iter()
            .enumerate()
            .fold(0u64, |word, (x, &p)| word | (u64::from(p) << (x * bpp)));
        for row in 0..8 {
            for byte in 0..bpp {
                v.ram[row * bpp + byte] = (packed >> (byte * 8)) as u8;
            }
        }
        v.io_write(0x30, 0xb0, false);
        v.bus.set_long(0x32, 0);
        v.io_write(0x35, 0xf8, false);
        v.io_write(0x36, 7, false);
        assert!(v.bus.conversion);
        assert_eq!(v.bus.host_flags, 0x20);
        assert_eq!(v.conversion_read(0), planes[0]);
        for row in 0..8 {
            for (plane, expected) in planes.iter().enumerate() {
                assert_eq!(
                    v.bus.iram[View::plane_address(2040 + row * 2, plane)],
                    *expected
                );
            }
        }
        v.io_write(0x31, 0x80 | depth, true);
        assert!(!v.bus.conversion);
    }
}

#[test]
fn counters_advanced_by_lines_match_counting_each_step_without_a_timer() {
    let mut seed = 0x6b8f_d3a1u32;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for case in 0..20_000 {
        let mut chip = Sa1::new(case % 3 == 0);
        let bus = &mut chip.bus;
        bus.regs[0x10] = (random() as u8 & 0x80) | 0x30;
        // Counters left past a shorter line by a change of mode, too.
        bus.h = (random() % 2048) as u16 & !1;
        bus.v = (random() % 512) as u16;
        bus.clocks = u64::from(random());
        let steps = match case % 4 {
            0 => random() % 4,
            1 => random() % 1400,
            _ => random() % 300_000,
        };
        let mut reference = bus.clone();
        bus.advance(steps);
        reference.tick_timer(steps * 2);
        assert_eq!((bus.h, bus.v, bus.clocks), (reference.h, reference.v, reference.clocks), "case {case}");
    }
}

#[test]
fn page_reads_match_decoding_each_read_for_every_bank_setting_and_rom_size() {
    let mut seed = 0x1d87_e5c3u32;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for rom_bytes in [0x400000, 0x300000, 0x280000, 0x100000] {
        let rom: Vec<u8> = (0..rom_bytes).map(|i: usize| (i ^ i >> 8 ^ i >> 16) as u8).collect();
        let mut ram: Vec<u8> = (0..0x8000).map(|i: usize| (i * 7 ^ i >> 8) as u8).collect();
        for case in 0..24 {
            let mut chip = Sa1::new(false);
            chip.map_pages(&rom);
            for reg in 0x20..=0x23 {
                chip.write(0x2200 + reg, random() as u8, &rom, &mut ram);
            }
            // BMAP and the bitmap format are the SA-1's own registers.
            for (reg, value) in [(0x25, random() as u8), (0x3f, random() as u8 & 0x80)] {
                view(&mut chip, &rom, &mut ram).write(0x2200 + reg, value);
            }
            if case % 2 == 0 {
                chip.map_pages(&rom);
            }
            let mut decoded = chip.clone();
            decoded.bus.pages.fill(DECODED);
            for page in 0..2048u32 {
                for offset in [0, 1, 0x7ff, 0x1001, 0x1fff] {
                    let addr = page << 13 | offset;
                    let a = view(&mut chip, &rom, &mut ram).read(addr);
                    let b = view(&mut decoded, &rom, &mut ram).read(addr);
                    assert_eq!(a, b, "ROM {rom_bytes:x}, case {case}, {addr:06x}");
                    assert_eq!(
                        (chip.bus.clocks, chip.bus.h, chip.bus.v, chip.bus.mdr),
                        (decoded.bus.clocks, decoded.bus.h, decoded.bus.v, decoded.bus.mdr)
                    );
                }
            }
        }
    }
}
