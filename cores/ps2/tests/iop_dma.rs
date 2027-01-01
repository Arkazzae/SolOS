use ps2::iop::Bus;
use ps2::{Memory, MemoryError};
const DMA9: u32 = 0x1f80_1520;
const DMA10: u32 = 0x1f80_1530;
const DPCR: u32 = 0x1f80_10f0;
const DPCR2: u32 = 0x1f80_1570;
const DICR: u32 = 0x1f80_10f4;
const DICR2: u32 = 0x1f80_1574;
const ENABLE: u32 = 0x1f80_1578;
const IRQ_CONTROL: u32 = 0x1f80_157c;
const I_STAT: u32 = 0x1f80_1070;
const I_MASK: u32 = 0x1f80_1074;
const I_CTRL: u32 = 0x1f80_1078;
const START: u32 = 1 << 24;
fn write(m: &mut Memory, a: u32, v: u32) {
    Bus::write32(m, a, v).unwrap();
}
fn read(m: &mut Memory, a: u32) -> u32 {
    Bus::read32(m, a).unwrap()
}
fn ram(m: &mut Memory, a: u32, words: &[u32]) {
    for (i, word) in words.iter().enumerate() {
        Bus::write32(m, a + i as u32 * 4, *word).unwrap();
    }
}
fn init() -> Memory {
    let mut m = Memory::new();
    write(&mut m, ENABLE, 1);
    write(&mut m, DPCR2, 0x8800);
    write(&mut m, DICR, 1 << 23);
    write(&mut m, DICR2, (1 << 18) | (1 << 19));
    write(&mut m, IRQ_CONTROL, 1);
    write(&mut m, I_MASK, 8);
    write(&mut m, I_CTRL, 1);
    m
}
fn source(m: &mut Memory, address: u32, words: u32, flags: u32) {
    ram(
        m,
        0x1000,
        &[
            address | flags,
            words,
            0x7000_0001,
            0x0010_0000,
            0x1122_3344,
            0x5566_7788,
        ],
    );
    write(m, DMA9 + 12, 0x1000);
    write(m, DMA9 + 4, 0x20);
    write(m, DMA9 + 8, 0x0100_0701);
}
fn incoming(m: &mut Memory, address: u32, words: u32, flags: u32) {
    m.sif.fifo[1]
        .write(&[address | flags, words, 0xdead_beef, 0xcafe_babe])
        .unwrap();
    write(m, DMA10 + 4, 0x20);
    write(m, DMA10 + 8, 0x4100_0300);
}
fn advance(m: &mut Memory) {
    m.advance(1);
    assert_eq!(m.device_error, None);
}

#[test]
fn iop_dma_register_reset_masks_and_byte_enabled_writes_are_real_state() {
    let mut m = Memory::new();
    assert_eq!(read(&mut m, DPCR), 0x0777_7777);
    assert_eq!(read(&mut m, DPCR2), 0x0777_7777);
    assert_eq!(read(&mut m, ENABLE), 0);
    write(&mut m, 0x1f80_15f0, 0x777); // SDK dmacman initialization; USB itself is not emulated.
    assert_eq!(read(&mut m, 0x1f80_15f0), 0x777);
    write(&mut m, DMA9 + 8, 0x1000_0701);
    write(&mut m, DMA9 + 4, 0x1234_0020);
    write(&mut m, DMA9 + 12, u32::MAX);
    write(&mut m, DMA9, 0xa123_4567);
    assert_eq!(read(&mut m, DMA9 + 12), 0x00ff_ffff);
    assert_eq!(read(&mut m, DMA9 + 8), 0x1000_0701);
    assert_eq!(read(&mut m, DMA9 + 4), 0x1234_0020);
    assert_eq!(read(&mut m, DMA9), 0x0023_4567);
    Bus::write16(&mut m, DMA9 + 4, 0xabcd).unwrap();
    assert_eq!(read(&mut m, DMA9 + 4), 0x1234_abcd);
    Bus::write8(&mut m, DMA9 + 7, 0x56).unwrap();
    assert_eq!(read(&mut m, DMA9 + 4), 0x5634_abcd);
    assert_eq!(Bus::read16(&mut m, DMA9 + 6).unwrap(), 0x5634);
    assert_eq!(Bus::read8(&mut m, DMA9 + 5).unwrap(), 0xab);
    assert!(Bus::write16(&mut m, DMA9 + 5, 0).is_err());
}

#[test]
fn arbitration_orders_both_tags_and_payloads_and_tracks_dpcr_writes() {
    let mut m = init();
    for (dpcr, expected) in [(0x8800, 9), (0x9800, 1), (0x8800, 9)] {
        write(&mut m, DPCR2, dpcr);
        ram(&mut m, 0x2000, &[1, 2, 3, 4]);
        source(&mut m, 0x2000, 4, 1 << 31);
        incoming(&mut m, 0x2000, 4, 1 << 31);
        m.sif.fifo[1].write(&[9, 8, 7, 6]).unwrap();
        advance(&mut m);
        let mut out = [0; 8];
        m.sif.fifo[0].read(&mut out).unwrap();
        // On a tie the receive side overwrites RAM before SIF9 reads it.
        assert_eq!(out[4], expected);
        assert_eq!(read(&mut m, 0x2000), 9);
        assert_eq!(read(&mut m, DMA10 + 8) & START, 0);
        assert_eq!(read(&mut m, DMA9 + 8) & START, 0);
    }
}

#[test]
fn an_empty_sif_fifo_does_not_hide_receiver_configuration_errors() {
    let mut m = init();
    write(&mut m, DMA10 + 8, START);
    m.advance(1);
    assert!(matches!(
        m.device_error,
        Some(MemoryError::Device {
            address: 0x1f80_1538,
            ..
        })
    ));
    assert_ne!(read(&mut m, DMA10 + 8) & START, 0);
}

#[test]
fn sif0_forwards_the_ee_tag_and_lookahead_then_real_payload_and_irq() {
    let mut m = init();
    ram(&mut m, 0x2000, &[1, 2, 3, 4]);
    source(&mut m, 0x2000, 4, 1 << 31);
    assert_eq!(m.sif.fifo[0].len(), 0); // CHCR write does not run the transfer.
    advance(&mut m);
    let mut data = [0; 8];
    m.sif.fifo[0].read(&mut data).unwrap();
    assert_eq!(
        data,
        [
            0x7000_0001,
            0x0010_0000,
            0x1122_3344,
            0x5566_7788,
            1,
            2,
            3,
            4
        ]
    );
    assert_eq!(read(&mut m, DMA9 + 8) & START, 0);
    assert_eq!(read(&mut m, DMA9 + 12), 0x1010);
    assert_eq!(read(&mut m, DMA9), 0x2010);
    assert_eq!(read(&mut m, DMA9 + 4), 0x20);
    assert_ne!(read(&mut m, DICR2) & (1 << 26), 0);
    assert_ne!(read(&mut m, DICR) & (1 << 31), 0);
    assert_eq!(read(&mut m, DICR2) & (1 << 31), 0);
    assert!(Bus::irq_pending(&m));
}

#[test]
fn sif0_short_tails_use_previous_quadword_lanes_without_reading_extra_ram() {
    for count in 1..=7 {
        let mut m = init();
        ram(&mut m, 0x2000, &[10, 20, 30, 40, 50, 60, 70, 0xffff_ffff]);
        source(&mut m, 0x2000, count, 1 << 31);
        advance(&mut m);
        let mut stream = vec![0; m.sif.fifo[0].len()];
        m.sif.fifo[0].read(&mut stream).unwrap();
        let header = [0x7000_0001, 0x0010_0000, 0x1122_3344, 0x5566_7788];
        let payload = [10, 20, 30, 40, 50, 60, 70];
        assert_eq!(&stream[..4], &header);
        assert_eq!(&stream[4..4 + count as usize], &payload[..count as usize]);
        let previous = if count < 4 { header } else { [10, 20, 30, 40] };
        if count & 3 != 0 {
            assert_eq!(
                &stream[4 + count as usize..],
                &previous[(count & 3) as usize..],
                "count{count}"
            );
        }
        assert_eq!(read(&mut m, DMA9), 0x2000 + 4 * count);
    }
}

#[test]
fn disabled_global_or_channel_keeps_start_and_cursors_until_enabled() {
    let mut m = init();
    ram(&mut m, 0x2000, &[1, 2, 3, 4]);
    write(&mut m, ENABLE, 0);
    source(&mut m, 0x2000, 4, 1 << 31);
    advance(&mut m);
    assert_eq!(m.sif.fifo[0].len(), 0);
    assert_ne!(read(&mut m, DMA9 + 8) & START, 0);
    assert_eq!(read(&mut m, DMA9 + 12), 0x1000);
    write(&mut m, DPCR2, 0);
    write(&mut m, ENABLE, 1);
    advance(&mut m);
    assert_eq!(m.sif.fifo[0].len(), 0);
    write(&mut m, DPCR2, 0x800);
    advance(&mut m);
    assert_eq!(m.sif.fifo[0].len(), 8);
    assert_eq!(read(&mut m, DMA9 + 8) & START, 0);
}

#[test]
fn bounded_source_progress_waits_for_fifo_space_and_resumes_without_duplicate_words() {
    let mut m = init();
    let payload: Vec<_> = (0..200).map(|i| i + 0x100).collect();
    ram(&mut m, 0x2000, &payload);
    source(&mut m, 0x2000, 200, 1 << 31);
    advance(&mut m);
    assert_ne!(read(&mut m, DMA9 + 8) & START, 0);
    assert!(m.iop_hardware.dma.remaining(9) > 0);
    assert!(m.sif.fifo[0].len() < 128);
    advance(&mut m);
    assert_eq!(m.sif.fifo[0].len(), 128);
    let madr = read(&mut m, DMA9);
    let remaining = m.iop_hardware.dma.remaining(9);
    advance(&mut m);
    assert_eq!(read(&mut m, DMA9), madr);
    assert_eq!(m.iop_hardware.dma.remaining(9), remaining);
    let mut stream = Vec::new();
    for _ in 0..8 {
        let mut block = vec![0; m.sif.fifo[0].len()];
        m.sif.fifo[0].read(&mut block).unwrap();
        stream.extend(block);
        advance(&mut m);
        if read(&mut m, DMA9 + 8) & START == 0 {
            break;
        }
    }
    let mut block = vec![0; m.sif.fifo[0].len()];
    m.sif.fifo[0].read(&mut block).unwrap();
    stream.extend(block);
    assert_eq!(&stream[4..], payload);
    assert_eq!(stream.len(), 204);
    assert_eq!(read(&mut m, DMA9 + 8) & START, 0);
    assert_eq!(read(&mut m, DMA9), 0x2320);
}

#[test]
fn sif1_waits_for_real_tag_and_complete_payload_words_before_completion() {
    let mut m = init();
    write(&mut m, DMA10 + 8, 0x4100_0300);
    advance(&mut m);
    assert_ne!(read(&mut m, DMA10 + 8) & START, 0);
    assert_eq!(m.iop_hardware.dma.remaining(10), 0);
    incoming(&mut m, 0x3000, 4, 1 << 31);
    m.sif.fifo[1].write(&[11, 22]).unwrap();
    advance(&mut m);
    assert_ne!(read(&mut m, DMA10 + 8) & START, 0);
    assert_eq!(m.iop_hardware.dma.remaining(10), 4);
    assert_eq!(Bus::read32(&mut m, 0x3000).unwrap(), 0);
    assert_eq!(m.sif.fifo[1].len(), 2);
    m.sif.fifo[1].write(&[33, 44]).unwrap();
    advance(&mut m);
    assert_eq!(read(&mut m, DMA10 + 8) & START, 0);
    assert_eq!(read(&mut m, DMA10), 0x3010);
    for (i, want) in [11, 22, 33, 44].into_iter().enumerate() {
        assert_eq!(Bus::read32(&mut m, 0x3000 + i as u32 * 4).unwrap(), want);
    }
    assert_ne!(read(&mut m, DICR2) & (1 << 27), 0);
    assert!(Bus::irq_pending(&m));
}

#[test]
fn invalid_source_or_destination_range_sets_bus_error_without_consuming_a_tag() {
    let mut m = init();
    source(&mut m, 0x800000, 4, 1 << 31);
    let before = read(&mut m, DMA9 + 12);
    m.advance(1);
    assert!(m.device_error.is_some());
    assert_eq!(m.sif.fifo[0].len(), 0);
    assert_eq!(read(&mut m, DMA9 + 12), before);
    assert_ne!(read(&mut m, DICR) & 0x8000_8000, 0);
    let mut m = init();
    incoming(&mut m, 0x7ffffc, 4, 1 << 31);
    let before = m.sif.fifo[1].peek_quad();
    m.advance(1);
    assert!(m.device_error.is_some());
    assert_eq!(m.sif.fifo[1].peek_quad(), before);
    assert_eq!(read(&mut m, DMA10), 0);
}

#[test]
fn non_quadword_sif1_count_is_explicitly_unsupported_before_fifo_consumption() {
    let mut m = init();
    incoming(&mut m, 0x3000, 3, 1 << 31);
    let before = m.sif.fifo[1].peek_quad();
    m.advance(1);
    assert!(matches!(
        m.device_error,
        Some(MemoryError::Device {
            reason: "non-quadword SIF1 destination count requires hardware verification",
            ..
        })
    ));
    assert_eq!(m.sif.fifo[1].peek_quad(), before);
    assert_eq!(read(&mut m, DMA10), 0);
    assert_eq!(read(&mut m, DICR) & 0x8000, 0);
}

#[test]
fn dicr_w1c_byte_enables_ack_only_selected_flags_and_preserve_channel_masks() {
    let mut m = init();
    source(&mut m, 0x2000, 0, 1 << 31);
    incoming(&mut m, 0x3000, 0, 1 << 31);
    advance(&mut m);
    assert_eq!(read(&mut m, DICR2) & 0x0c00_0000, 0x0c00_0000);
    Bus::write8(&mut m, DICR2 + 3, 4).unwrap();
    assert_eq!(read(&mut m, DICR2) & 0x0c0c_0000, 0x080c_0000);
    Bus::write_masked32(&mut m, DICR2, 1 << 27, 8).unwrap();
    assert_eq!(read(&mut m, DICR2), 0x000c_0000);
    assert_eq!(read(&mut m, DICR) & (1 << 31), 0);
    write(&mut m, I_STAT, !8);
    assert!(!Bus::irq_pending(&m));
}

#[test]
fn completion_mask_and_global_irq_gates_are_independent_of_transfer_progress() {
    let mut m = init();
    write(&mut m, DICR2, 0);
    source(&mut m, 0x2000, 0, 1 << 31);
    advance(&mut m);
    assert_eq!(read(&mut m, DMA9 + 8) & START, 0);
    assert_eq!(read(&mut m, DICR2), 0);
    assert!(!Bus::irq_pending(&m));
    let mut m = init();
    write(&mut m, IRQ_CONTROL, 3);
    source(&mut m, 0x2000, 0, 1 << 31);
    advance(&mut m);
    assert_ne!(read(&mut m, DICR) & (1 << 31), 0);
    assert!(!Bus::irq_pending(&m));
    write(&mut m, IRQ_CONTROL, 1);
    assert!(Bus::irq_pending(&m));
    write(&mut m, I_STAT, !8);
    assert!(Bus::irq_pending(&m)); // Level remains asserted until DICR ack.
    write(&mut m, DICR2, 0x0404_0000);
    write(&mut m, I_STAT, !8);
    assert!(!Bus::irq_pending(&m));
}

#[test]
fn documented_tag_iqe_can_raise_a_flag_with_completion_mask_disabled() {
    let mut m = init();
    write(&mut m, DICR2, 1 << 9);
    ram(
        &mut m,
        0x1000,
        &[
            0x4000_2000,
            0,
            0x1000_0000,
            0,
            0x8000_2000,
            0,
            0x7000_0000,
            0,
            0,
            0,
        ],
    );
    write(&mut m, DMA9 + 12, 0x1000);
    write(&mut m, DMA9 + 8, 0x0100_0701);
    advance(&mut m);
    assert_eq!(m.sif.fifo[0].len(), 8); // Tag IRQ is distinct from the following END.
    assert_eq!(read(&mut m, DMA9 + 8) & START, 0);
    assert_ne!(read(&mut m, DICR2) & (1 << 26), 0);
    assert!(Bus::irq_pending(&m));
}

#[test]
fn payload_addresses_use_iop_ram_mirrors_but_keep_the_register_cursor() {
    let mut m = init();
    ram(&mut m, 0x100, &[9, 8, 7, 6]);
    source(&mut m, 0x200100, 4, 1 << 31);
    advance(&mut m);
    let mut stream = [0; 8];
    m.sif.fifo[0].read(&mut stream).unwrap();
    assert_eq!(&stream[4..], &[9, 8, 7, 6]);
    assert_eq!(read(&mut m, DMA9), 0x200110);
}

#[test]
fn unsupported_peripheral_start_does_not_fabricate_completion() {
    let mut m = init();
    write(&mut m, DPCR, 8);
    write(&mut m, 0x1f80_1088, START | 1);
    m.advance(1);
    assert!(matches!(
        m.device_error,
        Some(MemoryError::Device {
            reason: "IOP DMA peripheral channel is not implemented",
            ..
        })
    ));
    assert_ne!(read(&mut m, 0x1f80_1088) & START, 0);
    assert_eq!(read(&mut m, DICR) & 0x7f00_0000, 0);
}
