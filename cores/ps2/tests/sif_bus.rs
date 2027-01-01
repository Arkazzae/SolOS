use ps2::Memory;

const CTRL: u32 = 0x1000_e000;
const STAT: u32 = 0x1000_e010;
const RX: u32 = 0x1000_c000;
const TX: u32 = 0x1000_c400;

fn tag(qwc: u32, id: u32, address: u32, irq: bool) -> u128 {
    u128::from(qwc | id << 28 | u32::from(irq) << 31) | u128::from(address) << 32
}

#[test]
fn empty_sif_receive_waits_for_real_words_without_changing_completion_or_flags() {
    let mut bus = Memory::new();
    bus.write_u32(CTRL, 1).unwrap();
    bus.write_u32(RX, 0x184).unwrap();
    bus.advance(100);
    assert_eq!(bus.hardware.dma[5].chcr, 0x184);
    assert_eq!(bus.hardware.dma_stat & (1 << 5), 0);
    assert_eq!(bus.read_u32(0x1000_f230).unwrap(), 0);
}

#[test]
fn fixed_direction_sif_channels_ignore_the_programmed_dir_bit() {
    // TGE/SBIOS starts SIF1 with CHCR=0x184 (DIR=0). SIF0 and SIF1 have
    // fixed physical directions; DIR is meaningful on bidirectional devices.
    for dir in 0..=1 {
        let mut bus = Memory::new();
        bus.write_u128(0x3000, 0x1234).unwrap();
        bus.write_u32(CTRL, 1).unwrap();
        bus.write_u32(TX + 0x10, 0x3000).unwrap();
        bus.write_u32(TX + 0x20, 1).unwrap();
        bus.write_u32(TX, 0x100 | dir).unwrap();
        assert_eq!(bus.sif.fifo[1].pop_quad(), Some(0x1234));
        bus.sif.fifo[0].push_quad(0x5678).unwrap();
        bus.write_u32(RX + 0x10, 0x4000).unwrap();
        bus.write_u32(RX + 0x20, 1).unwrap();
        bus.write_u32(RX, 0x100 | dir).unwrap();
        assert_eq!(bus.read_u128(0x4000).unwrap(), 0x5678);
    }
}

#[test]
fn source_fifo_backpressure_retains_qwc_and_completes_only_after_data_acceptance() {
    let mut bus = Memory::new();
    for index in 0..80 {
        bus.write_u128(0x1000 + index * 16, u128::from(index) | 0xaaaa << 64)
            .unwrap();
    }
    bus.write_u32(TX + 0x10, 0x1000).unwrap();
    bus.write_u32(TX + 0x20, 80).unwrap();
    bus.write_u32(TX, 0x101).unwrap();
    assert!(bus.sif.fifo[1].is_empty()); // DMAE still clear.
    bus.write_u32(CTRL, 1).unwrap();
    assert_eq!(bus.sif.fifo[1].len(), 128);
    assert_eq!(bus.hardware.dma[6].qwc, 48);
    assert_ne!(bus.hardware.dma[6].chcr & 0x100, 0);
    assert_eq!(bus.hardware.dma_stat & (1 << 6), 0);
    for index in 0u32..32 {
        assert_eq!(bus.sif.fifo[1].pop_quad().unwrap() as u32, index);
    }
    bus.advance(1);
    assert_eq!(bus.hardware.dma[6].qwc, 16);
    for index in 32..64 {
        assert_eq!(bus.sif.fifo[1].pop_quad().unwrap() as u32, index);
    }
    bus.advance(1);
    assert_eq!(bus.hardware.dma[6].qwc, 0);
    assert_eq!(bus.hardware.dma[6].madr, 0x1500);
    assert_eq!(bus.hardware.dma[6].chcr & 0x100, 0);
    assert_ne!(bus.hardware.dma_stat & (1 << 6), 0);
    // Source completion means acceptance by the link, not an IOP RPC reply.
    assert_eq!(bus.sif.fifo[1].len(), 64);
    for index in 64..80 {
        assert_eq!(bus.sif.fifo[1].pop_quad().unwrap() as u32, index);
    }
}

#[test]
fn source_chain_forwards_upper_tag_data_as_two_words_without_quad_padding() {
    let mut bus = Memory::new();
    bus.write_u128(
        0x2000,
        tag(1, 7, 0, false) | (0x1122_3344_5566_7788u128 << 64),
    )
    .unwrap();
    let payload = 0x1234_5678_1234_5678_abcd_ef01_abcd_ef01;
    bus.write_u128(0x2010, payload).unwrap();
    bus.write_u32(TX + 0x30, 0x2000).unwrap();
    bus.write_u32(CTRL, 1).unwrap();
    bus.write_u32(TX, 0x145).unwrap();
    let mut words = [0; 6];
    bus.sif.fifo[1].read(&mut words).unwrap();
    assert_eq!(
        words,
        [
            0x5566_7788,
            0x1122_3344,
            0xabcd_ef01,
            0xabcd_ef01,
            0x1234_5678,
            0x1234_5678
        ]
    );
    assert_eq!(bus.hardware.dma[6].chcr & 0x100, 0);
    assert_eq!(bus.hardware.dma[6].tadr, 0x2020);
}

#[test]
fn destination_chain_uses_fifo_addresses_and_raises_irq_after_terminal_payload() {
    let mut bus = Memory::new();
    let first = 0x1111_2222_3333_4444_5555_6666_7777_8888;
    let second = !first;
    for data in [
        tag(1, 1, 0x3000, false),
        first,
        tag(1, 7, 0x8000_3ff0, false),
    ] {
        bus.sif.fifo[0].push_quad(data).unwrap();
    }
    bus.write_u32(STAT, 1 << 21).unwrap();
    bus.write_u32(CTRL, 1).unwrap();
    bus.write_u32(RX, 0x184).unwrap();
    assert_eq!(bus.read_u128(0x3000).unwrap(), first);
    assert_eq!(bus.hardware.dma[5].qwc, 1);
    assert_eq!(bus.hardware.dma_stat & (1 << 5), 0);
    assert_ne!(bus.hardware.dma[5].chcr & 0x100, 0);
    bus.sif.fifo[0].push_quad(second).unwrap();
    bus.advance(1);
    assert_eq!(bus.read_u128(0x7000_3ff0).unwrap(), second);
    assert_eq!(bus.hardware.dma[5].chcr & 0x100, 0);
    assert_eq!(bus.hardware.irq_lines(), 1 << 11);
    bus.write_u32(STAT, 1 << 5).unwrap();
    assert_eq!(bus.hardware.irq_lines(), 0);
}

#[test]
fn partial_tags_wait_and_tie_stops_after_irq_tag_even_without_end_id() {
    let mut bus = Memory::new();
    bus.sif.fifo[0].write(&[0x9000_0001, 0x4000, 0]).unwrap();
    bus.write_u32(CTRL, 1).unwrap();
    bus.write_u32(RX, 0x184).unwrap();
    assert_eq!(bus.sif.fifo[0].len(), 3);
    assert_eq!(bus.hardware.dma[5].madr, 0);
    bus.sif.fifo[0].push_word(0).unwrap();
    bus.advance(1);
    assert!(bus.sif.fifo[0].is_empty());
    assert_eq!(bus.hardware.dma[5].qwc, 1);
    bus.sif.fifo[0].push_quad(0xabcd).unwrap();
    bus.advance(1);
    assert_eq!(bus.read_u128(0x4000).unwrap(), 0xabcd);
    assert_eq!(bus.hardware.dma[5].chcr & 0x100, 0);
}

#[test]
fn faulting_destination_preserves_payload_and_outstanding_channel_state() {
    let mut bus = Memory::new();
    bus.write_u32(CTRL, 1).unwrap();
    bus.write_u32(RX + 0x10, 0x0380_0000).unwrap();
    bus.write_u32(RX + 0x20, 1).unwrap();
    bus.write_u32(RX, 0x100).unwrap(); // Wait before the word arrives.
    bus.sif.fifo[0].push_quad(0x9876).unwrap();
    bus.advance(1);
    assert!(bus.device_error.is_some());
    assert_eq!(bus.sif.fifo[0].peek_quad(), Some(0x9876));
    assert_eq!(bus.hardware.dma[5].qwc, 1);
    assert_eq!(bus.hardware.dma[5].madr, 0x0380_0000);
    assert_eq!(bus.hardware.dma_stat & (1 << 5), 0);
}

#[test]
fn cnts_updates_stall_address_from_real_received_bytes() {
    let mut bus = Memory::new();
    bus.sif.fifo[0].push_quad(tag(1, 0, 0x5000, true)).unwrap();
    bus.write_u32(CTRL, 0x11).unwrap(); // STS=SIF0.
    bus.write_u32(RX, 0x184).unwrap();
    assert_eq!(bus.read_u32(0x1000_e060).unwrap(), 0x5000);
    bus.sif.fifo[0].push_quad(0x55).unwrap();
    bus.advance(1);
    assert_eq!(bus.read_u32(0x1000_e060).unwrap(), 0x5010);
    assert_eq!(bus.hardware.dma[5].chcr & 0x100, 0);
}

#[test]
fn unsupported_priority_control_is_rejected_before_consuming_or_forwarding_a_tag() {
    for pce in [1u128, 2, 3] {
        let mut rx = Memory::new();
        let raw = tag(1, 7, 0x3000, false) | pce << 26;
        rx.sif.fifo[0].push_quad(raw).unwrap();
        rx.write_u32(CTRL, 1).unwrap();
        assert!(rx.write_u32(RX, 0x184).is_err());
        assert_eq!(rx.sif.fifo[0].peek_quad(), Some(raw));
        assert_eq!(rx.hardware.dma[5].qwc, 0);
        assert_eq!(rx.hardware.dma[5].madr, 0);

        let mut tx = Memory::new();
        tx.write_u128(0x2000, raw | 0x1234 << 64).unwrap();
        tx.write_u32(TX + 0x30, 0x2000).unwrap();
        tx.write_u32(CTRL, 1).unwrap();
        assert!(tx.write_u32(TX, 0x145).is_err());
        assert!(tx.sif.fifo[1].is_empty());
        assert_eq!(tx.hardware.dma[6].tadr, 0x2000);
        assert_eq!(tx.hardware.dma[6].qwc, 0);
    }
}

#[test]
fn refs_source_waits_for_stadr_and_acknowledging_sis_does_not_release_the_limit() {
    let mut bus = Memory::new();
    bus.write_u128(0x2000, tag(2, 4, 0x3000, false)).unwrap();
    bus.write_u128(0x2010, tag(0, 7, 0, false)).unwrap();
    bus.write_u128(0x3000, 0x1122).unwrap();
    bus.write_u128(0x3010, 0x3344).unwrap();
    bus.write_u32(TX + 0x30, 0x2000).unwrap();
    bus.write_u32(STAT, 1 << 29).unwrap();
    bus.write_u32(CTRL, 0xc1).unwrap(); // STD=SIF1, DMAE=1.
    bus.write_u32(TX, 0x105).unwrap();
    assert_eq!(bus.hardware.dma[6].qwc, 2);
    assert!(bus.sif.fifo[1].is_empty());
    assert_eq!(bus.hardware.irq_lines(), 1 << 11);
    bus.write_u32(STAT, 1 << 13).unwrap();
    bus.advance(1);
    assert_eq!(bus.hardware.dma[6].qwc, 2);
    assert!(bus.sif.fifo[1].is_empty());
    bus.write_u32(0x1000_e060, 0x3010).unwrap();
    bus.advance(1);
    assert_eq!(bus.sif.fifo[1].pop_quad(), Some(0x1122));
    assert_eq!(bus.hardware.dma[6].qwc, 1);
    bus.write_u32(0x1000_e060, 0x3020).unwrap();
    bus.advance(1);
    assert_eq!(bus.sif.fifo[1].pop_quad(), Some(0x3344));
    assert_eq!(bus.hardware.dma[6].chcr & 0x100, 0);
    assert_ne!(bus.hardware.dma_stat & (1 << 6), 0);
}

#[test]
fn a_late_dma_fault_preserves_progress_already_committed_to_ram_or_fifo() {
    let mut rx = Memory::new();
    rx.sif.fifo[0].push_quad(0x11).unwrap();
    rx.sif.fifo[0].push_quad(0x22).unwrap();
    rx.write_u32(CTRL, 1).unwrap();
    rx.write_u32(RX + 0x10, 0x01ff_fff0).unwrap();
    rx.write_u32(RX + 0x20, 2).unwrap();
    assert!(rx.write_u32(RX, 0x100).is_err());
    assert_eq!(rx.read_u128(0x01ff_fff0).unwrap(), 0x11);
    assert_eq!(rx.sif.fifo[0].peek_quad(), Some(0x22));
    assert_eq!(rx.hardware.dma[5].madr, 0x0200_0000);
    assert_eq!(rx.hardware.dma[5].qwc, 1);
    assert_ne!(rx.hardware.dma[5].chcr & 0x100, 0);

    let mut tx = Memory::new();
    tx.write_u128(0x01ff_fff0, 0x33).unwrap();
    tx.write_u32(CTRL, 1).unwrap();
    tx.write_u32(TX + 0x10, 0x01ff_fff0).unwrap();
    tx.write_u32(TX + 0x20, 2).unwrap();
    assert!(tx.write_u32(TX, 0x101).is_err());
    assert_eq!(tx.sif.fifo[1].pop_quad(), Some(0x33));
    assert!(tx.sif.fifo[1].is_empty());
    assert_eq!(tx.hardware.dma[6].madr, 0x0200_0000);
    assert_eq!(tx.hardware.dma[6].qwc, 1);
}

#[test]
fn resuming_a_terminal_source_payload_does_not_read_a_spurious_next_tag() {
    let mut bus = Memory::new();
    bus.write_u128(0x2000, tag(40, 7, 0, false)).unwrap();
    for index in 0..40 {
        bus.write_u128(0x2010 + index * 16, u128::from(index))
            .unwrap();
    }
    bus.write_u32(TX + 0x30, 0x2000).unwrap();
    bus.write_u32(CTRL, 1).unwrap();
    bus.write_u32(TX, 0x105).unwrap();
    assert_eq!(bus.hardware.dma[6].qwc, 8);
    let paused = bus.hardware.dma[6].chcr & !0x100;
    bus.write_u32(TX, paused).unwrap();
    for index in 0u32..32 {
        assert_eq!(bus.sif.fifo[1].pop_quad(), Some(u128::from(index)));
    }
    bus.write_u32(TX, paused | 0x100).unwrap();
    assert_eq!(bus.hardware.dma[6].chcr & 0x100, 0);
    assert_eq!(bus.hardware.dma[6].qwc, 0);
    assert_eq!(bus.hardware.dma[6].tadr, 0x2290);
    for index in 32u32..40 {
        assert_eq!(bus.sif.fifo[1].pop_quad(), Some(u128::from(index)));
    }
    assert!(bus.sif.fifo[1].is_empty());
}

fn iop_write(bus: &mut Memory, address: u32, value: u32) {
    ps2::iop::Bus::write32(bus, address, value).unwrap();
}

fn enable_iop_sif(bus: &mut Memory) {
    iop_write(bus, 0x1f80_1570, (8 << 8) | (8 << 12)); // DMA9/10 enables.
    iop_write(bus, 0x1f80_1578, 1); // DMACEN.
    iop_write(bus, 0x1f80_157c, 1); // DMA IRQ output enabled.
    iop_write(bus, 0x1f80_10f4, 1 << 23); // Master interrupt enable.
    iop_write(bus, 0x1f80_1574, (1 << 18) | (1 << 19));
    iop_write(bus, 0x1f80_1074, 1 << 3);
    iop_write(bus, 0x1f80_1078, 1);
}

#[test]
fn real_ee_to_iop_register_transfer_works_in_both_channel_start_orders() {
    for iop_first in [false, true] {
        let mut bus = Memory::new();
        enable_iop_sif(&mut bus);
        bus.write_u32(CTRL, 1).unwrap();
        bus.write_u32(STAT, 1 << 22).unwrap();
        // The IOP destination tag occupies a complete QW of the stream.
        bus.write_u128(0x8000, 0x0000_0004_8000_4000).unwrap();
        let payload = 0x1234_5678_9abc_def0_0123_4567_89ab_cdef;
        bus.write_u128(0x8010, payload).unwrap();
        bus.write_u32(TX + 0x10, 0x8000).unwrap();
        bus.write_u32(TX + 0x20, 2).unwrap();
        if iop_first {
            iop_write(&mut bus, 0x1f80_1538, 0x4100_0300);
            bus.advance(1);
            assert_ne!(bus.iop_hardware.dma.channels[10].chcr & (1 << 24), 0);
        }
        bus.write_u32(TX, 0x101).unwrap();
        assert_eq!(bus.read_u128(0x1c00_4000).unwrap(), 0);
        assert_ne!(bus.hardware.dma_stat & (1 << 6), 0);
        if !iop_first {
            assert_eq!(bus.sif.fifo[1].len(), 8);
            iop_write(&mut bus, 0x1f80_1538, 0x4100_0300);
        }
        bus.advance(1);
        assert_eq!(bus.device_error, None);
        assert_eq!(bus.read_u128(0x1c00_4000).unwrap(), payload);
        assert_eq!(bus.iop_hardware.dma.channels[10].chcr & (1 << 24), 0);
        assert_eq!(bus.iop_hardware.dma.channels[10].madr, 0x4010);
        assert!(bus.sif.fifo[1].is_empty());
        let dicr2 = ps2::iop::Bus::read32(&mut bus, 0x1f80_1574).unwrap();
        assert_ne!(dicr2 & (1 << 27), 0);
        assert_ne!(bus.iop_hardware.interrupt_status & (1 << 3), 0);
        assert!(ps2::iop::Bus::irq_pending(&bus));
        assert_eq!(bus.hardware.irq_lines(), 1 << 11);
        assert_eq!(bus.read_u32(0x1000_f230).unwrap(), 0); // No fabricated RPC-ready flag.
    }
}

#[test]
fn iop_to_ee_sdk_chain_transports_short_packets_and_real_latch_tail_in_both_orders() {
    for count in [1u32, 4, 6] {
        for ee_first in [false, true] {
            let mut bus = Memory::new();
            enable_iop_sif(&mut bus);
            bus.write_u32(CTRL, 1).unwrap();
            bus.write_u32(STAT, 1 << 21).unwrap();
            let qwc = count.div_ceil(4);
            for (index, word) in [
                0x8000_2000,
                count,
                0x9000_0000 | qwc,
                0x0010_3000,
                0xaabb_ccdd,
                0x5566_7788,
            ]
            .into_iter()
            .enumerate()
            {
                iop_write(&mut bus, 0x1000 + index as u32 * 4, word);
            }
            for index in 0..count {
                iop_write(&mut bus, 0x2000 + index * 4, 0x100 + index);
            }
            iop_write(&mut bus, 0x1f80_152c, 0x1000);
            if ee_first {
                bus.write_u32(RX, 0x184).unwrap();
                bus.advance(1);
                assert_ne!(bus.hardware.dma[5].chcr & 0x100, 0);
            }
            iop_write(&mut bus, 0x1f80_1528, 0x0100_0701);
            if !ee_first {
                bus.advance(1);
                assert_eq!(bus.read_u32(0x0010_3000).unwrap(), 0);
                bus.write_u32(RX, 0x184).unwrap();
            }
            bus.advance(1);
            assert_eq!(bus.device_error, None);
            let expected: &[u32] = match count {
                1 => &[0x100, 0x0010_3000, 0xaabb_ccdd, 0x5566_7788],
                4 => &[0x100, 0x101, 0x102, 0x103],
                6 => &[0x100, 0x101, 0x102, 0x103, 0x104, 0x105, 0x102, 0x103],
                _ => unreachable!(),
            };
            for (index, word) in expected.iter().enumerate() {
                assert_eq!(bus.read_u32(0x0010_3000 + index as u32 * 4).unwrap(), *word);
            }
            assert_eq!(bus.hardware.dma[5].chcr & 0x100, 0);
            assert_eq!(bus.iop_hardware.dma.channels[9].chcr & (1 << 24), 0);
            assert_eq!(bus.iop_hardware.dma.channels[9].tadr, 0x1010);
            assert_ne!(bus.hardware.dma_stat & (1 << 5), 0);
            assert_eq!(bus.hardware.irq_lines(), 1 << 11);
            let dicr2 = ps2::iop::Bus::read32(&mut bus, 0x1f80_1574).unwrap();
            assert_ne!(dicr2 & (1 << 26), 0);
            assert_ne!(bus.iop_hardware.interrupt_status & (1 << 3), 0);
            assert!(bus.sif.fifo[0].is_empty());
        }
    }
}
