use ps2::{
    Memory,
    iop::{Bus, Iop},
    iop_timers::{BASES, IRQS},
    iop_timrman::{Error, KE_ILLEGAL_CONTEXT, KE_ILLEGAL_TIMERID, KE_NO_TIMER, Timrman, timer_id},
};

const SENTINEL: u32 = 0x7654_3210;
fn call(
    t: &mut Timrman,
    m: &mut Memory,
    cpu: &mut Iop,
    ordinal: u16,
    args: [u32; 3],
    irq: bool,
) -> Result<u32, Error> {
    cpu.r[4..7].copy_from_slice(&args);
    t.invoke(ordinal, cpu, m, irq)?;
    Ok(cpu.r[2])
}
fn allocate(
    t: &mut Timrman,
    m: &mut Memory,
    cpu: &mut Iop,
    source: u32,
    width: u32,
    prescale: u32,
) -> u32 {
    let id = call(t, m, cpu, 4, [source, width, prescale], false).unwrap();
    assert!((id as i32) > 0, "allocation failed {id:08x}");
    id
}

#[test]
fn allocation_reserves_real_counter_capability_in_sdk_order_and_returns_packed_addresses() {
    let mut t = Timrman::new();
    let mut m = Memory::new();
    let mut cpu = Iop::new(0);
    for (source, width, prescale, index) in [
        (1, 16, 1, 2),
        (1, 32, 1, 5),
        (1, 32, 1, 4),
        (1, 32, 1, 3),
        (2, 16, 1, 0),
        (4, 16, 1, 1),
    ] {
        let id = allocate(&mut t, &mut m, &mut cpu, source, width, prescale);
        assert_eq!(id, timer_id(index).unwrap());
        assert_eq!(id.wrapping_shl(4), BASES[index] | 0xa000_0000);
        let a = t.snapshot()[index].unwrap();
        assert_eq!(
            (a.source, a.width, a.requested_prescale, a.mode),
            (source, width as i32, prescale as i32, 0)
        );
    }
    assert_eq!(
        call(&mut t, &mut m, &mut cpu, 4, [1, 16, 1], false).unwrap() as i32,
        KE_NO_TIMER
    );
}

#[test]
fn allocation_failure_has_no_fake_handle_and_keeps_real_interrupt_control_and_status() {
    let mut t = Timrman::new();
    let mut m = Memory::new();
    let mut cpu = Iop::new(0);
    cpu.status = 0xdead_0401;
    for enabled in [0, 1] {
        Bus::write32(&mut m, 0x1f80_1078, enabled).unwrap();
        for args in [[0, 16, 1], [2, 32, 1], [1, 64, 1], [1, 16, 9], [1, 32, 257]] {
            assert_eq!(
                call(&mut t, &mut m, &mut cpu, 4, args, false).unwrap() as i32,
                KE_NO_TIMER
            );
            assert_eq!(m.iop_hardware.interrupt_control, enabled);
            assert_eq!(cpu.status, 0xdead_0401);
            assert_eq!(t.snapshot(), [None; 6]);
        }
    }
}

#[test]
fn allocating_and_freeing_mask_only_that_physical_irq_and_restore_i_ctrl() {
    for control in [0, 1] {
        let mut t = Timrman::new();
        let mut m = Memory::new();
        let mut cpu = Iop::new(0);
        cpu.status = 0x404;
        Bus::write32(&mut m, 0x1f80_1074, u32::MAX).unwrap();
        Bus::write32(&mut m, 0x1f80_1078, control).unwrap();
        Bus::write32(&mut m, BASES[3], 123).unwrap();
        let id = allocate(&mut t, &mut m, &mut cpu, 4, 32, 1);
        assert_eq!(id, 0x4bf8_0148);
        assert_eq!(m.iop_hardware.interrupt_mask, !(1 << 14));
        assert_eq!(m.iop_hardware.interrupt_control, control);
        assert_eq!(m.iop_hardware.timers.snapshot(3).unwrap().count, 0);
        Bus::write32(&mut m, 0x1f80_1074, u32::MAX).unwrap();
        assert_eq!(
            call(&mut t, &mut m, &mut cpu, 6, [id, 0, 0], false).unwrap(),
            0
        );
        assert_eq!(m.iop_hardware.interrupt_mask, !(1 << 14));
        assert_eq!(m.iop_hardware.interrupt_control, control);
        assert_eq!(cpu.status, 0x404);
        assert_eq!(t.snapshot()[3], None);
        assert_eq!(
            call(&mut t, &mut m, &mut cpu, 6, [id, 0, 0], false).unwrap() as i32,
            KE_ILLEGAL_TIMERID
        );
    }
}

#[test]
fn native_void_setters_preserve_v0_and_write_actual_widths_and_cached_mode() {
    let mut t = Timrman::new();
    let mut m = Memory::new();
    let mut cpu = Iop::new(0);
    for (source, width, index) in [(2, 16, 0), (4, 32, 3)] {
        let id = allocate(&mut t, &mut m, &mut cpu, source, width, 1);
        for (ordinal, value, register) in [(9, 0x9876_5432, 0), (11, 0xdead_beef, 8)] {
            cpu.r[2] = SENTINEL;
            assert_eq!(
                call(&mut t, &mut m, &mut cpu, ordinal, [id, value, 0], false).unwrap(),
                SENTINEL
            );
            assert_eq!(
                Bus::read32(&mut m, BASES[index] + register).unwrap(),
                if width == 16 { value & 0xffff } else { value }
            );
        }
        cpu.r[2] = SENTINEL;
        assert_eq!(
            call(&mut t, &mut m, &mut cpu, 7, [id, 0xf000_015a, 0], false).unwrap(),
            SENTINEL
        );
        assert_eq!(t.snapshot()[index].unwrap().mode, 0xf000_015a);
        assert_eq!(
            m.iop_hardware.timers.snapshot(index).unwrap().mode & 0x63ff,
            0x15a
        );
        assert_eq!(m.iop_hardware.timers.snapshot(index).unwrap().count, 0);
    }
}

#[test]
fn timer_id_validation_is_canonical_and_invalid_void_calls_cannot_write_other_mmio() {
    let mut t = Timrman::new();
    let mut m = Memory::new();
    let mut cpu = Iop::new(0);
    let valid = allocate(&mut t, &mut m, &mut cpu, 4, 32, 1);
    let before = m.iop_hardware.timers.snapshot(3);
    for id in [0, u32::MAX, valid ^ 1, 0x4bf8_1074, timer_id(2).unwrap()] {
        cpu.r[2] = SENTINEL;
        for ordinal in [7, 9, 11] {
            assert_eq!(
                call(&mut t, &mut m, &mut cpu, ordinal, [id, u32::MAX, 0], false),
                Err(Error::UnownedTimer(id))
            );
            assert_eq!(cpu.r[2], SENTINEL);
            assert_eq!(m.iop_hardware.timers.snapshot(3), before);
        }
        assert_eq!(
            call(&mut t, &mut m, &mut cpu, 6, [id, 0, 0], false).unwrap() as i32,
            KE_ILLEGAL_TIMERID
        );
    }
}

#[test]
fn irq_context_rejects_only_alloc_free_and_read_mapping_setters_remain_legal() {
    let mut t = Timrman::new();
    let mut m = Memory::new();
    let mut cpu = Iop::new(0);
    let id = allocate(&mut t, &mut m, &mut cpu, 4, 32, 1);
    let before = t.snapshot();
    Bus::write32(&mut m, 0x1f80_1078, 1).unwrap();
    for (ordinal, args) in [(4, [1, 32, 1]), (6, [id, 0, 0])] {
        assert_eq!(
            call(&mut t, &mut m, &mut cpu, ordinal, args, true).unwrap() as i32,
            KE_ILLEGAL_CONTEXT
        );
        assert_eq!(m.iop_hardware.interrupt_control, 1);
        assert_eq!(t.snapshot(), before);
    }
    for ordinal in [7, 9, 11] {
        cpu.r[2] = SENTINEL;
        assert_eq!(
            call(&mut t, &mut m, &mut cpu, ordinal, [id, 123, 0], true).unwrap(),
            SENTINEL
        );
    }
    for (i, &irq) in IRQS.iter().enumerate() {
        assert_eq!(
            call(
                &mut t,
                &mut m,
                &mut cpu,
                16,
                [timer_id(i).unwrap(), 0, 0],
                true
            )
            .unwrap(),
            u32::from(irq)
        );
    }
    assert_eq!(
        call(&mut t, &mut m, &mut cpu, 16, [0, 0, 0], false).unwrap() as i32,
        KE_ILLEGAL_TIMERID
    );
}

#[test]
fn actual_padman_configuration_requires_two_real_lines_before_irq_not_host_expiry() {
    let mut t = Timrman::new();
    let mut m = Memory::new();
    let mut cpu = Iop::new(0);
    let id = allocate(&mut t, &mut m, &mut cpu, 4, 32, 1);
    for (ordinal, value) in [(7, 0), (11, 2), (9, 0), (7, 0x15a)] {
        call(&mut t, &mut m, &mut cpu, ordinal, [id, value, 0], false).unwrap();
    }
    Bus::write32(&mut m, 0x1f80_1074, 1 << 14).unwrap();
    Bus::write32(&mut m, 0x1f80_1078, 1).unwrap();
    m.advance(1_000_000);
    assert!(!Bus::irq_pending(&m));
    assert_eq!(m.iop_hardware.timers.snapshot(3).unwrap().count, 0);
    m.iop_blank(false, true);
    assert!(!Bus::irq_pending(&m));
    m.iop_blank(false, false);
    m.iop_blank(false, true);
    assert!(Bus::irq_pending(&m));
    assert_eq!(m.iop_hardware.timers.snapshot(3).unwrap().count, 0);
    Bus::write32(&mut m, 0x1f80_1070, !(1 << 14)).unwrap();
    call(&mut t, &mut m, &mut cpu, 6, [id, 0, 0], false).unwrap();
    assert!(!Bus::irq_pending(&m));
    m.advance(80);
    assert_eq!(m.iop_hardware.timers.snapshot(3).unwrap().count, 10); // MODE0 is not EE CUE stop.
    assert_eq!(m.iop_hardware.timers.snapshot(3).unwrap().irq_events, 1);
}

#[test]
fn allocation_prescale_is_capability_request_not_implicit_clock_programming() {
    let mut t = Timrman::new();
    let mut m = Memory::new();
    let mut cpu = Iop::new(0);
    let id = allocate(&mut t, &mut m, &mut cpu, 1, 32, 256);
    assert_eq!(id, timer_id(5).unwrap());
    m.advance(80);
    assert_eq!(m.iop_hardware.timers.snapshot(5).unwrap().count, 10);
    call(&mut t, &mut m, &mut cpu, 7, [id, 0x6000, 0], false).unwrap();
    m.advance(80);
    assert_eq!(m.iop_hardware.timers.snapshot(5).unwrap().count, 0);
    m.advance(2048 - 80);
    assert_eq!(m.iop_hardware.timers.snapshot(5).unwrap().count, 1);
}
