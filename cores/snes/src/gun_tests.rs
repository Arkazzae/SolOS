use super::*;
use crate::{Error, bus::Bus};

fn console() -> Snes {
    let mut rom = vec![0; 0x8000];
    rom[0] = 0xdb; // STP. The beam and automatic controller reads continue.
    rom[0x7fd5] = 0x20;
    rom[0x7fd7] = 5;
    rom[0x7ffd] = 0x80;
    let mut snes = Snes::new(&rom).unwrap();
    snes.set_ppu_threads(0);
    snes
}

fn read_bits(bus: &mut Bus, count: u32) -> u32 {
    (0..count).fold(0, |v, _| {
        let b = bus.read_raw(0x4017);
        assert_eq!(b & 0x1e, 0x1c); // unused second data line
        (v << 1) | u32::from(b & 1)
    })
}

fn strobe(bus: &mut Bus) -> u32 {
    bus.write_raw(0x4016, 1);
    bus.write_raw(0x4016, 0);
    read_bits(bus, 32)
}

fn joy2(bus: &mut Bus) -> u16 {
    u16::from_le_bytes([bus.read_raw(0x421a), bus.read_raw(0x421b)])
}

fn counters(bus: &mut Bus) -> Option<(u16, u16)> {
    if bus.read_raw(0x213f) & 0x40 == 0 {
        return None;
    }
    let mut count = |addr| u16::from_le_bytes([bus.read_raw(addr), bus.read_raw(addr) & 1]);
    Some((count(0x213c), count(0x213d)))
}

#[test]
fn scope_edges_turbo_switch_and_sticky_null_flag() {
    let mut snes = console();
    let mut scope = SuperScope::default();
    let mut poll = |s| {
        snes.set_super_scope(Some(s));
        strobe(&mut snes.bus)
    };
    assert_eq!(poll(scope), 0x00ff_ffff);
    scope.pause = true;
    assert_eq!(poll(scope), 0x10ff_ffff);
    assert_eq!(poll(scope), 0x00ff_ffff);
    scope.pause = false;
    scope.fire = true;
    assert_eq!(poll(scope), 0x82ff_ffff);
    assert_eq!(poll(scope), 0x02ff_ffff);
    scope.turbo = true;
    assert_eq!(poll(scope), 0xa2ff_ffff);
    assert_eq!(poll(scope), 0xa2ff_ffff);
    scope.turbo = false;
    assert_eq!(poll(scope), 0x22ff_ffff);
    scope.fire = false;
    assert_eq!(poll(scope), 0x22ff_ffff);
    scope.fire = true;
    assert_eq!(poll(scope), 0x82ff_ffff);
    scope.fire = false;
    scope.cursor = true;
    scope.pause = true;
    assert_eq!(poll(scope), 0x42ff_ffff);
    assert_eq!(poll(scope), 0x42ff_ffff);
    assert_eq!(read_bits(&mut snes.bus, 12), 0xfff);
}

#[test]
fn scope_falling_edge_at_exact_beam_time_and_wrio_mask() {
    for masked in [false, true] {
        let mut snes = console();
        snes.set_super_scope(Some(SuperScope {
            aim: Some((20, 0)),
            fire: true,
            ..SuperScope::default()
        }));
        let bus = &mut snes.bus;
        if masked {
            bus.write_raw(0x4201, 0x7f);
            assert_eq!(counters(bus), Some((0, 0))); // falling WRIO7 itself
            bus.read_raw(0x2137);
            assert_eq!(counters(bus), None);
        }
        // Line zero takes 40 stolen clocks for refresh.
        bus.advance(1364 - 40 + 60 * 4 - 1);
        assert_eq!(bus.read_raw(0x4213), if masked { 0x7f } else { 0xff });
        assert_eq!(counters(bus), None);
        bus.advance(1);
        assert_eq!(bus.read_raw(0x4213), 0x7f);
        assert_eq!(counters(bus), (!masked).then_some((60, 1)));
        assert_eq!(counters(bus), None);
        bus.advance(4);
        assert_eq!(bus.read_raw(0x4213), if masked { 0x7f } else { 0xff });
        // Whether the receiver saw light is independent of the WRIO mask.
        assert_eq!(strobe(bus), 0x80ff_ffff);
    }
}

#[test]
fn scope_auto_read_follows_cursor_single_fire_and_overscan() {
    let mut snes = console();
    snes.bus.write_raw(0x4200, 1);
    let mut input = SuperScope {
        aim: Some((255, 223)),
        fire: true,
        ..SuperScope::default()
    };
    let mut frame = |input, overscan| {
        snes.bus.write_raw(0x2133, if overscan { 4 } else { 0 });
        snes.set_super_scope(Some(input));
        snes.run_frame([crate::B, crate::Y]);
        assert_eq!(snes.bus.read_raw(0x4219), 0x80);
        assert_eq!(read_bits(&mut snes.bus, 16), 0xffff);
        (joy2(&mut snes.bus), counters(&mut snes.bus))
    };
    assert_eq!(frame(input, false), (0x80ff, Some((295, 224))));
    assert_eq!(frame(input, false), (0x00ff, None));
    input.cursor = true;
    input.aim = Some((0, 238));
    assert_eq!(frame(input, false), (0x42ff, None));
    assert_eq!(frame(input, true), (0x40ff, Some((40, 239))));
    input.aim = Some((u16::MAX, u16::MAX));
    assert_eq!(frame(input, true), (0x42ff, None));
    input.cursor = false;
    input.aim = Some((0, 0));
    assert_eq!(frame(input, false), (0x02ff, None));
}

#[test]
fn justifiers_alternate_on_strobes_and_shift_both_button_sets() {
    let mut snes = console();
    let mut guns = [Justifier::default(); 2];
    guns[0].trigger = true;
    guns[1].start = true;
    snes.set_justifiers(Some(guns));
    snes.bus.write_raw(0x4016, 1);
    snes.bus.write_raw(0x4016, 1);
    assert_eq!(read_bits(&mut snes.bus, 9), 0);
    snes.bus.write_raw(0x4016, 0);
    assert_eq!(read_bits(&mut snes.bus, 32), 0x000e_5598);
    assert_eq!(read_bits(&mut snes.bus, 16), 0xffff);
    guns.swap(0, 1);
    snes.set_justifiers(Some(guns));
    assert_eq!(strobe(&mut snes.bus), 0x000e_5560);
    assert_eq!(strobe(&mut snes.bus), 0x000e_5568);
}

#[test]
fn justifier_auto_read_leaves_last_sixteen_bits_and_switches_even_with_one_gun() {
    let mut snes = console();
    snes.bus.write_raw(0x4200, 1);
    let mut guns = [Justifier::default(); 2];
    guns[0].aim = Some((1, 2));
    guns[1].aim = Some((200, 150));
    for (n, expected) in [Some((41, 3)), Some((240, 151)), Some((41, 3)), None]
        .into_iter()
        .enumerate()
    {
        if n == 2 {
            guns[1] = Justifier::default();
        }
        snes.set_justifiers(Some(guns));
        snes.run_frame([0; 2]);
        assert_eq!(joy2(&mut snes.bus), 14);
        assert_eq!(counters(&mut snes.bus), expected);
        assert_eq!(
            read_bits(&mut snes.bus, 16),
            if n % 2 == 0 { 0x5508 } else { 0x5500 }
        );
        assert_eq!(read_bits(&mut snes.bus, 4), 15);
    }
}

#[test]
fn plugging_port_two_devices_keeps_only_one_receiver() {
    let mut snes = console();
    snes.set_multitap(true);
    snes.set_super_scope(Some(SuperScope::default()));
    assert!(!snes.bus.tap.plugged);
    snes.set_mouse(Some(0));
    assert!(snes.bus.gun.connected());
    snes.set_mouse(Some(1));
    assert!(!snes.bus.gun.connected());
    snes.set_justifiers(Some([Justifier::default(); 2]));
    assert_eq!(snes.bus.mouse.port, None);
    snes.set_multitap(true);
    assert!(!snes.bus.gun.connected());
    snes.set_super_scope(Some(SuperScope::default()));
    snes.set_super_scope(None);
    snes.bus.buttons[1] = crate::A;
    assert_eq!(strobe(&mut snes.bus), 0x0080_ffff);
}

#[test]
fn resume_before_beam_and_during_serial_read_with_threaded_ppu() {
    let mut snes = console();
    snes.set_ppu_threads(2);
    let old = snes.save_state();
    snes.set_super_scope(Some(SuperScope {
        aim: Some((4, 17)),
        fire: true,
        ..SuperScope::default()
    }));
    snes.bus.write_raw(0x4200, 1);
    snes.bus.advance(6000);
    let saved = snes.save_state();
    let mut other = console();
    other.load_state(&saved).unwrap();
    for machine in [&mut snes, &mut other] {
        machine.run_frame([0; 2]);
        assert_eq!(counters(&mut machine.bus), Some((44, 18)));
        assert_eq!(joy2(&mut machine.bus), 0x80ff);
    }
    assert!(snes.save_state() == other.save_state());

    snes.set_justifiers(Some([Justifier::default(); 2]));
    snes.bus.write_raw(0x4016, 1);
    snes.bus.write_raw(0x4016, 0);
    assert_eq!(read_bits(&mut snes.bus, 20), 0xe5);
    let serial = snes.save_state();
    other.load_state(&serial).unwrap();
    assert_eq!(read_bits(&mut other.bus, 12), 0x508);
    assert_eq!(strobe(&mut other.bus), 0x000e_5500);

    let before = other.save_state();
    assert_eq!(
        other.load_state(&serial[..serial.len() - 1]),
        Err(Error::BadState)
    );
    let mut duplicate = serial.clone();
    savestate::put_record(&mut duplicate, "scope", &Scope::default());
    assert_eq!(other.load_state(&duplicate), Err(Error::BadState));
    assert!(other.save_state() == before);
    other.load_state(&old).unwrap();
    assert!(!other.bus.gun.connected());
}

/// Snes9x as a black box. This 65C816 probe gets the high 16 bits from
/// auto-read, then the rest manually. Feed the two guns independently and
/// compare both the serial packet and the H/V latch over alternating fields.
#[test]
fn chained_justifier_probe_matches_reference_packets_and_coordinates() {
    let mut rom = vec![0; 0x8000];
    rom[0x7fd5] = 0x20;
    rom[0x7fd7] = 5;
    rom[0x7ffd] = 0x80;
    let mut code = vec![
        0xa9, 1, 0x8d, 0, 0x42, // enable automatic reads
        0xad, 0x12, 0x42, 0x30, 0xfb, // wait for visible lines
        0xad, 0x12, 0x42, 0x10, 0xfb, // wait for VBlank
        0xa2, 0, 0xca, 0xd0, 0xfd, // 256 turns, beyond auto-read
    ];
    let regs = [0x421bu16, 0x421a, 0x213f, 0x213c, 0x213c, 0x213d, 0x213d];
    for (i, addr) in regs.into_iter().chain([0x4017; 20]).enumerate() {
        let [lo, hi] = addr.to_le_bytes();
        code.extend([0xad, lo, hi, 0x85, i as u8]); // LDA reg, STA direct page
    }
    code.extend([0x4c, 5, 0x80]);
    rom[..code.len()].copy_from_slice(&code);
    let mut snes = Snes::new(&rom).unwrap();
    snes.set_ppu_threads(0);
    for (i, buttons) in [8, 0, 0x98, 0x90, 0x98, 0, 8, 0, 8, 0x40, 0x68, 0x60]
        .into_iter()
        .enumerate()
    {
        snes.set_justifiers(Some([
            Justifier {
                aim: Some((127, 111)),
                trigger: (2..=4).contains(&i),
                start: i >= 10,
            },
            Justifier {
                aim: Some((191, 55)),
                trigger: i >= 9,
                start: (2..=4).contains(&i),
            },
        ]));
        snes.run_frame([0; 2]);
        let m = &snes.bus.wram;
        assert_eq!(&m[..2], &[0, 14]);
        assert_ne!(m[2] & 0x40, 0);
        let point = (m[3], m[5]);
        assert_eq!(point, if i % 2 == 0 { (167, 112) } else { (231, 56) });
        let serial = m[7..27].iter().fold(0u32, |v, b| v << 1 | u32::from(b & 1));
        assert_eq!(serial, 0x5500f | buttons << 4);
    }
}
