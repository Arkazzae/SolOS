use ps2::{
    Memory,
    iop::{Bus, Iop},
    iop_timers::{BASES, IRQS, IopTimers, TimingProfile},
};

fn set(t: &mut IopTimers, timer: usize, register: u32, value: u32) {
    assert!(t.write_masked(BASES[timer] + register, value, u32::MAX));
}
fn count(t: &IopTimers, timer: usize) -> u32 {
    t.snapshot(timer).unwrap().count
}
fn line(t: &mut IopTimers) -> u32 {
    t.blank(false, false);
    t.blank(false, true)
}

#[test]
fn all_six_widths_use_real_ee_divided_by_eight_clocks_and_wrap() {
    let mut t = IopTimers::default();
    assert_eq!(t.advance_ee(7), 0);
    for i in 0..6 {
        assert_eq!(count(&t, i), 0);
    }
    t.advance_ee(1);
    for i in 0..6 {
        assert_eq!(count(&t, i), 1);
        set(&mut t, i, 0, u32::MAX);
        assert_eq!(count(&t, i), if i < 3 { 0xffff } else { u32::MAX });
    }
    assert_eq!(t.advance_ee(8), 0); // Status changes alone are not IRQ enables.
    for i in 0..6 {
        assert_eq!(count(&t, i), 0);
        assert_eq!(t.snapshot(i).unwrap().mode & 0x1800, 0x1800);
    }
}

#[test]
fn prescalers_carry_fractional_time_and_counter_writes_do_not_discard_it() {
    for (i, mode, divider) in [
        (2, 0x200, 8),
        (4, 0x2000, 8),
        (4, 0x4000, 16),
        (5, 0x6000, 256),
    ] {
        let mut t = IopTimers::default();
        set(&mut t, i, 4, mode);
        t.advance_ee(divider * 8 - 1);
        assert_eq!(count(&t, i), 0);
        set(&mut t, i, 0, 10);
        t.advance_ee(1);
        assert_eq!(count(&t, i), 11);
        assert_eq!(t.snapshot(i).unwrap().phase, 0);
        t.advance_ee(divider * 24 + 3);
        assert_eq!(count(&t, i), 14);
        assert_eq!(t.snapshot(i).unwrap().phase, 3);
    }
}

#[test]
fn pixel_clock_is_exact_13_5mhz_and_chunk_invariant() {
    let mut a = IopTimers::default();
    set(&mut a, 0, 4, 0x100);
    let mut b = a.clone();
    a.advance_ee(8192);
    for n in [1, 7, 43, 1000, 2000, 5141] {
        b.advance_ee(n);
    }
    assert_eq!(count(&a, 0), 375);
    assert_eq!(a.snapshot(0), b.snapshot(0));
    b.advance_ee(8192);
    assert_eq!(count(&b, 0), 750);
}

#[test]
fn actual_padman_line_profile_repeats_only_on_real_hblank_edges() {
    let mut t = IopTimers::default();
    set(&mut t, 3, 8, 3);
    set(&mut t, 3, 4, 0x15a);
    assert_eq!(t.advance_ee(1_000_000), 0);
    assert_eq!(count(&t, 3), 0);
    for n in 1..=2 {
        assert_eq!(line(&mut t), 0);
        assert_eq!(count(&t, 3), n);
        assert_eq!(t.blank(false, true), 0); // Same wire level is no new line.
    }
    assert_eq!(line(&mut t), 1 << 14);
    assert_eq!(count(&t, 3), 0);
    assert_eq!(t.snapshot(3).unwrap().irq_events, 1);
    assert_eq!(line(&mut t), 0);
    assert_eq!(line(&mut t), 0);
    assert_eq!(line(&mut t), 1 << 14);
    assert_eq!(t.snapshot(3).unwrap().irq_events, 2);
}

#[test]
fn target_irq_latches_while_cpu_interrupts_are_disabled_and_unmasks_later() {
    let mut m = Memory::new();
    Bus::write16(&mut m, BASES[2] + 8, 3).unwrap();
    Bus::write16(&mut m, BASES[2] + 4, 0x58).unwrap();
    m.advance(23);
    assert_eq!(m.iop_hardware.interrupt_status & (1 << 6), 0);
    m.advance(1);
    assert_ne!(m.iop_hardware.interrupt_status & (1 << 6), 0);
    assert!(!Bus::irq_pending(&m));
    Bus::write32(&mut m, 0x1f80_1074, 1 << 6).unwrap();
    Bus::write32(&mut m, 0x1f80_1078, 1).unwrap();
    assert!(Bus::irq_pending(&m));
    Bus::write32(&mut m, 0x1f80_1070, !(1 << 6)).unwrap();
    assert!(!Bus::irq_pending(&m));
    m.advance(24);
    assert!(Bus::irq_pending(&m));
    assert_eq!(m.iop_hardware.timers.snapshot(2).unwrap().irq_events, 2);
}

#[test]
fn mode_read_acknowledges_status_and_high_strobes_never_do_an_implicit_read() {
    let mut m = Memory::new();
    let base = BASES[4];
    Bus::write32(&mut m, base + 8, 2).unwrap();
    Bus::write16(&mut m, base + 4, 0x58).unwrap();
    m.advance(16);
    let before = m.iop_hardware.timers.snapshot(4).unwrap();
    assert_ne!(before.mode & 0x800, 0);
    Bus::write_masked32(&mut m, base + 4, 0xffff_0000, 12).unwrap();
    assert_eq!(m.iop_hardware.timers.snapshot(4).unwrap(), before);
    assert_eq!(Bus::read16(&mut m, base + 6).unwrap(), 0);
    assert_eq!(m.iop_hardware.timers.snapshot(4).unwrap(), before);
    let mode = Bus::read16(&mut m, base + 4).unwrap();
    assert_ne!(mode & 0x800, 0);
    let after = m.iop_hardware.timers.snapshot(4).unwrap();
    assert_eq!(after.mode & 0x1800, 0);
    assert_ne!(after.mode & 0x400, 0);
    assert_eq!(after.count, before.count);
    assert_ne!(m.iop_hardware.interrupt_status & (1 << 15), 0); // MODE read is not INTC ACK.
    Bus::write32(&mut m, base, 0xaabb_ccdd).unwrap();
    Bus::write_masked32(&mut m, base, 0x1133_5577, 5).unwrap();
    assert_eq!(Bus::read32(&mut m, base).unwrap(), 0xaa33_cc77);
}

#[test]
fn functional_gate_modes_follow_blank_edges_not_elapsed_wall_clock() {
    for (mode, expected) in [
        (0, [10, 10, 20]),
        (1, [10, 20, 10]),
        (2, [0, 10, 0]),
        (3, [0, 0, 10]),
    ] {
        let mut t = IopTimers::default();
        set(&mut t, 0, 4, 1 | mode << 1);
        t.advance_ee(80);
        assert_eq!(count(&t, 0), expected[0]);
        t.blank(false, true);
        t.advance_ee(80);
        assert_eq!(count(&t, 0), expected[1]);
        t.blank(false, false);
        t.advance_ee(80);
        assert_eq!(count(&t, 0), expected[2]);
    }
    for i in [2, 4, 5] {
        for mode in 0..4 {
            let mut t = IopTimers::default();
            set(&mut t, i, 4, 1 | mode << 1);
            t.advance_ee(80);
            assert_eq!(count(&t, i), if mode & 1 != 0 { 10 } else { 0 });
        }
    }
}

#[test]
fn vertical_gate_and_line_source_share_levels_and_vblank_irqs_are_edges() {
    let mut t = IopTimers::default();
    set(&mut t, 1, 4, 0x101); // HBLANK clock, count only outside VBLANK.
    set(&mut t, 3, 4, 0x101);
    line(&mut t);
    assert_eq!((count(&t, 1), count(&t, 3)), (1, 1));
    assert_eq!(t.blank(true, true), 1);
    assert_eq!(t.blank(true, true), 0);
    line(&mut t);
    assert_eq!((count(&t, 1), count(&t, 3)), (1, 1));
    assert_eq!(t.blank(true, false), 1 << 11);
    line(&mut t);
    assert_eq!((count(&t, 1), count(&t, 3)), (2, 2));
}

#[test]
fn physical_blank_levels_survive_iop_reset_without_losing_end_or_inventing_a_line() {
    let mut m = Memory::new();
    m.iop_blank(true, true);
    m.iop_blank(false, true);
    m.iop_hardware = Default::default();
    m.advance(0);
    assert_eq!(m.iop_hardware.interrupt_status, 0);
    Bus::write16(&mut m, BASES[3] + 4, 0x100).unwrap();
    m.iop_blank(false, true);
    assert_eq!(m.iop_hardware.timers.snapshot(3).unwrap().count, 0);
    m.iop_blank(true, false);
    assert_eq!(m.iop_hardware.interrupt_status, 1 << 11);
    m.iop_blank(false, false);
    m.iop_blank(false, true);
    assert_eq!(m.iop_hardware.timers.snapshot(3).unwrap().count, 1);
}

#[test]
fn enormous_advances_aggregate_events_and_match_arbitrary_chunking() {
    let mut a = IopTimers::default();
    for i in 0..6 {
        set(&mut a, i, 8, 7 + i as u32);
        set(
            &mut a,
            i,
            4,
            if i == 0 {
                0x178
            } else if i == 5 {
                0x6078
            } else {
                0x78
            },
        );
    }
    let mut b = a.clone();
    let ia = a.advance_ee(u64::MAX);
    let mut ib = b.advance_ee(123);
    ib |= b.advance_ee(u64::MAX - 123);
    assert_eq!(ia, ib);
    for i in 0..6 {
        assert_eq!(a.snapshot(i), b.snapshot(i), "counter{i}");
    }
    let before = a.snapshot(0);
    assert_eq!(a.advance_ee(0), 0);
    assert_eq!(a.snapshot(0), before);
}

#[test]
fn functional_one_shot_toggle_and_zero_target_profiles_do_not_create_write_irqs() {
    let mut t = IopTimers::default();
    set(&mut t, 2, 8, 2);
    set(&mut t, 2, 4, 0x18);
    assert_eq!(t.advance_ee(32), 1 << 6);
    assert_eq!(t.snapshot(2).unwrap().irq_events, 1);
    assert_eq!(t.advance_ee(16), 0);
    t.read(BASES[2] + 4, 2).unwrap();
    assert_eq!(t.advance_ee(16), 1 << 6);
    set(&mut t, 2, 4, 0xd8);
    for expected in [1 << 6, 0, 1 << 6] {
        assert_eq!(t.advance_ee(16), expected);
    }
    set(&mut t, 2, 8, 0);
    set(&mut t, 2, 4, 0x78);
    set(&mut t, 2, 0, 0xfffe);
    assert_eq!(t.advance_ee(8), 0);
    assert_eq!(t.advance_ee(8), 1 << 6);
    let c = t.snapshot(2).unwrap();
    assert_eq!(c.count, 0);
    assert_eq!(c.mode & 0x1800, 0x1800);
    assert_eq!(c.profile, TimingProfile::Functional);
}

#[test]
fn real_r3000a_kseg_timer_access_and_register_byte_enables_reach_same_hardware() {
    let mut m = Memory::new();
    let code: [u32; 7] = [
        0x3c08_bf80,
        0x3508_1100,
        0x2409_beef,
        0xa509_0000,
        0x950a_0000,
        0,
        0xac0a_0100,
    ];
    let bytes: Vec<_> = code.into_iter().flat_map(u32::to_le_bytes).collect();
    m.load(0x1c00_1000, &bytes).unwrap();
    let mut cpu = Iop::new(0x1000);
    for _ in 0..7 {
        let s = cpu.step(&mut m);
        assert_eq!(s.exception, None);
    }
    assert_eq!(m.read_u32(0x1c00_0100).unwrap(), 0xbeef);
    assert_eq!(Bus::read32(&mut m, BASES[0]).unwrap(), 0xbeef);
    Bus::write32(&mut m, BASES[3], 0x1234_5678).unwrap();
    Bus::write16(&mut m, BASES[3] + 2, 0xabcd).unwrap();
    Bus::write8(&mut m, BASES[3] + 1, 0xee).unwrap();
    assert_eq!(Bus::read32(&mut m, BASES[3]).unwrap(), 0xabcd_ee78);
    assert!(Bus::read32(&mut m, 0x1f80_14b0).is_err());
    assert_eq!(IRQS, [4, 5, 6, 14, 15, 16]);
}

#[test]
fn conservative_event_deadline_includes_divider_and_exact_pixel_fraction() {
    let mut t = IopTimers::default();
    assert_eq!(t.next_event_ee(), Some(0x10000 * 8));
    set(&mut t, 2, 8, 3);
    set(&mut t, 2, 4, 0x58);
    assert_eq!(t.next_event_ee(), Some(24));
    t.advance_ee(7);
    assert_eq!(t.next_event_ee(), Some(17));
    assert_eq!(t.advance_ee(17), 1 << 6);
    assert_eq!(t.next_event_ee(), Some(24));
    set(&mut t, 0, 8, 1);
    set(&mut t, 0, 4, 0x158);
    assert_eq!(t.next_event_ee(), Some(22));
    t.advance_ee(21);
    assert_eq!(t.next_event_ee(), Some(1));
    assert_eq!(t.advance_ee(1), 1 << 4);
}

#[test]
fn hblank_and_stopped_gate_counters_do_not_invent_an_elapsed_time_deadline() {
    let mut t = IopTimers::default();
    for i in 0..6 {
        set(&mut t, i, 4, if matches!(i, 0 | 1 | 3) { 7 } else { 1 });
    }
    set(&mut t, 3, 4, 0x15a);
    assert_eq!(t.next_event_ee(), None);
    assert_eq!(t.advance_ee(1_000_000), 0);
    assert_eq!(count(&t, 3), 0);
}

#[test]
fn start_at_blank_end_ignores_later_edges_and_preserves_fractional_clock_phase() {
    for (index, mode, vertical) in [(0, 0x107, false), (1, 7, true), (3, 7, true)] {
        let mut edges = IopTimers::default();
        set(&mut edges, index, 4, mode);
        assert!(edges.snapshot(index).unwrap().waiting_for_gate);
        edges.blank(vertical, true);
        edges.blank(vertical, false); // First end starts the continuous clock.
        assert!(!edges.snapshot(index).unwrap().waiting_for_gate);
        let mut continuous = edges.clone();
        edges.advance_ee(7);
        edges.blank(vertical, true);
        edges.advance_ee(8);
        edges.blank(vertical, false); // Already started: no phase reset.
        edges.advance_ee(7);
        continuous.advance_ee(22);
        assert_eq!(edges.snapshot(index), continuous.snapshot(index));
        let state = edges.snapshot(index).unwrap();
        assert_eq!(state.count, if index == 0 { 1 } else { 2 });
        assert_eq!(state.phase, if index == 0 { 58 } else { 6 });
    }
}
