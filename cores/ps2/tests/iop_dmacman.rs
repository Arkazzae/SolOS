use ps2::{
    Memory,
    iop::{Bus, Iop},
    iop_dmacman::{self as dmacman, Error},
};

const DPCR: u32 = 0x1f80_10f0;
const DPCR2: u32 = 0x1f80_1570;
const DPCR3: u32 = 0x1f80_15f0;
const I_CTRL: u32 = 0x1f80_1078;
const DICR: u32 = 0x1f80_10f4;
const DICR2: u32 = 0x1f80_1574;
const BASES: [u32; 13] = [
    0x1f801080, 0x1f801090, 0x1f8010a0, 0x1f8010b0, 0x1f8010c0, 0x1f8010d0, 0x1f8010e0, 0x1f801500,
    0x1f801510, 0x1f801520, 0x1f801530, 0x1f801540, 0x1f801550,
];
fn read(m: &mut Memory, a: u32) -> u32 {
    Bus::read32(m, a).unwrap()
}
fn write(m: &mut Memory, a: u32, v: u32) {
    Bus::write32(m, a, v).unwrap();
}
fn cpu(channel: u32) -> Iop {
    let mut c = Iop::new(0x8000);
    c.r[2] = 0xaabbccdd;
    c.r[4] = channel;
    c.r[29] = 0x2000;
    c.status = 0xabcde041;
    c
}
fn direction(m: &mut Memory, c: &Iop, value: u32) {
    let a = c.r[29].wrapping_add(16);
    let a = if (0x80000000..=0xbfffffff).contains(&a) {
        a & 0x1fffffff
    } else {
        a
    };
    write(m, a, value);
}

#[test]
fn slice_programs_each_actual_channel_without_starting_or_changing_tadr() {
    for (channel, &base) in BASES.iter().enumerate().filter(|&(i, _)| i != 6) {
        let mut m = Memory::new();
        let mut c = cpu(channel as u32);
        c.r[5] = 0xa0200300;
        c.r[6] = 0x10040;
        c.r[7] = 0x10002;
        direction(&mut m, &c, 1);
        write(&mut m, base + 12, 0x1000);
        let before = m.iop_hardware.dma.clone();
        let status = c.status;
        dmacman::invoke(28, &mut c, &mut m).unwrap();
        assert_eq!(c.r[2], 1);
        assert_eq!(c.status, status);
        assert_eq!(
            (
                read(&mut m, base),
                read(&mut m, base + 4),
                read(&mut m, base + 8),
                read(&mut m, base + 12)
            ),
            (0x200300, 0x20040, 0x201, 0x1000)
        );
        for other in 0..13 {
            if other != channel {
                assert_eq!(m.iop_hardware.dma.channels[other], before.channels[other]);
            }
        }
        assert_eq!(read(&mut m, 0x1f801578), 0);
        assert_eq!(read(&mut m, DICR), 0);
        assert_eq!(read(&mut m, DICR2), 0);
    }
}

#[test]
fn slice_invalid_channels_return_zero_without_reading_unused_stack() {
    for channel in [6, 13, 14, 15, 67, 85, u32::MAX] {
        let mut m = Memory::new();
        let before = m.iop_hardware.dma.clone();
        let mut c = cpu(channel);
        c.r[29] = 0x1e000000;
        dmacman::invoke(28, &mut c, &mut m).unwrap();
        assert_eq!(c.r[2], 0);
        assert_eq!(m.iop_hardware.dma, before);
    }
}

#[test]
fn slice_stack_fault_precedes_all_dma_register_mutation() {
    let mut m = Memory::new();
    let before = m.iop_hardware.dma.clone();
    let mut c = cpu(11);
    c.r[29] = 0x1e000000;
    let registers = c.r;
    let status = c.status;
    assert!(matches!(
        dmacman::invoke(28, &mut c, &mut m),
        Err(Error::Memory(_))
    ));
    assert_eq!(m.iop_hardware.dma, before);
    assert_eq!(c.r, registers);
    assert_eq!(c.status, status);
}

#[test]
fn slice_reads_fifth_o32_argument_through_real_ram_and_kseg_aliases() {
    for sp in [0x2000, 0x80200000, 0xa0200000, 0x602000] {
        let mut m = Memory::new();
        let mut c = cpu(12);
        c.r[29] = sp;
        direction(&mut m, &c, 0);
        c.r[5] = 0x80004000;
        c.r[6] = 4;
        c.r[7] = 7;
        dmacman::invoke(28, &mut c, &mut m).unwrap();
        assert_eq!(read(&mut m, BASES[12]), 0x4000);
        assert_eq!(read(&mut m, BASES[12] + 8), 0x40000200);
        assert_eq!(c.r[2], 1);
    }
}

#[test]
fn slice_preserves_primary_original_direction_test_and_zero_count() {
    for (dir, expected) in [
        (0, 0x40000200),
        (1, 0x201),
        (2, 0x200),
        (3, 0x201),
        (u32::MAX, 0x201),
    ] {
        let mut m = Memory::new();
        let mut c = cpu(11);
        direction(&mut m, &c, dir);
        dmacman::invoke(28, &mut c, &mut m).unwrap();
        assert_eq!(read(&mut m, BASES[11] + 8), expected);
        assert_eq!(read(&mut m, BASES[11] + 4), 0);
        assert_eq!(m.iop_hardware.dma.remaining(11), 0);
    }
}

#[test]
fn start_sets_real_str_on_all_mapped_channels_and_preserves_other_state() {
    for (channel, &base) in BASES.iter().enumerate() {
        let mut m = Memory::new();
        let mut c = cpu(channel as u32);
        let before_regs = c.r;
        let status = c.status;
        write(&mut m, base, 0x5000);
        write(&mut m, base + 4, 0x20004);
        write(&mut m, base + 8, 0x40000200);
        write(&mut m, base + 12, 0x6000);
        dmacman::invoke(32, &mut c, &mut m).unwrap();
        assert_eq!(read(&mut m, base + 8), 0x41000200);
        assert_eq!(read(&mut m, base), 0x5000);
        assert_eq!(read(&mut m, base + 4), 0x20004);
        assert_eq!(read(&mut m, base + 12), 0x6000);
        assert_eq!(c.r, before_regs);
        assert_eq!(c.status, status);
        assert_eq!(read(&mut m, 0x1f801578), 0);
        assert_eq!(read(&mut m, DICR), 0);
    }
}

#[test]
fn start_unknown_or_priority_only_aliases_are_primary_noops() {
    for channel in [13, 14, 15, 16, 67, 85, u32::MAX] {
        let mut m = Memory::new();
        let before = m.iop_hardware.dma.clone();
        let mut c = cpu(channel);
        let registers = c.r;
        dmacman::invoke(32, &mut c, &mut m).unwrap();
        assert_eq!(m.iop_hardware.dma, before);
        assert_eq!(c.r, registers);
    }
}

#[test]
fn priority_enable_disable_touch_only_the_documented_nibble() {
    let fields = [
        (0, DPCR, 0),
        (1, DPCR, 4),
        (2, DPCR, 8),
        (3, DPCR, 12),
        (4, DPCR, 16),
        (5, DPCR, 20),
        (6, DPCR, 24),
        (7, DPCR2, 0),
        (8, DPCR2, 4),
        (9, DPCR2, 8),
        (10, DPCR2, 12),
        (11, DPCR2, 16),
        (12, DPCR2, 20),
        (13, DPCR3, 0),
        (14, DPCR3, 4),
        (15, DPCR3, 8),
        (85, DPCR2, 24),
    ];
    for (channel, address, shift) in fields {
        let mut m = Memory::new();
        let mut c = cpu(channel);
        c.r[5] = 0xabcdef0a;
        let status = c.status;
        let registers = c.r;
        write(&mut m, address, 0x12345678);
        write(&mut m, I_CTRL, 1);
        dmacman::invoke(33, &mut c, &mut m).unwrap();
        let priority = (0x12345678 & !(7 << shift)) | (2 << shift);
        assert_eq!(read(&mut m, address), priority);
        dmacman::invoke(34, &mut c, &mut m).unwrap();
        assert_eq!(read(&mut m, address), priority | (8 << shift));
        dmacman::invoke(35, &mut c, &mut m).unwrap();
        assert_eq!(read(&mut m, address), priority & !(8 << shift));
        assert_eq!(m.iop_hardware.interrupt_control, 1);
        assert_eq!(c.status, status);
        assert_eq!(c.r, registers);
    }
}

#[test]
fn cpu_priority_alias_has_no_enable_disable_operation() {
    let mut m = Memory::new();
    let mut c = cpu(67);
    c.r[5] = 5;
    write(&mut m, DPCR, 0x92345678);
    dmacman::invoke(33, &mut c, &mut m).unwrap();
    assert_eq!(read(&mut m, DPCR), 0xd2345678);
    let before = m.iop_hardware.dma.clone();
    dmacman::invoke(34, &mut c, &mut m).unwrap();
    dmacman::invoke(35, &mut c, &mut m).unwrap();
    assert_eq!(m.iop_hardware.dma, before);
}

#[test]
fn critical_rmw_preserves_disabled_interrupts_and_pending_irq_bits() {
    let mut m = Memory::new();
    let mut c = cpu(11);
    c.r[5] = 7;
    write(&mut m, I_CTRL, 0);
    m.iop_hardware.interrupt_status = 0x40008;
    m.iop_hardware.interrupt_mask = 0xffffffff;
    for ordinal in [33, 34, 35] {
        dmacman::invoke(ordinal, &mut c, &mut m).unwrap();
        assert_eq!(m.iop_hardware.interrupt_control, 0);
        assert_eq!(m.iop_hardware.interrupt_status, 0x40008);
        assert_eq!(c.status, 0xabcde041);
    }
}

#[test]
fn unknown_priority_channel_does_not_change_a_neighbor_or_interrupt_state() {
    for channel in [16, 66, 68, 84, 86, u32::MAX] {
        let mut m = Memory::new();
        let before = m.iop_hardware.dma.clone();
        let mut c = cpu(channel);
        write(&mut m, I_CTRL, 1);
        for ordinal in [33, 34, 35] {
            dmacman::invoke(ordinal, &mut c, &mut m).unwrap();
            assert_eq!(m.iop_hardware.dma, before);
            assert_eq!(m.iop_hardware.interrupt_control, 1);
        }
    }
}

#[test]
fn enabled_spu2_requests_with_an_unconfigured_transfer_mode_do_not_fake_progress() {
    for channel in [4, 7] {
        let mut m = Memory::new();
        let mut c = cpu(channel);
        c.r[5] = 0x8000;
        c.r[6] = 4;
        c.r[7] = 2;
        direction(&mut m, &c, 1);
        write(&mut m, 0x1f801578, 1);
        write(&mut m, 0x1f80157c, 1);
        write(&mut m, DICR, 1 << 23);
        write(&mut m, DICR2, 0x003f0000);
        dmacman::invoke(28, &mut c, &mut m).unwrap();
        dmacman::invoke(34, &mut c, &mut m).unwrap();
        dmacman::invoke(32, &mut c, &mut m).unwrap();
        let before = m.iop_hardware.dma.channels[channel as usize];
        m.advance(1);
        assert!(matches!(
            m.device_error,
            Some(ps2::MemoryError::Device { reason, .. })
                if reason.starts_with("unsupported SPU2 operation")
        ));
        assert_eq!(m.iop_hardware.dma.channels[channel as usize], before);
        assert_eq!(read(&mut m, DICR) & 0x7f000000, 0);
        assert_eq!(read(&mut m, DICR2) & 0x3f000000, 0);
        assert_eq!(m.iop_hardware.interrupt_status & 8, 0);
    }
}

#[test]
fn disabled_unsupported_request_stays_armed_until_its_channel_is_enabled() {
    let mut m = Memory::new();
    let mut c = cpu(7);
    write(&mut m, 0x1f801578, 1);
    direction(&mut m, &c, 1);
    c.r[5] = 0x8000;
    c.r[6] = 4;
    c.r[7] = 1;
    dmacman::invoke(28, &mut c, &mut m).unwrap();
    dmacman::invoke(32, &mut c, &mut m).unwrap();
    m.advance(1);
    assert_eq!(m.device_error, None);
    assert_ne!(read(&mut m, BASES[7] + 8) & (1 << 24), 0);
    dmacman::invoke(34, &mut c, &mut m).unwrap();
    m.advance(1);
    assert!(m.device_error.is_some());
    assert_ne!(read(&mut m, BASES[7] + 8) & (1 << 24), 0);
}

#[test]
fn unknown_ordinal_is_atomic_and_does_not_read_stack_or_i_ctrl() {
    let mut m = Memory::new();
    write(&mut m, I_CTRL, 1);
    let before = m.iop_hardware.dma.clone();
    let mut c = cpu(11);
    c.r[29] = 0x1e000000;
    let registers = c.r;
    assert_eq!(
        dmacman::invoke(31, &mut c, &mut m),
        Err(Error::UnsupportedOrdinal(31))
    );
    assert_eq!(m.iop_hardware.dma, before);
    assert_eq!(m.iop_hardware.interrupt_control, 1);
    assert_eq!(c.r, registers);
}
