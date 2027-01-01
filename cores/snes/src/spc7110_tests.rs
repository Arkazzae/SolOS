use super::*;
use savestate::State;

#[test]
fn arithmetic_streams() {
    // Independent black-box answers from snes-spc7110-python f8e36fb,
    // 4096 bytes expanded from an LCG in each of the three modes.
    for (seed, hashes) in [
        (
            1u32,
            [0x61846c1e1d638986, 0x438435f72811a13c, 0x804ad0feebe20a2c],
        ),
        (
            104,
            [0x4b146267cbda43ea, 0xe049e85bf39e9c5a, 0x9eb017817c592e41],
        ),
    ] {
        let mut x = seed;
        let mut bytes = vec![0; 4096];
        for byte in &mut bytes {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            *byte = (x >> 24) as u8;
        }
        let data = Data {
            bytes: &bytes,
            mask: MASK,
        };
        for (mode, expected) in hashes.into_iter().enumerate() {
            let mut s = Stream::start(mode as u8, 0, 0);
            let hash = (0..4096).fold(0xcbf29ce484222325u64, |h, _| {
                (h ^ u64::from(s.byte(data, 1))).wrapping_mul(0x100000001b3)
            });
            assert_eq!(hash, expected, "seed {seed}, mode {mode}");
        }
    }
}

fn image() -> Vec<u8> {
    let mut rom = vec![0xaa; 5 * MIB];
    for (page, base) in rom[MIB..].chunks_mut(MIB).zip([3u8, 20, 45, 79]) {
        for (i, v) in page.iter_mut().enumerate() {
            *v = base.wrapping_add(i as u8);
        }
    }
    rom
}

#[test]
fn banks_data_rom_sizes_expansion_and_ram_enable() {
    let mut rom = image();
    let mut ram = vec![0; 8192];
    let mut s = Spc7110::new();
    assert_eq!(s.read(0x00fffc, &rom, &ram), Some(0xaa));
    assert_eq!(s.read(0xc01234, &rom, &ram), Some(0xaa));
    assert_eq!(s.read(0xd00000, &rom, &ram), Some(3));
    assert_eq!(s.read(0xe00000, &rom, &ram), Some(3));
    s.write(0x804834, 2, &rom, &mut ram);
    for addr in [0x208000, 0xa08000, 0xe00000] {
        assert_eq!(s.read(addr, &rom, &ram), Some(20));
    }
    s.write(0xbf4832, 3, &rom, &mut ram);
    assert_eq!(s.read(0xe00000, &rom, &ram), Some(79));
    s.write(0x4832, 5, &rom, &mut ram);
    assert_eq!(s.read(0xe00000, &rom, &ram), Some(0));
    s.write(0x4834, 7, &rom, &mut ram);
    assert_eq!(s.read(0xe00000, &rom, &ram), Some(20));
    assert_eq!(s.read(0xd00000, &rom, &ram), Some(0xaa));
    assert_eq!(s.read(0x400000, &rom, &ram), None);
    rom.resize(7 * MIB, 0x55);
    assert_eq!(s.read(0x4fffff, &rom, &ram), Some(0x55));
    assert_eq!(s.read(0x581234, &rom, &ram), Some(0));
    assert_eq!(s.read(0x510000, &rom, &ram), None);
    s.write(0x006123, 0x12, &rom, &mut ram);
    assert_eq!(ram[0x123], 0);
    s.write(0x4830, 0x80, &rom, &mut ram);
    s.write(0xbf6123, 0xf7, &rom, &mut ram);
    assert_eq!(s.read(0x206123, &rom, &ram), Some(0xf7));
    s.write(0x4830, 0, &rom, &mut ram);
    assert_eq!(s.read(0x206123, &rom, &ram), Some(0));
    assert_eq!(ram[0x123], 0xf7);
}

#[test]
fn data_port_step_adjust_and_reload() {
    let rom = image();
    let mut s = Spc7110::new();
    for (reg, value) in [
        (0x4811, 10),
        (0x4813, 0),
        (0x4816, 0xff),
        (0x4817, 0xff),
        (0x4818, 5),
    ] {
        s.write(reg, value, &rom, &mut []);
    }
    assert_eq!(s.read(0x4810, &rom, &[]), Some(13));
    assert_eq!(s.read_cpu(0x4810, &rom, &[]), Some(13));
    assert_eq!(s.read_cpu(0x4810, &rom, &[]), Some(12));
    s.write(0x4818, 0x72, &rom, &mut []);
    s.write(0x4814, 5, &rom, &mut []);
    s.write(0x4815, 0, &rom, &mut []);
    assert_eq!(s.read_cpu(0x4810, &rom, &[]), Some(16));
    assert_eq!(s.read(0x4814, &rom, &[]), Some(6));
    assert_eq!(s.read_cpu(0x481a, &rom, &[]), Some(0));
    assert_eq!(s.read(0x4811, &rom, &[]), Some(14));
    assert_eq!(s.read_cpu(0x4810, &rom, &[]), Some(23));
}

#[test]
fn data_port_sequence_matches_reference() {
    let rom = image();
    let mut s = Spc7110::new();
    // Includes partial pointer writes, re-arming, and signed wraparound.
    let mut x = 0x5c71u32;
    let mut hash = 0xcbf29ce484222325u64;
    for _ in 0..5000 {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        let reg = 0x4810 + (x >> 16) % 11;
        if matches!(reg, 0x4810 | 0x481a) || x & 128 != 0 {
            let b = s.read_cpu(reg, &rom, &[]).unwrap_or(0);
            hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
        } else {
            s.write(reg, (x >> 24) as u8, &rom, &mut []);
        }
    }
    assert_eq!(hash, 0x648b77dea6a5d552);
}

fn resume(s: &Spc7110) -> Spc7110 {
    let mut state = vec![];
    s.save(&mut state);
    let mut copy = Spc7110::new();
    let mut input = &state[..];
    copy.load(&mut input).unwrap();
    assert!(input.is_empty() && copy.valid_state());
    copy
}

#[test]
fn signed_unsigned_products_quotients_and_delayed_results() {
    let mut s = Spc7110::new();
    let mut now = 0;
    for (signed, a, b) in [
        (true, 0xf1234567u32, 0xffffu16),
        (false, 0x80000000, 0x8000),
        (true, 0x80000000, 0xffff),
        (false, 0xffffffff, 0),
        (true, 0xf010abcd, 0),
    ] {
        s.write(0x482e, u8::from(signed), &[], &mut []);
        for (i, v) in a
            .to_le_bytes()
            .into_iter()
            .chain(b.to_le_bytes())
            .enumerate()
        {
            s.write(0x4820 + i as u32, v, &[], &mut []);
        }
        s.sync(now + 30);
        assert_eq!(s.read(0x482f, &[], &[]), Some(0x81));
        s = resume(&s);
        now += 31;
        s.sync(now);
        assert_eq!(s.read(0x482f, &[], &[]), Some(1));
        let product = if signed {
            i32::from(a as i16) * i32::from(b as i16)
        } else {
            ((a & 0xffff) * u32::from(b)) as i32
        };
        assert_eq!(s.regs[0x28..0x2c], product.to_le_bytes());
        s.write(0x4826, b as u8, &[], &mut []);
        s.write(0x4827, (b >> 8) as u8, &[], &mut []);
        s.sync(now + 40);
        assert_eq!(s.regs[0x28..0x2c], product.to_le_bytes());
        now += 41;
        s.sync(now);
        let dividend = if signed {
            i64::from(a as i32)
        } else {
            i64::from(a)
        };
        let divisor = if signed {
            i64::from(b as i16)
        } else {
            i64::from(b)
        };
        let (q, r) = if divisor == 0 {
            (0, dividend)
        } else {
            (dividend / divisor, dividend % divisor)
        };
        assert_eq!(s.regs[0x28..0x2c], (q as u32).to_le_bytes());
        assert_eq!(s.word(0x2c), r as u16);
    }
}

#[test]
fn table_seek_stride_and_state_inside_a_tile() {
    let mut rom = vec![0; MIB + 4096];
    rom[MIB + 8..MIB + 12].copy_from_slice(&[2, 0, 1, 0]);
    rom[MIB + 256..]
        .chunks_exact_mut(4)
        .for_each(|c| c.copy_from_slice(&[0xe7, 0xb3, 0x17, 5]));
    let mut s = Spc7110::new();
    for (i, v) in [(1, 4), (4, 1), (5, 2), (7, 2), (9, 2), (11, 3), (6, 0)] {
        s.write(0x4800 + i, v, &rom, &mut []);
    }
    s.sync(20);
    assert_eq!(s.read_cpu(0x480c, &rom, &[]), Some(0));
    s = resume(&s);
    s.sync(21);
    assert_eq!(s.read_cpu(0x480c, &rom, &[]), Some(0x80));
    let expected = [
        0x76, 0x42, 0xb5, 0xd1, 0x1e, 0x27, 0xa8, 0x92, 0xb3, 0x28, 0xe3, 0x9a, 0x35, 0xa1, 0x36,
        0x64, 0x68, 0x70, 0x23, 0x5d, 0x50, 0xcc, 0xc9, 0xaa, 0xa7, 0x12, 0x69, 0x45, 0x64, 0x36,
        0x31, 0xb2,
    ];
    for (i, b) in expected.into_iter().enumerate() {
        assert_eq!(s.read(0x4800, &rom, &[]), Some(b));
        assert_eq!(s.read_cpu(0x500000 + i as u32, &rom, &[]), Some(b));
        if i == 6 {
            s = resume(&s);
        }
    }
    assert_eq!(s.word(9), 2u16.wrapping_sub(32));
    let mut copy = resume(&s);
    for _ in 0..4096 {
        assert_eq!(
            s.read_cpu(0x4800, &rom, &[]),
            copy.read_cpu(0x4800, &rom, &[])
        );
    }
    s.write(0x4807, 0, &rom, &mut []);
    for _ in 0..32 {
        s.read_cpu(0x4800, &rom, &[]);
    }
    let a: Vec<_> = (0..32).map(|_| s.read_cpu(0x4800, &rom, &[])).collect();
    let b: Vec<_> = (0..32).map(|_| s.read_cpu(0x4800, &rom, &[])).collect();
    assert_eq!(a, b);
}

#[test]
fn invalid_mode_and_unreachable_stream_states() {
    let rom = image();
    let mut chip = Spc7110::new();
    chip.write(0x4804, 0, &rom, &mut []);
    // This directory entry selects the unused fourth mode.
    chip.write(0x4806, 0, &rom, &mut []);
    chip.sync(21);
    assert_eq!(chip.read_cpu(0x480c, &rom, &[]), Some(0));
    assert_eq!(chip.read_cpu(0x4800, &rom, &[]), Some(0));
    assert!(chip.valid_state());

    let mut stream = Stream::start(1, 0, 0);
    stream.byte(chip.data(&rom), 1);
    chip.stream = Some(stream.clone());
    chip.regs[12] = 128;
    assert!(chip.valid_state());
    for corrupt in [
        Stream {
            mode: 3,
            ..stream.clone()
        },
        Stream {
            cursor: 16,
            ..stream.clone()
        },
        Stream {
            bits: 8,
            ..stream.clone()
        },
        Stream {
            range: 127,
            ..stream.clone()
        },
        Stream {
            code: 128,
            range: 128,
            ..stream.clone()
        },
        Stream {
            contexts: [53; 32],
            ..stream.clone()
        },
        Stream {
            order: [0; 16],
            ..stream.clone()
        },
        Stream {
            order: [255; 16],
            ..stream
        },
    ] {
        chip.stream = Some(corrupt);
        assert!(!chip.valid_state());
    }
}

/// Boot a HiROM program and feed WRAM from the same stream three ways.
/// One CPU read, five transfers from the fixed port and the rest through
/// successive addresses in bank $50. Save in the middle of channel 1.
#[test]
fn cpu_and_two_dma_channels_share_one_tile_across_resume() {
    let mut rom = vec![0; 2 * MIB];
    rom[0xffc0..0xffd5].fill(b' ');
    rom[0xffd5..0xffd9].copy_from_slice(&[0x3a, 0xf5, 11, 3]);
    rom[0xfffc..0xfffe].copy_from_slice(&0x8000u16.to_le_bytes());
    rom[MIB + 8..MIB + 12].copy_from_slice(&[2, 0, 1, 0]);
    rom[MIB + 256..MIB + 512]
        .iter_mut()
        .enumerate()
        .for_each(|(i, b)| *b = i as u8);
    let mut p = Vec::new();
    for (a, v) in [
        (0x2181u16, 0),
        (0x2182, 0),
        (0x2183, 0),
        (0x4300, 8),
        (0x4301, 0x80),
        (0x4302, 0),
        (0x4303, 0x48),
        (0x4304, 0),
        (0x4305, 5),
        (0x4306, 0),
        (0x4310, 0),
        (0x4311, 0x80),
        (0x4312, 0),
        (0x4313, 0),
        (0x4314, 0x50),
        (0x4315, 26),
        (0x4316, 0),
        (0x4801, 8),
        (0x4804, 0),
        (0x4809, 32),
        (0x4806, 0),
    ] {
        p.extend([0xa9, v, 0x8d, a as u8, (a >> 8) as u8]);
    }
    p.extend([0xad, 0x0c, 0x48, 0x10, 0xfb]); // wait until the stream is ready
    p.extend([0xad, 0, 0x48, 0x8d, 0x80, 0x21]); // copy the first byte
    p.extend([0xa9, 3, 0x8d, 0x0b, 0x42, 0xdb]); // MDMAEN, STP
    rom[0x8000..0x8000 + p.len()].copy_from_slice(&p);
    let mut machine = crate::Snes::new(&rom).unwrap();
    machine.set_ppu_threads(0);
    for _ in 0..200 {
        machine.step();
        if machine.peek(0x4809) == 17 {
            break;
        }
    }
    assert_eq!(machine.peek(0x4809), 17);
    let mut copy = crate::Snes::new(&rom).unwrap();
    copy.set_ppu_threads(0);
    copy.load_state(&machine.save_state()).unwrap();
    for m in [&mut machine, &mut copy] {
        for _ in 0..64 {
            if m.stopped() {
                break;
            }
            m.step();
        }
        assert!(m.stopped());
        assert_eq!(m.peek(0x4809), 0);
        let tile: Vec<_> = (0..32).map(|i| m.peek(0x7e0000 + i)).collect();
        assert_eq!(
            tile,
            [
                0, 0, 0, 0, 0, 0, 0, 0x15, 0, 0xf2, 0, 0x1d, 0, 0xe2, 0, 0x19, 0, 0, 0, 0, 0, 0,
                0x3f, 0x55, 0xf2, 0x6f, 0xbf, 0x48, 0xea, 0xb7, 0xbb, 0x44
            ]
        );
    }
    assert_eq!(machine.save_state(), copy.save_state());
}
