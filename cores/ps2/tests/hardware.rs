use ps2::Memory;
use ps2::hardware::Hardware;

#[test]
fn bus_clock_prescalers_enable_and_w1c_counter_flags_drive_intc() {
    for (source, divisor) in [(0, 2), (1, 32), (2, 512)] {
        let mut bus = Memory::new();
        bus.write_u32(0x1000_0020, 3).unwrap();
        bus.write_u32(0x1000_0010, 0x180 | source).unwrap();
        bus.write_u32(0x1000_f010, 1 << 9).unwrap();
        bus.advance(divisor * 3 - 1);
        assert_eq!(bus.read_u32(0x1000_0000).unwrap(), 2);
        assert_eq!(bus.hardware.irq_lines(), 0);
        bus.advance(1);
        assert_eq!(bus.read_u32(0x1000_0000).unwrap(), 3);
        assert_eq!(bus.read_u32(0x1000_0010).unwrap() & 0x400, 0x400);
        assert_eq!(bus.hardware.irq_lines(), 1 << 10);
        // Acknowledge INTC and the independent reached flag.
        bus.write_u32(0x1000_f000, 1 << 9).unwrap();
        bus.write_u32(0x1000_0010, 0x580 | source).unwrap();
        assert_eq!(bus.hardware.irq_lines(), 0);
        assert_eq!(bus.read_u32(0x1000_0010).unwrap() & 0x400, 0);
    }
}

#[test]
fn timer_zero_return_overflow_and_blank_gate_have_real_state() {
    let mut hw = Hardware::default();
    hw.write(0x1000_0020, 3).unwrap();
    hw.write(0x1000_0010, 0x1c0).unwrap();
    hw.advance(14);
    assert_eq!(hw.timers[0].count, 1); // 7 ticks modulo compare=3.
    hw.write(0x1000_0800, 0xffff).unwrap();
    hw.write(0x1000_0810, 0x280).unwrap();
    hw.advance(2);
    assert_eq!(hw.timers[1].count, 0);
    assert_eq!(hw.timers[1].mode & 0x800, 0x800);
    // Count only while vblank gate is low.
    hw.write(0x1000_1010, 0x8c).unwrap();
    hw.advance(4);
    assert_eq!(hw.timers[2].count, 2);
    hw.blank(true, true);
    hw.advance(4);
    assert_eq!(hw.timers[2].count, 2);
    hw.blank(true, false);
    hw.advance(4);
    assert_eq!(hw.timers[2].count, 4);
    assert_eq!(hw.intc_stat & 12, 12);
}

#[test]
fn scratchpad_dma_waits_for_enable_wraps_and_raises_only_real_completion() {
    let mut bus = Memory::new();
    let a = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210u128;
    bus.write_u128(0x1000, a).unwrap();
    bus.write_u128(0x1010, !a).unwrap();
    bus.write_u32(0x1000_d410, 0x1000).unwrap();
    bus.write_u32(0x1000_d420, 2).unwrap();
    bus.write_u32(0x1000_d480, 0x3ff0).unwrap();
    bus.write_u32(0x1000_d400, 0x101).unwrap();
    assert_eq!(bus.read_u128(0x7000_3ff0).unwrap(), 0);
    bus.write_u32(0x1000_e010, 1 << 25).unwrap(); // Toggle DMA9 interrupt mask.
    bus.write_u32(0x1000_e000, 1).unwrap();
    assert_eq!(bus.read_u128(0x7000_3ff0).unwrap(), a);
    assert_eq!(bus.read_u128(0x7000_0000).unwrap(), !a);
    assert_eq!(bus.read_u32(0x1000_d480).unwrap(), 0x10);
    assert_eq!(bus.hardware.irq_lines(), 1 << 11);
    assert_eq!(bus.read_u32(0x1000_d400).unwrap() & 0x100, 0);
    bus.write_u32(0x1000_e010, 1 << 9).unwrap();
    assert_eq!(bus.hardware.irq_lines(), 0);
    bus.write_u32(0x1000_d010, 0x2000).unwrap();
    bus.write_u32(0x1000_d020, 2).unwrap();
    bus.write_u32(0x1000_d080, 0x3ff0).unwrap();
    bus.write_u32(0x1000_d000, 0x100).unwrap();
    assert_eq!(bus.read_u128(0x2000).unwrap(), a);
    assert_eq!(bus.read_u128(0x2010).unwrap(), !a);
}

#[test]
fn iop_and_vector_unit_storage_have_independent_hardware_mirrors() {
    let mut memory = Memory::new();
    memory.write_u32(0x1c00_0100, 0x1234).unwrap();
    for address in [0x1c20_0100, 0x1c40_0100, 0xbc60_0100] {
        assert_eq!(memory.read_u32(address).unwrap(), 0x1234);
    }
    memory.write_u128(0x1100_4000, u128::MAX).unwrap();
    assert_eq!(memory.read_u128(0x1100_7000).unwrap(), u128::MAX);
    assert_eq!(memory.read_u128(0x1100_0000).unwrap(), 0);
    assert_eq!(memory.read_u128(0x1100_c000).unwrap(), 0);
    assert_eq!(memory.read_u128(0).unwrap(), 0);
}

#[test]
fn bytes_and_halfwords_reach_the_part_of_the_register_they_address() {
    let mut bus = Memory::new();
    // The VIF1 channel's QWC: a halfword store and a byte load.
    bus.write_u32(0x1000_9020, 0x1234_5678).unwrap();
    assert_eq!(bus.read_u8(0x1000_9020).unwrap(), 0x78);
    assert_eq!(bus.read_u16(0x1000_9020).unwrap(), 0x5678);
    // Only the low half of a channel's QWC is stored: the rest of the register reads as zero.
    assert_eq!(bus.read_u32(0x1000_9020).unwrap(), 0x5678);
    bus.write_u8(0x1000_9021, 0x9a).unwrap();
    assert_eq!(bus.read_u32(0x1000_9020).unwrap(), 0x9a78);
    bus.write_u16(0x1000_9020, 0x0102).unwrap();
    assert_eq!(bus.read_u32(0x1000_9020).unwrap(), 0x0102);
    // A byte at a register's fourth byte or past the first word of its 16 bytes is no register.
    bus.read_u8(0x1000_9024).unwrap_err();
    bus.write_u8(0x1000_9028, 1).unwrap_err();
    // Neither are the FIFOs and the GS.
    bus.read_u8(0x1000_4000).unwrap_err();
    bus.write_u16(0x1200_0000, 0).unwrap_err();
}

#[test]
fn narrow_writes_to_registers_that_act_on_ones_see_zeros_elsewhere() {
    let mut bus = Memory::new();
    // D_STAT: the low half clears the flags written as 1, the high half toggles the masks.
    bus.hardware.dma_stat = 0x0003_0007;
    bus.write_u8(0x1000_e010, 0x02).unwrap();
    assert_eq!(bus.hardware.dma_stat, 0x0003_0005);
    bus.write_u8(0x1000_e012, 0x01).unwrap();
    assert_eq!(bus.hardware.dma_stat, 0x0002_0005);
    // INTC_STAT likewise: a byte clears only the flags in that byte.
    bus.hardware.intc_stat = 0x0301;
    bus.write_u8(0x1000_f001, 0x01).unwrap();
    assert_eq!(bus.hardware.intc_stat, 0x0201);
    // A counter's mode merges, but a halfword that stores its low bits does not clear the flags
    // above them.
    bus.write_u32(0x1000_0020, 3).unwrap();
    bus.write_u32(0x1000_0010, 0x180).unwrap();
    bus.advance(2 * 4);
    assert_eq!(bus.read_u32(0x1000_0010).unwrap() & 0xc00, 0x400);
    bus.write_u8(0x1000_0010, 0x81).unwrap();
    assert_eq!(bus.read_u32(0x1000_0010).unwrap(), 0x581);
    bus.write_u8(0x1000_0011, 0x04).unwrap();
    assert_eq!(bus.read_u32(0x1000_0010).unwrap() & 0xc00, 0);
}
