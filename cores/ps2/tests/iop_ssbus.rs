use ps2::{
    Memory,
    iop::{Bus, Iop},
    iop_ssbus::{
        COM_DELAY, COMMON_WRITABLE, DELAY_WRITABLE, DEV1_ADDR, DEV1_DELAY, DEV5_ADDR, DEV5_DELAY,
        DEV9_ADDR3, DEV9_DELAY1, DEV9_DELAY2, DEV9_DELAY3, PIO_ADDR, PIO_DELAY, ROM_DELAY,
        SPD_ADDR, SPD_DELAY, SPU_ADDR, SPU_DELAY, SPU1_ADDR, SPU1_DELAY, SsbBus,
    },
};

const REGISTERS: [(u32, u32); 18] = [
    (0x1f80_1000, u32::MAX),
    (0x1f80_1004, u32::MAX),
    (0x1f80_1008, 0xef1f_ffff),
    (0x1f80_100c, 0xef1f_ffff),
    (0x1f80_1010, 0xef1f_ffff),
    (0x1f80_1014, 0xef1f_ffff),
    (0x1f80_1018, 0xef1f_ffff),
    (0x1f80_101c, 0xef1f_ffff),
    (0x1f80_1020, 0x0003_ffff),
    (0x1f80_1400, u32::MAX),
    (0x1f80_1404, u32::MAX),
    (0x1f80_1408, u32::MAX),
    (0x1f80_140c, u32::MAX),
    (0x1f80_1410, u32::MAX),
    (0x1f80_1414, 0xef1f_ffff),
    (0x1f80_1418, 0xef1f_ffff),
    (0x1f80_141c, 0xef1f_ffff),
    (0x1f80_1420, 0xef1f_ffff),
];

#[test]
fn named_register_map_and_zero_reset_cover_exactly_both_nine_word_banks() {
    let named = [
        SPD_ADDR,
        PIO_ADDR,
        SPD_DELAY,
        DEV1_DELAY,
        ROM_DELAY,
        SPU_DELAY,
        DEV5_DELAY,
        PIO_DELAY,
        COM_DELAY,
        DEV1_ADDR,
        SPU_ADDR,
        DEV5_ADDR,
        SPU1_ADDR,
        DEV9_ADDR3,
        SPU1_DELAY,
        DEV9_DELAY2,
        DEV9_DELAY3,
        DEV9_DELAY1,
    ];
    assert_eq!(named, REGISTERS.map(|(address, _)| address));
    assert_eq!(DELAY_WRITABLE, 0xef1f_ffff);
    assert_eq!(COMMON_WRITABLE, 0x0003_ffff);
    let mut ssbus = SsbBus::default();
    for (index, (address, _)) in REGISTERS.into_iter().enumerate() {
        assert_eq!(ssbus.read(address), Some(0));
        // Individual locations are independent, including equivalent offsets
        // in different banks. Distinct values exercise more than address decode.
        assert!(ssbus.write_masked(address, index as u32 + 1, u32::MAX));
    }
    for (index, (address, _)) in REGISTERS.into_iter().enumerate() {
        assert_eq!(ssbus.read(address), Some(index as u32 + 1));
    }
}

#[test]
fn unknown_unaligned_and_nonphysical_addresses_never_mutate_registers() {
    let mut ssbus = SsbBus::default();
    ssbus.write_masked(SPU_ADDR, 0xbf90_0000, u32::MAX);
    let before = ssbus.clone();
    for address in [
        0,
        SPD_ADDR - 4,
        0x1f80_1024,
        0x1f80_1060,
        0x1f80_13fc,
        0x1f80_1424,
        0x1f80_1450,
        SPU_ADDR + 1,
        SPU_DELAY + 2,
        0xbf80_1404,
        u32::MAX,
    ] {
        assert_eq!(ssbus.read(address), None, "{address:#x}");
        assert!(!ssbus.write_masked(address, u32::MAX, u32::MAX));
        assert_eq!(ssbus, before);
    }
    assert!(ssbus.write_masked(SPU_ADDR, u32::MAX, 0));
    assert_eq!(ssbus, before);
}

#[test]
fn register_masks_follow_sdk_fields_without_fabricating_address_error_or_ready() {
    let mut ssbus = SsbBus::default();
    for (address, expected_mask) in REGISTERS {
        assert!(ssbus.write_masked(address, u32::MAX, u32::MAX));
        assert_eq!(ssbus.read(address), Some(expected_mask), "{address:#x}");
    }
    // ADER28 cannot be asserted by a write. Reserved23:21 stay zero.
    assert_eq!(ssbus.read(SPU_DELAY).unwrap() & 0x10e0_0000, 0);
    ssbus.write_masked(SPU_DELAY, 0x1000_0000, 0xff00_0000);
    assert_eq!(ssbus.read(SPU_DELAY), Some(0x001f_ffff));
    // Selected common-delay fields merge, while the upper reserved bits do not.
    ssbus.write_masked(COM_DELAY, 0, 0xff);
    assert_eq!(ssbus.read(COM_DELAY), Some(0x0003_ff00));
    ssbus.write_masked(COM_DELAY, u32::MAX, 0xff00_0000);
    assert_eq!(ssbus.read(COM_DELAY), Some(0x0003_ff00));
}

#[test]
fn bus_byte_halfword_and_masked_strobes_preserve_unselected_lanes_and_ram_size() {
    let mut memory = Memory::new();
    Bus::write32(&mut memory, 0x1f80_1060, 0x1234_abcd).unwrap();
    Bus::write32(&mut memory, SPU_ADDR, 0xbf90_0000).unwrap();
    Bus::write8(&mut memory, SPU_ADDR + 1, 0x12).unwrap();
    Bus::write16(&mut memory, SPU_ADDR + 2, 0xabcd).unwrap();
    assert_eq!(Bus::read32(&mut memory, SPU_ADDR).unwrap(), 0xabcd_1200);
    Bus::write_masked32(&mut memory, SPU_ADDR, 0xa1b2_c3d4, 0b0101).unwrap();
    assert_eq!(Bus::read32(&mut memory, SPU_ADDR).unwrap(), 0xabb2_12d4);
    assert_eq!(Bus::read8(&mut memory, SPU_ADDR).unwrap(), 0xd4);
    assert_eq!(Bus::read16(&mut memory, SPU_ADDR + 2).unwrap(), 0xabb2);
    Bus::write32(&mut memory, SPU_DELAY, 0x200b_31e1).unwrap();
    Bus::write8(&mut memory, SPU_DELAY + 2, 0xff).unwrap();
    assert_eq!(Bus::read32(&mut memory, SPU_DELAY).unwrap(), 0x201f_31e1);
    Bus::write32(&mut memory, COM_DELAY, u32::MAX).unwrap();
    Bus::write16(&mut memory, COM_DELAY + 2, 0xffff).unwrap();
    assert_eq!(Bus::read32(&mut memory, COM_DELAY).unwrap(), 0x0003_ffff);
    assert_eq!(Bus::read32(&mut memory, 0x1f80_1060).unwrap(), 0x1234_abcd);
    assert!(Bus::write16(&mut memory, SPU_ADDR + 1, 0).is_err());
    assert!(Bus::read32(&mut memory, SPU_ADDR + 2).is_err());
}

#[test]
fn real_r3000a_libsd_configuration_writes_both_spu_bases_and_delays() {
    // Independently assembled equivalent of SDK freesd.c::InitSpu2's SSBUS
    // writes, also the BF801404 frontier seen in the game-owned LIBSD IRX.
    let instructions = [
        0x3c08_bf80, // LUI t0,bf80
        0x3c09_bf90, // LUI t1,bf90
        0xad09_1404, // SW t1,SPU_ADDR(t0)
        0x3529_0800, // ORI t1,t1,0800
        0xad09_140c, // SW t1,SPU1_ADDR(t0)
        0x3c09_200b, // LUI t1,200b
        0x3529_31e1, // ORI t1,t1,31e1
        0xad09_1014, // SW t1,SPU_DELAY(t0)
        0xad09_1414, // SW t1,SPU1_DELAY(t0)
        0x8d02_1404, // LW v0,SPU_ADDR(t0)
        0,
        0xac02_5000, // SW v0,5000(zero)
    ];
    let mut memory = Memory::new();
    for (index, instruction) in instructions.into_iter().enumerate() {
        memory
            .write_u32(0x1c00_1000 + index as u32 * 4, instruction)
            .unwrap();
    }
    let mut cpu = Iop::new(0xa000_1000);
    cpu.status = 0;
    for _ in instructions {
        let outcome = cpu.step(&mut memory);
        assert_eq!(outcome.exception, None);
        assert_eq!(outcome.unsupported, None);
    }
    assert_eq!(memory.read_u32(0x1c00_5000).unwrap(), 0xbf90_0000);
    for (address, value) in [
        (SPU_ADDR, 0xbf90_0000),
        (SPU1_ADDR, 0xbf90_0800),
        (SPU_DELAY, 0x200b_31e1),
        (SPU1_DELAY, 0x200b_31e1),
    ] {
        assert_eq!(Bus::read32(&mut memory, address).unwrap(), value);
    }
}

#[test]
fn configuration_does_not_relocate_peripherals_move_ram_or_assert_interrupts() {
    let mut memory = Memory::new();
    memory.iop_hardware.interrupt_status = 0x20;
    memory.iop_hardware.interrupt_mask = 0x20;
    memory.iop_hardware.interrupt_control = 1;
    memory.load(0x1c00_1234, b"IOP RAM").unwrap();
    Bus::write16(&mut memory, 0x1f90_0000, 0x1357).unwrap();
    Bus::write16(&mut memory, 0x1f90_0002, 0x2468).unwrap();
    let dma = memory.iop_hardware.dma.clone();
    for (address, _) in REGISTERS {
        Bus::write32(&mut memory, address, u32::MAX).unwrap();
    }
    assert_eq!(memory.iop_hardware.interrupt_status, 0x20);
    assert_eq!(memory.iop_hardware.interrupt_mask, 0x20);
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
    assert_eq!(memory.iop_hardware.dma, dma);
    assert_eq!(memory.read(0x1c00_1234, 7).unwrap(), b"IOP RAM");
    assert!(Bus::irq_pending(&memory));
    // SSBUS configuration does not move the independently implemented SPU2.
    // Its actual registers remain at the fixed bus view, including when a
    // different base is stored in the unsupported programmable decoder.
    assert_eq!(Bus::read32(&mut memory, 0x1f90_0000).unwrap(), 0x2468_1357);
    Bus::write32(&mut memory, SPU_ADDR, 0xbf90_0800).unwrap();
    assert_eq!(Bus::read32(&mut memory, 0x1f90_0000).unwrap(), 0x2468_1357);
    for address in [
        0x1f90_0800,
        0x1f80_1c00,
        0x1f80_1800,
        0x1f80_1024,
        0x1f80_1424,
    ] {
        assert!(
            Bus::read32(&mut memory, address).is_err(),
            "unknown device {address:#x}"
        );
        assert!(Bus::write32(&mut memory, address, 0x1234).is_err());
    }
    assert_eq!(memory.iop_hardware.interrupt_status, 0x20);
    assert_eq!(memory.read(0x1c00_1234, 7).unwrap(), b"IOP RAM");
}
