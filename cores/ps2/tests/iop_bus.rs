use ps2::iop::{Bus, Iop};
use ps2::{Memory, Ps2};

#[test]
fn iop_and_ee_share_ram_with_mirrors_but_do_not_share_device_address_spaces() {
    let mut bus = Memory::new();
    Bus::write32(&mut bus, 0x100, 0x1234_5678).unwrap();
    for address in [0x1c00_0100, 0x1c20_0100, 0x1c60_0100] {
        assert_eq!(bus.read_u32(address).unwrap(), 0x1234_5678);
    }
    assert_eq!(Bus::read32(&mut bus, 0x600100).unwrap(), 0x1234_5678);
    Bus::write8(&mut bus, 0x1f80_0000, 0x5a).unwrap();
    assert_eq!(bus.read_u8(0x1f80_0000).unwrap(), 0x5a);
    assert!(Bus::read32(&mut bus, 0x1100_0000).is_err());
    assert!(Bus::read32(&mut bus, 0x1000_0000).is_err());
    assert!(Bus::write32(&mut bus, 0x1100_0000, 42).is_err());
    assert_eq!(bus.read_u32(0x1100_0000).unwrap(), 0);
}

#[test]
fn sif_flags_have_opposite_set_clear_ownership_from_each_processor() {
    let mut bus = Memory::new();
    bus.write_u32(0x1000_f220, 0x0001_0020).unwrap();
    assert_eq!(Bus::read32(&mut bus, 0x1d00_0020).unwrap(), 0x0001_0020);
    Bus::write32(&mut bus, 0x1d00_0020, 0x20).unwrap();
    assert_eq!(bus.read_u32(0x1000_f220).unwrap(), 0x0001_0000);
    Bus::write32(&mut bus, 0x1d00_0030, 0x40000).unwrap();
    assert_eq!(bus.read_u32(0x1000_f230).unwrap(), 0x40000);
    bus.write_u32(0x1000_f230, 0x40000).unwrap();
    assert_eq!(Bus::read32(&mut bus, 0x1d00_0030).unwrap(), 0);
}

#[test]
fn iop_interrupt_control_read_ack_and_status_and_write_are_side_effectful() {
    let mut bus = Memory::new();
    bus.iop_hardware.interrupt_status = 0x24;
    Bus::write32(&mut bus, 0x1f80_1074, 0x20).unwrap();
    Bus::write32(&mut bus, 0x1f80_1078, 1).unwrap();
    assert!(Bus::irq_pending(&bus));
    assert_eq!(Bus::read32(&mut bus, 0x1f80_1078).unwrap(), 1);
    assert!(!Bus::irq_pending(&bus));
    Bus::write32(&mut bus, 0x1f80_1070, !4).unwrap();
    assert_eq!(Bus::read32(&mut bus, 0x1f80_1070).unwrap(), 0x20);
}

#[test]
fn intc_halfword_ack_preserves_unselected_status_lanes_and_merges_mask_lanes() {
    let mut bus = Memory::new();
    bus.iop_hardware.interrupt_status = 0xa55a_f33c;
    assert_eq!(Bus::read16(&mut bus, 0x1f80_1070).unwrap(), 0xf33c);
    assert_eq!(Bus::read16(&mut bus, 0x1f80_1072).unwrap(), 0xa55a);
    assert_eq!(bus.iop_hardware.interrupt_status, 0xa55a_f33c);
    Bus::write16(&mut bus, 0x1f80_1070, 0xff0f).unwrap();
    assert_eq!(bus.iop_hardware.interrupt_status, 0xa55a_f30c);
    Bus::write16(&mut bus, 0x1f80_1072, 0xf0ff).unwrap();
    assert_eq!(bus.iop_hardware.interrupt_status, 0xa05a_f30c);
    Bus::write32(&mut bus, 0x1f80_1074, 0x1122_3344).unwrap();
    Bus::write16(&mut bus, 0x1f80_1076, 0xaabb).unwrap();
    assert_eq!(Bus::read32(&mut bus, 0x1f80_1074).unwrap(), 0xaabb_3344);
    Bus::write16(&mut bus, 0x1f80_1074, 0xccdd).unwrap();
    assert_eq!(Bus::read16(&mut bus, 0x1f80_1074).unwrap(), 0xccdd);
    assert_eq!(Bus::read16(&mut bus, 0x1f80_1076).unwrap(), 0xaabb);
}

#[test]
fn intc_control_halfword_reads_disable_but_unselected_write_lanes_do_not() {
    let mut bus = Memory::new();
    bus.iop_hardware.interrupt_status = 0x20;
    Bus::write32(&mut bus, 0x1f80_1074, 0x20).unwrap();
    for address in [0x1f80_1078, 0x1f80_107a] {
        Bus::write16(&mut bus, 0x1f80_1078, 1).unwrap();
        assert!(Bus::irq_pending(&bus));
        assert_eq!(
            Bus::read16(&mut bus, address).unwrap(),
            if address & 2 == 0 { 1 } else { 0 }
        );
        assert!(!Bus::irq_pending(&bus));
        assert_eq!(bus.iop_hardware.interrupt_control, 0);
    }
    Bus::write16(&mut bus, 0x1f80_1078, 1).unwrap();
    Bus::write16(&mut bus, 0x1f80_107a, 0).unwrap();
    Bus::write_masked32(&mut bus, 0x1f80_1078, 0, 0b1100).unwrap();
    Bus::write_masked32(&mut bus, 0x1f80_1078, 0, 0).unwrap();
    assert!(Bus::irq_pending(&bus));
    assert!(Bus::read16(&mut bus, 0x1f80_1079).is_err());
    assert!(Bus::read32(&mut bus, 0x1f80_107a).is_err());
    assert_eq!(bus.iop_hardware.interrupt_control, 1);
    Bus::write_masked32(&mut bus, 0x1f80_1078, 0, 1).unwrap();
    assert!(!Bus::irq_pending(&bus));
    Bus::write_masked32(&mut bus, 0x1f80_1078, u32::MAX, 0b1100).unwrap();
    assert_eq!(bus.iop_hardware.interrupt_control, 0);
}

#[test]
fn actual_iop_lh_sh_and_lhu_instructions_use_intc_and_keep_load_delay() {
    let mut bus = Memory::new();
    let mut cpu = Iop::new(0x1000);
    cpu.status = 0;
    cpu.r[1] = 0x1f80_1070;
    cpu.r[3] = 0xbeef;
    bus.iop_hardware.interrupt_status = 0x0000_f234;
    bus.iop_hardware.interrupt_mask = 0x1234_0000;
    bus.iop_hardware.interrupt_control = 1;
    let instructions = [
        (0x21 << 26) | (1 << 21) | (2 << 16), // LH r2,I_STAT.
        0,
        (0x29 << 26) | (1 << 21) | (3 << 16) | 4, // SH r3,I_MASK.
        (0x25 << 26) | (1 << 21) | (4 << 16) | 8, // LHU r4,I_CTRL.
        0,
    ];
    for (i, word) in instructions.into_iter().enumerate() {
        bus.write_u32(0x1c00_1000 + i as u32 * 4, word).unwrap();
    }
    for step in 0..5 {
        let outcome = cpu.step(&mut bus);
        assert_eq!(outcome.exception, None, "step{step}");
        assert_eq!(outcome.unsupported, None, "step{step}");
        if step == 0 {
            assert_eq!(cpu.r[2], 0);
        }
        if step == 3 {
            assert_eq!(cpu.r[4], 0);
            assert_eq!(bus.iop_hardware.interrupt_control, 0);
        }
    }
    assert_eq!(cpu.r[2], 0xffff_f234);
    assert_eq!(cpu.r[4], 1);
    assert_eq!(bus.iop_hardware.interrupt_status, 0xf234);
    assert_eq!(bus.iop_hardware.interrupt_mask, 0x1234_beef);
}

#[test]
fn actual_iop_swl_swr_route_byte_strobes_to_status_w0c_and_mask_merge() {
    // Little-endian store-lane goldens: untouched I_STAT lanes retain ones;
    // untouched I_MASK lanes retain the corresponding 0x11223344 bytes.
    for (opcode, status, mask) in [
        (
            0x2a,
            [0xffff_ffa1, 0xffff_a1b2, 0xffa1_b2c3, 0xa1b2_c3d4],
            [0x1122_33a1, 0x1122_a1b2, 0x11a1_b2c3, 0xa1b2_c3d4],
        ),
        (
            0x2e,
            [0xa1b2_c3d4, 0xb2c3_d4ff, 0xc3d4_ffff, 0xd4ff_ffff],
            [0xa1b2_c3d4, 0xb2c3_d444, 0xc3d4_3344, 0xd422_3344],
        ),
    ] {
        for (address, expected) in [(0x1f80_1070, status), (0x1f80_1074, mask)] {
            for offset in 0..4 {
                let mut bus = Memory::new();
                let mut cpu = Iop::new(0x1000);
                cpu.status = 0;
                cpu.r[1] = address + offset;
                cpu.r[2] = 0xa1b2_c3d4;
                bus.iop_hardware.interrupt_status = u32::MAX;
                bus.iop_hardware.interrupt_mask = 0x1122_3344;
                bus.write_u32(0x1c00_1000, (opcode << 26) | (1 << 21) | (2 << 16))
                    .unwrap();
                let outcome = cpu.step(&mut bus);
                assert_eq!(
                    outcome.exception, None,
                    "op{opcode:02x} address{address:08x}+{offset}"
                );
                assert_eq!(outcome.unsupported, None);
                assert_eq!(
                    Bus::read32(&mut bus, address).unwrap(),
                    expected[offset as usize]
                );
            }
        }
    }
}

#[test]
fn synthetic_iop_program_executes_on_shared_bus_and_is_clocked_with_ee() {
    let mut machine = Ps2::new(0x0010_0000);
    let code = [0x2401_1234, 0xac01_0100, 0x1000_ffff, 0];
    for (i, word) in code.into_iter().enumerate() {
        machine
            .memory_mut()
            .write_u32(0x1c00_0000 + i as u32 * 4, word)
            .unwrap();
    }
    machine.start_iop(0);
    machine.run(16).unwrap();
    assert_eq!(machine.iop().r[1], 0x1234);
    assert_eq!(machine.memory().read_u32(0x1c00_0100).unwrap(), 0x1234);
    assert_eq!(machine.iop().steps, 2);
    let mut iop = Iop::new(0);
    let mut memory = Memory::new();
    memory.write_u32(0x1c00_0000, 0x2402_002a).unwrap();
    iop.step(&mut memory);
    assert_eq!(iop.r[2], 42);
}
