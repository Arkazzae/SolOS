use ps2::{Ps2, iop::Bus, video_timing::VideoMode};

fn polling_machine() -> Ps2 {
    let mut machine = Ps2::new(0);
    let words: [u32; 7] = [
        0x3c08_1f80, // LUI t0,1f80
        0x3508_1480, // ORI t0,t0,1480 (IOP timer3 COUNT)
        0x8d09_0000, // LW t1,0(t0)
        0,
        0xac09_2000, // SW t1,2000(zero)
        0x0800_0402, // J 1008
        0,
    ];
    for (i, word) in words.into_iter().enumerate() {
        machine
            .memory_mut()
            .write_u32(0x1c00_1000 + i as u32 * 4, word)
            .unwrap();
    }
    Bus::write32(machine.memory_mut(), 0x1f80_1484, 0).unwrap();
    machine.start_iop(0x1000);
    machine.iop_mut().status = 0;
    machine
}

#[test]
fn large_clock_advance_runs_iop_reads_at_their_actual_clock_instead_of_after_all_devices() {
    let mut whole = polling_machine();
    let mut split = polling_machine();
    whole.advance_clocks(1000).unwrap();
    for ticks in [1, 7, 19, 53, 8, 401, 3, 508] {
        split.advance_clocks(ticks).unwrap();
    }
    assert_eq!(whole.iop().r, split.iop().r);
    assert_eq!(
        (whole.iop().pc, whole.iop().next_pc, whole.iop().steps),
        (split.iop().pc, split.iop().next_pc, split.iop().steps)
    );
    let observed = whole.memory().read_u32(0x1c00_2000).unwrap();
    assert_eq!(observed, split.memory().read_u32(0x1c00_2000).unwrap());
    assert!(
        observed > 0 && observed < 125,
        "the guest must sample COUNT before the final clock"
    );
    assert_eq!(Bus::read32(whole.memory_mut(), 0x1f80_1480).unwrap(), 125);
}

#[test]
fn vertical_source_edges_latch_iop_irq_before_delayed_gs_status_and_survive_iop_reset() {
    let mut machine = Ps2::new(0);
    machine.set_default_video_mode(VideoMode::NTSC);
    machine.advance_clocks(4_498_391).unwrap();
    assert_eq!(
        machine.memory().iop_hardware.interrupt_status & (1 | 1 << 11),
        0
    );
    machine.advance_clocks(1).unwrap();
    assert_eq!(
        machine.memory().iop_hardware.interrupt_status & (1 | 1 << 11),
        1
    );
    assert_eq!(machine.memory().gs.read_hw(0x1000).unwrap() & 8, 0);
    machine.memory_mut().iop_hardware = Default::default();
    machine.advance_clocks(4_920_115 - 4_498_392).unwrap();
    assert_eq!(
        machine.memory().iop_hardware.interrupt_status & (1 | 1 << 11),
        0
    );
    machine.advance_clocks(1).unwrap();
    assert_eq!(
        machine.memory().iop_hardware.interrupt_status & (1 | 1 << 11),
        1 << 11
    );
    assert_eq!(machine.memory().hardware.intc_stat & 12, 12);
}
