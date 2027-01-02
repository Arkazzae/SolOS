use super::*;
use crate::adapter::Port;
use m68k::Bus;

fn long(data: &mut [u8], at: usize, n: u32) {
    data[at..at + 4].copy_from_slice(&n.to_be_bytes());
}

fn words(data: &mut [u8], at: usize, code: &[u16]) {
    for (i, &v) in code.iter().enumerate() {
        data[at + i * 2..at + i * 2 + 2].copy_from_slice(&v.to_be_bytes());
    }
}

// Tiny homebrew. Run the SH-2 code at a nonzero SDRAM offset. The master
// uses one direct-color line 224 times. The slave sends a color to the master
// via COMM5 and clocks two widths into both PWM channels.
pub(crate) fn diagnostic() -> Vec<u8> {
    let mut rom = vec![0; 0x2000];
    rom[0x100..0x108].copy_from_slice(b"SEGA 32X");
    rom[0x1f0] = b'U';
    long(&mut rom, 0x3d4, 0x1000);
    long(&mut rom, 0x3d8, 0x1000);
    long(&mut rom, 0x3dc, 0x200);
    long(&mut rom, 0x3e0, 0x06001000);
    long(&mut rom, 0x3e4, 0x26001100);
    long(&mut rom, 0x3e8, 0x06000000);
    long(&mut rom, 0x3ec, 0x06000200);
    words(
        &mut rom,
        0x800,
        &[
            0x33fc, 0x8003, 0x00a1, 0x5100, // give video access to the SH-2s
            0x1039, 0x00a1, 0x0003, // move.b pad1,d0
            0x0200, 0x0010, // andi.b #B,d0
            0x13c0, 0x00a1, 0x5129, // move.b d0,COMM4+1
            0x60ec, // poll
        ],
    );
    words(
        &mut rom,
        0x1000,
        &[
            0xd11f, 0xd220, 0xd320, 0xd421, // draw, video, COMM4, COMM5
            0xd521, 0xd622, // line offset, 224
            0x2151, 0x7102, 0x4610, 0x8bfb, // line table
            0x6141, 0x2118, 0x89fc, // poll until slave's color is nonzero
            0x6713, 0xd11e, // keep color in R7, reload address of pixel 0
            0x6030, 0x2008, 0x8902, // if B pressed, use red
            0x6073, 0xa001, 0x0009, 0xe01f, 0x2101, // write first direct-color pixel
            0xe001, 0x8125, // MOV.W R0,@(10,R2) swap while blank
            0xe002, 0x2201, 0x001b, // turn on direct color, sleep
        ],
    );
    for (i, value) in [
        0x24000000, 0x20004100, 0x20004029, 0x2000402a, 256, 224, 0x24000200,
    ]
    .into_iter()
    .enumerate()
    {
        long(&mut rom, 0x1080 + i * 4, value);
    }
    words(
        &mut rom,
        0x1100,
        &[
            0xd107, 0xd208, 0xd308, 0xd409, // COMM5, color, PWM, config
            0x2121, 0x2342, // pass blue, enable both channels
            0xe020, 0x8134, 0xe060, 0x8134, 0x001b,
        ],
    );
    for (i, value) in [0x2000402a, 0x7c00, 0x20004030, 0x00050081]
        .into_iter()
        .enumerate()
    {
        long(&mut rom, 0x1120 + i * 4, value);
    }
    rom
}

#[test]
fn application_handoff_dual_sh2_68000_pad_video_and_pwm() {
    for (button, expected) in [(0, 0x001f), (pad::SOUTH, 0xf800)] {
        let mut m = Mars::new(&diagnostic()).unwrap();
        assert_eq!(m.base.read32(0xa130ec), u32::from_be_bytes(*b"MARS"));
        assert_eq!(m.base.read32(0xa15120), u32::from_be_bytes(*b"M_OK"));
        assert_eq!(m.base.read32(0xa15124), u32::from_be_bytes(*b"S_OK"));
        assert_eq!(m.base.read32(30 * 4), 0x880200 + 29 * 6);
        for _ in 0..2 {
            m.run_frame([button, 0, 0, 0]);
        }
        assert_eq!(m.base.addon.comm[4], if button == 0 { 16 } else { 0 });
        assert_eq!(m.base.addon.comm[5], 0x7c00);
        assert!(m.sh.iter().all(|p| p.cpu.sleeping));
        assert_eq!(m.size(), (320, 224));
        assert!(
            m.pixels()
                .chunks_exact(320)
                .all(|row| row[0] == expected && row[1] == 0)
        );
        assert!((1600..=1604).contains(&m.audio().len()));
        assert!(m.audio().chunks_exact(2).all(|f| f[0] > 0 && f[0] == f[1]));
    }
}

#[test]
fn resume_replays_the_same_frame_and_rejects_bad_inputs_atomically() {
    let mut rom = diagnostic();
    let mut m = Mars::new(&rom).unwrap();
    m.run_frame([0; 4]);
    let checkpoint = m.save_state();
    let input = [pad::SOUTH, pad::EAST, 0, 0];
    m.run_frame(input);
    let next = m.save_state();
    let pixels = m.pixels().to_vec();
    let audio = m.audio().to_vec();
    m.load_state(&checkpoint).unwrap();
    m.run_frame(input);
    assert_eq!(m.pixels(), pixels);
    assert_eq!(m.audio(), audio);
    assert_eq!(m.save_state(), next);
    rom[0x1ff] ^= 1;
    let other = Mars::new(&rom).unwrap().save_state();
    let mut corrupt = checkpoint.clone();
    corrupt[500] ^= 1;
    let mut trailing = checkpoint.clone();
    trailing.push(0);
    for state in [
        &other[..],
        &corrupt,
        &trailing,
        &checkpoint[..checkpoint.len() - 1],
    ] {
        assert!(m.load_state(state).is_err());
        assert_eq!(m.save_state(), next);
    }
}

#[test]
fn bounded_header_and_region_validation() {
    assert!(Mars::new(&[]).is_err());
    for (field, value) in [
        (0x3d4, 0x1ffc),
        (0x3d8, 0xfffffffc),
        (0x3dc, 3),
        (0x3e0, 0),
        (0x3e4, 0x06001001),
        (0x3ec, 3),
    ] {
        let mut rom = diagnostic();
        long(&mut rom, field, value);
        assert!(Mars::new(&rom).is_err());
    }
    let mut rom = diagnostic();
    rom[0x1f0] = b'E';
    let mut m = Mars::new(&rom).unwrap();
    m.base.write16(0xa15180, 0x40);
    m.run_frame([0; 4]);
    assert_eq!(m.size(), (320, 240));
    assert!((49.6..49.8).contains(&m.frame_hz()));
    assert!((1930..=1934).contains(&m.audio().len()));
}

#[test]
fn communications_interrupt_clear_and_video_ownership() {
    let mut m = Mars::new(&diagnostic()).unwrap();
    let b = &mut m.base;
    b.write16(0x840000, 0x1234);
    b.write8(0xa15100, 0x80);
    b.write16(0x840000, 0x5678);
    b.write16(0xa15102, 3);
    b.write8(0xa1512f, 0x42);
    let a = &mut b.addon;
    assert!(a.owns_video(Port::Sh(1)));
    assert_eq!(a.video.word(0), 0x1234);
    assert_eq!(a.read(Port::Sh(1), 0x2e), 0x42);
    a.write(Port::Sh(0), 0, 0x800a, !0);
    assert_eq!(a.interrupt(1), None);
    assert_eq!(a.interrupt(0), Some((8, 68)));
    a.signal(VINT);
    assert_eq!(a.interrupt(0), Some((12, 70)));
    a.write(Port::Sh(0), 0x16, 0, !0);
    assert_eq!(a.interrupt(0), Some((8, 68)));
    a.write(Port::Sh(0), 0x1a, 0, !0);
    assert_eq!(a.interrupt(0), None);
    assert_eq!(b.read16(0xa15102), 2);
}

#[test]
fn banked_rom_and_odd_lane_sram_are_independent() {
    let mut rom = diagnostic();
    rom.resize(0x100002, 0);
    rom[0x100001] = 0x5a;
    rom[0x1b0..0x1b2].copy_from_slice(b"RA");
    long(&mut rom, 0x1b4, 0x200001);
    long(&mut rom, 0x1b8, 0x2003ff);
    let mut m = Mars::new(&rom).unwrap();
    m.base.write8(0xa15105, 1);
    assert_eq!(m.base.read16(0x900000), 0x005a);
    m.base.write8(0xa15107, 1);
    m.base.write16(0x200000, 0x1234);
    assert_eq!(m.base.read16(0x200000), 0xff34);
    m.base.write8(0xa130f1, 3);
    m.base.write8(0x200001, 0x99);
    assert_eq!(m.sram().unwrap()[0], 0x34);
    assert!(m.load_sram(&[0; 511]).is_err());
    m.load_sram(&[42; 512]).unwrap();
    assert_eq!(m.base.read8(0x200001), 42);
}

#[test]
fn z80_can_run_a_sound_driver_from_local_ram() {
    let mut m = Mars::new(&diagnostic()).unwrap();
    let b = &mut m.base;
    // LD A,$5A / LD ($1234),A / HALT
    for (i, v) in [0x3e, 0x5a, 0x32, 0x34, 0x12, 0x76].into_iter().enumerate() {
        b.write8(0xa00000 + i as u32, v);
    }
    b.write16(0xa11200, 0x0100);
    m.run_frame([0; 4]);
    m.base.write16(0xa11100, 0x0100);
    assert_eq!(m.base.read8(0xa01234), 0x5a);
}
