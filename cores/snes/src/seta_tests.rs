use super::*;

fn send(ram: &mut [u8], cmd: u8, inputs: &[u16]) {
    let mut chip = Seta::new(false, false, None).unwrap();
    for (i, &v) in inputs.iter().enumerate() {
        store(ram, 2 * i, v);
    }
    chip.write(0x680020, cmd, ram, 100);
    assert_eq!(chip.read(0xef7020, ram), Some(cmd));
    chip.write(0xe91021, 0x80, ram, 120);
    assert_eq!(word(ram, 0x20), 0);
}

#[test]
fn st010_angles_distances_and_products() {
    let mut ram = [0; 4096];
    for (x, y, a, b, q, heading) in [
        (3, 4, 3, 4, 0, 0x9a00),
        (-3, 4, 4, 3, 0xc000, 0x6600),
        (50, -10, 5, 25, 0x4000, 0xc800),
        (-1, -2, 1, 2, 0x8000, 0x1300),
        (0, -33, 0, 16, 0x4000, 0),
        (1, 1000, 1, 31, 0, 0x8100),
    ] {
        send(&mut ram, 1, &[x as u16, y as u16]);
        assert_eq!([0, 2, 4, 6, 16].map(|i| word(&ram, i)), [a, b, q, y as u16, heading]);
    }
    send(&mut ram, 3, &[3, 4, 0x4000]);
    assert_eq!([16, 18, 20, 22].map(|i| word(&ram, i)), [0x8000, 1, 0, 2]);
    send(&mut ram, 4, &[1000, 1000]);
    assert_eq!(word(&ram, 16), 1358);
    send(&mut ram, 4, &[0x8000, 0x7fff]);
    assert_eq!(word(&ram, 16), 0xb7fc);
    send(&mut ram, 6, &[0x8000, 0x8000]);
    assert_eq!([16, 18].map(|i| word(&ram, i)), [0, 0x8000]);
    send(&mut ram, 6, &[0xffff, 3]);
    assert_eq!([16, 18].map(|i| word(&ram, i)), [0xfffa, 0xffff]);
}

#[test]
fn st010_raster_and_rotation_round_each_product() {
    let mut ram = [0; 4096];
    send(&mut ram, 7, &[0x20ab]);
    assert_eq!(word(&ram, 0), 0x20);
    assert_eq!([0xf0, 0xf2, 0xf4].map(|i| word(&ram, i)), [633, 569, 516]);
    for i in (0..352).step_by(2) {
        let v = word(&ram, 0xf0 + i);
        assert_eq!(word(&ram, 0x250 + i), v);
        assert_eq!(word(&ram, 0x3b0 + i), !v);
        assert_eq!(word(&ram, 0x510 + i), v);
    }
    send(&mut ram, 8, &[3, 4, 0x4000]);
    assert_eq!([16, 18].map(|i| word(&ram, i)), [3, 0xfffe]);
}

#[test]
fn st010_drivers_keep_ids_and_advance_to_the_next_gate() {
    let mut ram = [0; 4096];
    store(&mut ram, 0x24, 4);
    for (i, score) in [7, 0xffff, 7, 4].into_iter().enumerate() {
        store(&mut ram, 0x40 + i * 2, score);
        store(&mut ram, 0x80 + i * 2, i as u16);
    }
    send(&mut ram, 2, &[]);
    assert_eq!([0x40, 0x42, 0x44, 0x46].map(|i| word(&ram, i)), [0xffff, 7, 7, 4]);
    assert_eq!([0x80, 0x82, 0x84, 0x86].map(|i| word(&ram, i)), [1, 0, 2, 3]);

    for (i, value) in [64, 128, 0, 63, 0, 126, 0, 0, 0, 0, 0x1000, 64, 0x2000, 1, 0, 0xf164, 0xa234]
        .into_iter().enumerate()
    {
        store(&mut ram, 0xc0 + i * 2, value);
    }
    send(&mut ram, 5, &[]);
    assert_eq!(
        std::array::from_fn::<_, 15, _>(|i| word(&ram, 0xc0 + i * 2)),
        [0xf164, 0x234, 0x558, 63, 0xb836, 125, 0xfd80, 0x9300, 1, 2, 0x930, 64, 0x2000, 0xffff, 8]
    );
}

// Hand-assembled 96050 program: call across the 8K boundary and jump
// within that half, copy the last data ROM word to the last RAM word,
// return, then jump via SO to an 8-bit echo loop.
fn image(be: bool) -> Vec<u8> {
    let mut rom = vec![0; 52 * 1024];
    let ld = |dst: u32, value: u32| 0xc00000u32 | value << 6 | dst;
    let branch = |branch: u32, addr: u32| 0x800000u32 | branch << 13 | (addr & 0x7ff) << 2 | (addr >> 11 & 3);
    for (addr, op) in [
        (0, branch(0xbe, 0)),
        (1, branch(0x141, 0x2800)),
        (0x2800, branch(0x80, 0x3800)),
        (0x3800, ld(4, 0x7ff)),
        (0x3801, ld(5, 0x7ff)),
        (0x3802, 0x40006f), // MOV ROM[RP], RAM[DP] + RT
        (2, ld(9, 0x1b00)),
        (3, branch(0, 0)),
        (0x1b00, ld(7, 0x400)),
        (0x1b01, 0x0000f6), // MOV RAM[DP], DR
        (0x1b02, branch(0xbe, 0x1b02)),
        (0x1b03, 0x000086), // MOV DR, DR
        (0x1b04, branch(0x100, 0x1b02)),
    ] {
        let mut bytes = op.to_le_bytes();
        if be {
            bytes[..3].reverse();
        }
        rom[3 * addr..3 * addr + 3].copy_from_slice(&bytes[..3]);
    }
    rom[53246..].copy_from_slice(if be { &[0x12, 0xab] } else { &[0xab, 0x12] });
    rom
}

#[test]
fn firmware_banks_ports_direct_ram_and_resume() {
    for st011 in [true, false] {
        let firmware = image(st011);
        let fresh = || Seta::new(st011, false, Some(&firmware)).unwrap();
        let mut chip = fresh();
        let mut ram = [0; 4096];
        assert_eq!(chip.read(0x604000, &ram), None);
        assert_eq!(chip.read(0x688000, &ram), None);
        assert_eq!(chip.read_cpu(0x680fff, &mut ram, 100), Some(0x12));
        assert_eq!(chip.read(0xef7ffe, &ram), Some(0xab));
        assert_eq!(chip.read(0x600000, &ram), Some(0xab));
        assert_eq!(chip.read(0xe73fff, &ram), Some(0x84));
        let mut saved = Vec::new();
        chip.save(&mut saved);
        let mut copy = fresh();
        copy.load(&mut saved.as_slice()).unwrap();
        assert!(copy.valid_state());
        copy.write(0xe00000, 0x56, &mut ram, 200);
        assert_eq!(copy.read(0x600001, &ram), Some(4));
        assert_eq!(copy.read_cpu(0x600000, &mut ram, 300), Some(0x56));
        assert_eq!(copy.read(0x600001, &ram), Some(4));
        let mut hle = Seta::new(false, false, None).unwrap();
        assert_eq!(hle.load(&mut saved.as_slice()), Err(BadState));
    }
}

#[test]
fn only_shogi_needs_a_dump() {
    assert!(matches!(Seta::new(true, false, None), Err(Error::MissingFirmware("st011"))));
    assert!(matches!(Seta::new(false, false, Some(&[0; 8192])), Err(Error::BadFirmware)));
}
