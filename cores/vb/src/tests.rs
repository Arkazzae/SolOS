use super::*;
use retro::pad;

const HW: u32 = 0x02000000;
const SOUND: u32 = 0x01000000;
const RAM: u32 = 0x05000000;
const VIP: u32 = 0x5f800;
const W31: u32 = 0x3dbe0;

fn write_code(image: &mut [u8], offset: usize, code: &[u16]) {
    for (bytes, word) in image[offset..].chunks_exact_mut(2).zip(code) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
}

fn cartridge(code: &[u16]) -> Vec<u8> {
    let mut image = vec![0; 65536];
    write_code(&mut image, 0, code);
    write_code(&mut image, 0xfff0, &[0xabff, 0x0010]); // jr -65520
    image
}

fn machine(code: &[u16]) -> VirtualBoy {
    VirtualBoy::new(&cartridge(code)).unwrap()
}

const HALT: u16 = 0x6800;
const RETI: u16 = 0x6400;

fn op(op: u16, src: u16, dst: u16) -> u16 {
    (op << 10) | (dst << 5) | src
}

#[test]
fn rejects_empty_or_unaddressable_cartridges() {
    for len in [0, 16, 512, 1023, 1024, 32768, 65535] {
        assert!(VirtualBoy::new(&vec![0; len]).is_err());
    }
    assert!(VirtualBoy::new(&vec![0xff; 65536]).is_err());
    assert!(VirtualBoy::new(&[1; 1025]).is_err());
    let mut m = machine(&[HALT]);
    assert_eq!(m.read16(0x07ff0000), HALT);
    m.step();
    assert_eq!(m.cpu.pc, 0xffff0000);
    m.step();
    assert!(m.cpu.halted);
}

// An independently assembled diagnostic. Only the guest program touches
// the VIP, VSU, serial input and SRAM while the machine runs.
#[rustfmt::skip]
fn diagnostic() -> Vec<u8> {
    cartridge(&[
        0x7005,                         // ldsr r0, psw
        0xbc40, 6,                      // movhi 6,r0,r2
        0xa042, 0xf800,                 // movea -2048,r2,r2  (VIP)
        0xbc60, 0x0100,                 // VSU
        0xbc80, 0x0200,                 // controller
        0xbca0, 0x0600,                 // cartridge RAM
        0xb020, 0x0302, 0xd422, 0x22,   // DPCTRL
        0xb020, 40, 0xd422, 0x26,       // BRTB
        0xb020, 20, 0xd422, 0x28,       // BRTC
        0xb020, 0x0039, 0xd420, 0,      // colors 1, 2, 3 then five zeroes
        0xb020, 63, 0x40c0,             // r1=63, r6=0
        0xd023, 0,                      // store sample
        0x4464,                         // add 4,r3
        0x44c1, 0x4ccf, 0x95f6,         // repeat until r6 == 15
        0xa063, 0xffc4,                 // restore r3
        0xb020, 0xf0, 0xd023, 0x404,    // left only
        0xd023, 0x410,                  // envelope level 15
        0x4026, 0xd023, 0x40c,          // frequency high
        0xb020, 0x80, 0xd023, 0x400,    // enable
        0xb020, 0x84, 0xd024, 0x28,     // launch hardware read
        0xe0c4, 0x28, 0xb4c6, 2, 0x95f8, // wait for SCR bit 1 to clear
        0xe0c4, 0x10, 0xd0c5, 0,        // save SDLR in cartridge RAM
        0xb4c6, 4, 0x54c1,             // A, shift right by 1
        0x50c4, 0xa0c6, 20,             // 20 + 32 if A
        0xd4c2, 0x24,                   // BRTA
        0x8bd6,                         // repeat poll
    ])
}

#[test]
fn guest_drives_frame_sound_input_and_persistence() {
    let rom = diagnostic();
    let mut m = VirtualBoy::new(&rom).unwrap();
    m.run_frame([0; 4]);
    assert_eq!(m.fault(), None);
    assert_eq!(m.size(), (384, 224));
    assert_eq!(m.frame_hz(), 50.0);
    assert_eq!(m.pixels()[0], 0x5000);
    assert_eq!(m.pixels()[WIDTH], 0xa000);
    assert_eq!(m.pixels()[WIDTH * 2], 0xf800);
    assert_eq!(m.pixels()[WIDTH * 3], 0);
    assert_eq!(m.audio().len(), 1920);
    assert!(m.audio().iter().any(|&v| v > 100));
    assert!(m.audio().iter().any(|&v| v < 0));
    assert!(m.audio().chunks_exact(2).all(|s| s[1] == 0));
    m.run_frame([pad::SOUTH | pad::L1, 0, 0, 0]);
    assert_eq!(m.pixels()[0], 0xd000);
    let save = m.sram().unwrap();
    assert_eq!(save[0], 0x26);
    let mut other = VirtualBoy::new(&rom).unwrap();
    other.load_sram(&save).unwrap();
    assert!(other.load_sram(&save[..1024]).is_err());
    assert_eq!(other.read8(0x06002000), 0x26);
    let state = m.save_state();
    other.load_state(&state).unwrap();
    assert_eq!(m.pixels(), other.pixels());
    assert!(other.audio().is_empty());
    for key in [0, pad::SOUTH, pad::START, pad::EAST, 0] {
        m.run_frame([key; 4]);
        other.run_frame([key; 4]);
        assert_eq!(m.audio(), other.audio());
        assert_eq!(m.pixels(), other.pixels());
        assert!(m.save_state() == other.save_state());
    }
}

#[test]
fn invalid_state_is_rejected_atomically() {
    let mut m = machine(&[HALT]);
    m.run_frame([0; 4]);
    let original = m.save_state();
    let mut corrupt = original.clone();
    corrupt[900] ^= 1;
    let mut extra = original[..original.len() - 8].to_vec();
    extra.push(0);
    checksum(&extra).save(&mut extra);
    let mut invalid = m.clone();
    invalid.cpu.r[0] = 42;
    for data in [
        vec![],
        original[..200].to_vec(),
        corrupt,
        extra,
        invalid.save_state(),
        machine(&[HALT, 1]).save_state(),
    ] {
        assert!(m.load_state(&data).is_err());
        assert!(m.save_state() == original);
    }
}

#[test]
fn cpu_flags_signed_arithmetic_branch_call_and_return() {
    let mut m = machine(&[
        op(0x2f, 0, 1),
        0x8000,          // min
        op(0x10, 31, 2), // -1
        op(9, 2, 1),     // min / -1 overflows
        op(0x12, 0, 3),  // SETF V
        op(2, 2, 0),     // r0 - (-1), carry
        op(0x12, 1, 4),
        op(0x10, 7, 5),
        op(8, 2, 5), // -7
        op(0x10, 3, 6),
        op(9, 6, 5), // -2 remainder -1
        0xac00,
        8, // jal to add
        HALT,
        0,
        op(0x11, 1, 5),
        op(6, 31, 0),
    ]);
    m.run_frame([0; 4]);
    assert_eq!(m.fault(), None);
    assert_eq!(m.cpu.r[0], 0);
    assert_eq!(m.cpu.r[1], 0x80000000);
    assert_eq!(m.cpu.r[3..5], [1, 1]);
    assert_eq!(m.cpu.r[5], u32::MAX);
    assert_eq!(m.cpu.r[30], u32::MAX);
    assert_eq!(m.cpu.r[31], 0xffff001a);
}

#[test]
fn cpu_sign_extension_io_alignment_exchange_and_mirroring() {
    let mut m = machine(&[
        op(0x2f, 0, 1),
        0x0500,
        op(0x10, 31, 2),
        op(0x37, 1, 2),
        3,
        op(0x30, 1, 3),
        2,
        op(0x38, 1, 4),
        2,
        op(0x31, 1, 5),
        1,
        op(0x39, 1, 6),
        1,
        op(0x10, 7, 30),
        op(0x3a, 1, 2),
        0,
        op(0x3a, 1, 2),
        0,
        HALT,
    ]);
    m.run_frame([0; 4]);
    assert_eq!(m.cpu.r[3..7], [u32::MAX, 255, u32::MAX, 65535]);
    assert_eq!(m.cpu.r[2], 7);
    assert_eq!(m.read32(0x0d010001), 7);
    m.write8(0x78001, 0x12);
    m.write8(0x6000, 0x34);
    assert_eq!(m.read16(0x78000), 0x1234);
}

#[test]
fn floating_point_and_nintendo_extensions() {
    let mut m = machine(&[
        op(0x10, 7, 1),
        op(0x10, 2, 2),
        op(0x3e, 1, 3),
        2 << 10,
        op(0x3e, 2, 4),
        2 << 10,
        op(0x3e, 4, 3),
        7 << 10, // 7.0 / 2.0
        op(0x3e, 3, 5),
        3 << 10,
        op(0x3e, 3, 6),
        11 << 10,
        op(0x3e, 1, 7),
        10 << 10, // rev
        op(0x3e, 0, 1),
        8 << 10, // xb
        op(0x3e, 0, 1),
        9 << 10, // xh
        op(0x10, 31, 8),
        op(0x3e, 8, 2),
        12 << 10,
        HALT,
    ]);
    m.run_frame([0; 4]);
    assert_eq!(m.fault(), None);
    assert_eq!(m.cpu.r[3], 3.5f32.to_bits());
    assert_eq!(m.cpu.r[5..8], [4, 3, 0xe0000000]);
    assert_eq!(m.cpu.r[1], 0x07000000);
    assert_eq!(m.cpu.r[2], (-2i32) as u32);
}

#[test]
fn bit_string_copy_crosses_words_and_search_updates_offsets() {
    let mut m = machine(&[op(0x1f, 11, 0), op(0x1f, 2, 0), HALT]);
    m.cpu.r[26..31].copy_from_slice(&[30, 29, 6, RAM + 8, RAM]);
    m.write32(RAM, 0xa0000000);
    m.write32(RAM + 4, 0x26);
    m.write32(RAM + 12, 0xf0);
    m.step();
    m.step();
    assert_eq!(m.cpu.pc, 0xffff0000);
    assert_eq!(m.cpu.r[28], 4);
    m.step();
    assert_eq!(m.read32(RAM + 8), 0x40000000);
    assert_eq!(m.read32(RAM + 12), 0xfd);
    m.cpu.r[28] = 15;
    m.cpu.r[29] = 0;
    m.step();
    assert_eq!(m.cpu.r[27..31], [6, 12, 2, RAM + 4]);
}

#[test]
fn interrupts_wake_halt_and_reti_restores_pc() {
    let mut image = cartridge(&[
        op(0x1c, 5, 0), // enable maskable interrupts
        op(0x2f, 0, 1),
        0x0200,
        op(0x10, 2, 2),
        op(0x34, 1, 2),
        0x18,
        op(0x34, 1, 0),
        0x1c,
        op(0x2c, 0, 2),
        0x19,
        op(0x34, 1, 2),
        0x20,
        HALT,
        op(0x10, 7, 4),
        HALT,
    ]);
    write_code(
        &mut image,
        0xfe10,
        &[op(0x1d, 4, 3), op(0x34, 1, 0), 0x20, RETI],
    );
    let mut m = VirtualBoy::new(&image).unwrap();
    m.run_frame([0; 4]);
    assert_eq!(m.fault(), None);
    assert_eq!(m.cpu.r[3], 0xfe10);
    assert_eq!(m.cpu.r[4], 7);
    assert!(!m.hw.irq());
}

#[test]
fn illegal_and_huge_instructions_return_within_one_frame() {
    let mut invalid = machine(&[0x6c00]);
    invalid.run_frame([0; 4]);
    assert!(invalid.fault().unwrap().contains("ff90"));
    let mut m = machine(&[op(0x1f, 11, 0)]);
    m.cpu.r[28] = u32::MAX;
    m.run_frame([0; 4]);
    assert!(m.cpu.r[28] < u32::MAX && m.cpu.r[28] > 4_000_000_000);
    assert_eq!(m.audio().len(), 1920);
}

#[test]
fn serial_input_latches_buttons_busy_abort_and_software_clocks() {
    let mut m = machine(&[HALT]);
    m.hw.set_pad(pad::SOUTH | pad::R2 | pad::L2 | pad::UP | pad::LEFT | pad::SELECT);
    m.write8(HW + 0x28, 4);
    assert_eq!(m.read8(HW + 0x28) & 2, 2);
    m.write8(HW + 0x28, 1);
    assert_eq!(m.read8(HW + 0x28) & 2, 0);
    m.write8(HW + 0x28, 4);
    m.hw.set_pad(0);
    for _ in 0..128 {
        m.hw.tick(80);
    }
    assert_eq!(m.read8(HW + 0x10), 0x86);
    assert_eq!(m.read8(HW + 0x14), 0xaa);
    m.hw.set_pad(pad::START | pad::WEST | pad::NORTH | pad::R1 | pad::EAST);
    m.write8(HW + 0x28, 0x20);
    for _ in 0..16 {
        m.write8(HW + 0x28, 0x10);
        m.write8(HW + 0x28, 0);
    }
    assert_eq!(m.read8(HW + 0x10), 0x5a);
    assert_eq!(m.read8(HW + 0x14), 0x50);
}

fn world(m: &mut VirtualBoy, index: u32, words: &[u16]) {
    for (i, &word) in words.iter().enumerate() {
        m.write16(W31 - index * 32 + i as u32 * 2, word);
    }
}

fn prepare_video(m: &mut VirtualBoy) {
    m.write16(VIP + 0x22, 0x302);
    m.write16(VIP + 0x24, 20);
    m.write16(VIP + 0x26, 40);
    m.write16(VIP + 0x28, 20);
    m.write16(VIP + 0x60, 0xe4);
    m.write16(VIP + 0x68, 0x0c);
    m.write16(VIP + 0x42, 2);
    m.write16(0x78010, 9); // tile 1 row 0: colors 1, 2
    m.write16(0x20000, 1);
}

#[test]
fn vip_alternates_stereo_buffers_draws_objects_and_signals_interrupts() {
    let mut m = machine(&[HALT]);
    prepare_video(&mut m);
    world(&mut m, 0, &[0xc000, 16, 2, 8, 0, 0, 0, 7, 7]);
    world(&mut m, 1, &[0xf000]);
    world(&mut m, 2, &[0x40]);
    m.write16(VIP + 0x4e, 1);
    m.write16(0x3e008, 14); // object 1, left eye only
    m.write16(0x3e00a, 0x8000);
    m.write16(0x3e00c, 8);
    m.write16(0x3e00e, 1);
    m.write16(VIP + 2, 0x4000);
    m.run_frame([0; 4]);
    assert_eq!(m.read16(0x8000 + 14 * 64 + 2), 3);
    assert_eq!(m.read16(0x18000 + 18 * 64 + 2), 1);
    assert_eq!(m.pixels()[8 * WIDTH + 14], 0);
    assert_eq!(m.read16(VIP) & 0x601e, 0x601e);
    assert!(m.vip.irq());
    m.write16(VIP + 4, 0x4000);
    assert!(!m.vip.irq());
    m.run_frame([0; 4]);
    assert_eq!(m.pixels()[8 * WIDTH + 14], 0xf800);
    assert_eq!(m.pixels()[8 * WIDTH + 15], 0);
    assert_eq!(m.read16(0x10000 + 19 * 64 + 2), 2);
}

#[test]
fn vip_hbias_affine_overplane_and_flipped_tiles() {
    let mut m = machine(&[HALT]);
    prepare_video(&mut m);
    world(&mut m, 0, &[0xd000, 4, 0, 0, 0, 0, 0, 7, 7, 0x300]);
    m.write16(0x20600, 1);
    world(&mut m, 1, &[0xe000, 32, 0, 0, 0, 0, 0, 7, 0, 0x400]);
    m.write16(0x20806, 256); // dx=0.5
    world(&mut m, 2, &[0xc080, 64, 0, 0, 512, 0, 0, 7, 7, 0, 15]);
    m.write16(0x20000 + 30, 0x2001);
    world(&mut m, 3, &[0x40]);
    m.run_frame([0; 4]);
    let column = |x: u32| m.read16(0x8000 + x * 64) & 3;
    assert_eq!(column(4), 2);
    assert_eq!(m.read16(0x18000 + 4 * 64) & 3, 1);
    assert_eq!([column(32), column(33), column(34)], [1, 1, 2]);
    assert_eq!([column(64), column(70), column(71)], [0, 2, 1]);
}

#[test]
fn vip_overtime_and_pending_draw_survive_resume() {
    let mut m = machine(&[HALT]);
    prepare_video(&mut m);
    world(&mut m, 0, &[0xe000, 0, 0, 0, 0, 0, 0, 383, 223, 0x400]);
    world(&mut m, 1, &[0x40]);
    m.run_frame([0; 4]);
    assert_ne!(m.read16(VIP + 0x40) & 12, 0);
    let mut other = machine(&[HALT]);
    other.load_state(&m.save_state()).unwrap();
    for machine in [&mut m, &mut other] {
        machine.run_frame([0; 4]);
        assert_ne!(machine.read16(VIP) & 0x8000, 0);
        machine.run_frame([0; 4]);
        assert_eq!(machine.pixels()[0], 0x5000);
    }
    assert!(m.save_state() == other.save_state());
}

#[test]
fn vsu_noise_pan_and_stop() {
    let mut m = machine(&[HALT]);
    for (reg, value) in [
        (0x544, 15),
        (0x548, 0xff),
        (0x54c, 7),
        (0x550, 0xf0),
        (0x554, 0x40),
        (0x540, 128),
    ] {
        m.write8(SOUND + reg, value);
    }
    m.run_frame([0; 4]);
    assert!(m.audio().chunks_exact(2).all(|s| s[0] == 0));
    assert!(m.audio().chunks_exact(2).any(|s| s[1] > 2000));
    assert!(m.audio().chunks_exact(2).any(|s| s[1] < 0));
    m.write8(SOUND + 0x580, 1);
    m.run_frame([0; 4]);
    assert!(m.audio()[20..].iter().all(|&s| s <= 0));
}

#[test]
fn timer_dividers_register_mirrors_and_acknowledgement() {
    let mut m = machine(&[HALT]);
    m.write8(HW + 0x58, 3);
    m.write8(HW + 0x5c, 0);
    m.write8(HW + 0x60, 9);
    for _ in 0..25 {
        m.hw.tick(80);
    }
    assert_eq!(m.read8(HW + 0x18), 2);
    m.write8(HW + 0x20, 0x19);
    for _ in 0..10 {
        m.hw.tick(80);
    }
    assert_eq!(m.read8(HW + 0x18), 0);
    assert!(m.hw.irq());
    m.write8(HW + 0x20, 0);
    m.write8(HW + 0x20, 4);
    assert_eq!(m.read8(HW + 0x20) & 2, 0);
    assert!(!m.hw.irq());
}

#[test]
fn trap_and_duplex_exception_use_separate_return_registers() {
    let mut image = cartridge(&[op(0x1c, 5, 0), op(0x18, 25, 0), HALT]);
    write_code(&mut image, 0xffb0, &[op(0x18, 1, 0), RETI]);
    write_code(
        &mut image,
        0xffd0,
        &[op(0x1d, 4, 1), op(0x1d, 2, 2), op(0x1d, 0, 3), RETI],
    );
    let mut m = VirtualBoy::new(&image).unwrap();
    m.run_frame([0; 4]);
    assert_eq!(m.fault(), None);
    assert_eq!(m.cpu.r[1..4], [0xffa1ffb9, 0xffffffb2, 0xffff0004]);
    assert!(m.cpu.halted);
}
