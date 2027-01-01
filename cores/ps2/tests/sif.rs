#[path = "../src/sif.rs"]
mod sif;

use sif::{EeTag, FIFO_WORDS, Fifo, IopTag, Sif, SifError};

#[test]
fn iop_tags_decode_word_counts_and_independent_irq_end_flags() {
    let tag = IopTag::decode([0xc012_3456, 0xab00_000b]);
    assert_eq!(tag.address, 0x0012_3456);
    assert_eq!(tag.words, 11);
    assert!(tag.irq && tag.end);
    assert_eq!(
        IopTag::decode([0x4000_0200, 4]),
        IopTag {
            address: 0x200,
            words: 4,
            irq: true,
            end: false
        }
    );
    assert_eq!(
        IopTag::decode([0x8000_0200, 0]),
        IopTag {
            address: 0x200,
            words: 0,
            irq: false,
            end: true
        }
    );
    assert_eq!(
        IopTag::decode([0x3f00_0200, 0x00ff_ffff]),
        IopTag {
            address: 0x200,
            words: 0x00ff_ffff,
            irq: false,
            end: false
        }
    );
}

#[test]
fn ee_tags_keep_address_spr_pce_and_original_chcr_header() {
    let raw = 0x9999_8888_7777_6666_9234_5670_f800_1234u128;
    let tag = EeTag::decode(raw);
    assert_eq!(tag.qwc, 0x1234);
    assert_eq!(tag.id, 7);
    assert!(tag.irq);
    assert_eq!(tag.address, 0x1234_5670);
    assert!(tag.scratchpad);
    assert_eq!(tag.pce, 2);
    assert_eq!(tag.header, 0xf800_1234);
    // Upper tag data does not change EE header decoding.
    assert_eq!(EeTag::decode(raw), EeTag::decode(raw as u64 as u128));
}

#[test]
fn destination_tags_accept_cnts_cnt_end_without_source_chain_id_confusion() {
    for id in 0..8u8 {
        let raw = 3 | (u128::from(id) << 28) | (0x0010_2000u128 << 32);
        if matches!(id, 0 | 1 | 7) {
            let tag = EeTag::decode_destination(raw).unwrap();
            assert_eq!((tag.id, tag.qwc, tag.address), (id, 3, 0x0010_2000));
        } else {
            assert_eq!(
                EeTag::decode_destination(raw),
                Err(SifError::InvalidDestinationTag { id })
            );
        }
    }
}

#[test]
fn fifo_transaction_errors_preserve_queue_output_and_capacity() {
    let mut fifo = Fifo::new();
    assert!(fifo.is_empty());
    assert_eq!(fifo.free(), FIFO_WORDS);
    assert!(fifo.can_write(FIFO_WORDS));
    fifo.write(&[11, 22, 33]).unwrap();
    let mut output = [0xdead_beef; 4];
    assert_eq!(
        fifo.read(&mut output),
        Err(SifError::FifoEmpty {
            available: 3,
            requested: 4
        })
    );
    assert_eq!(output, [0xdead_beef; 4]);
    assert_eq!(
        (fifo.len(), fifo.peek(0), fifo.peek(2), fifo.peek(3)),
        (3, Some(11), Some(33), None)
    );
    fifo.write(&[44; FIFO_WORDS - 3]).unwrap();
    assert!(!fifo.can_write(1));
    assert_eq!(
        fifo.write(&[55, 66]),
        Err(SifError::FifoFull {
            available: 0,
            requested: 2
        })
    );
    assert_eq!(fifo.len(), FIFO_WORDS);
    let mut values = [0; FIFO_WORDS];
    fifo.read(&mut values).unwrap();
    assert_eq!(&values[..3], &[11, 22, 33]);
    assert!(values[3..].iter().all(|value| *value == 44));
    assert!(fifo.is_empty());
    assert_eq!(fifo.pop_word(), None);
    assert_eq!(fifo.pop_quad(), None);
}

#[test]
fn fifo_ring_wrap_preserves_word_order_and_whole_transaction_semantics() {
    let mut fifo = Fifo::default();
    let first: Vec<u32> = (0..120).collect();
    fifo.push(&first).unwrap();
    let mut consumed = [0; 113];
    fifo.pop(&mut consumed).unwrap();
    assert_eq!(consumed, std::array::from_fn(|index| index as u32));
    let second: Vec<u32> = (120..220).collect();
    fifo.push(&second).unwrap();
    assert_eq!(fifo.len(), 107);
    let mut remaining = [0; 107];
    fifo.read(&mut remaining).unwrap();
    assert_eq!(remaining, std::array::from_fn(|index| index as u32 + 113));
    assert!(fifo.is_empty());
    assert_eq!(fifo.free(), FIFO_WORDS);
}

#[test]
fn quad_helpers_use_little_endian_word_order_and_peek_does_not_consume() {
    let mut fifo = Fifo::new();
    let value = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00;
    fifo.push_quad(value).unwrap();
    assert_eq!(fifo.peek(0), Some(0xddee_ff00));
    assert_eq!(fifo.peek(1), Some(0x99aa_bbcc));
    assert_eq!(fifo.peek(2), Some(0x5566_7788));
    assert_eq!(fifo.peek(3), Some(0x1122_3344));
    assert_eq!(fifo.peek_quad(), Some(value));
    assert_eq!(fifo.len(), 4);
    assert_eq!(fifo.pop_quad(), Some(value));
    assert_eq!(fifo.len(), 0);
    fifo.push_word(1).unwrap();
    fifo.push_word(2).unwrap();
    assert_eq!(fifo.peek_quad(), None);
    assert_eq!(fifo.pop_quad(), None);
    assert_eq!(fifo.pop_word(), Some(1));
    assert_eq!(fifo.pop_word(), Some(2));
}

#[test]
fn the_two_link_directions_are_independent_and_reset_is_local() {
    let mut sif = Sif::new();
    sif.fifo[0].write(&[11, 22]).unwrap();
    sif.fifo[1].write(&[33, 44]).unwrap();
    assert_eq!(sif.fifo[0].pop_word(), Some(11));
    assert_eq!(sif.fifo[1].pop_word(), Some(33));
    sif.fifo[0].clear();
    assert!(sif.fifo[0].is_empty());
    assert_eq!(sif.fifo[1].pop_word(), Some(44));
    let mut clone = sif.clone();
    clone.fifo[1].push_word(55).unwrap();
    assert!(sif.fifo[1].is_empty());
    assert_eq!(clone.fifo[1].pop_word(), Some(55));
}

#[test]
fn short_iop_payload_uses_forwarded_tag_lanes_even_after_the_tag_has_been_consumed() {
    // Hardware case documented in PCSX2 Sif.h: for a one-word payload,
    // missing words are EE destination, following IOP tag, following count.
    let forwarded = [0x1000_0001, 0x0015_00a0, 0x8001_a170, 0x10];
    for valid in 1..=3u8 {
        let mut fifo = Fifo::new();
        fifo.write(&forwarded).unwrap();
        let mut destination_tag = [0; 4];
        fifo.read(&mut destination_tag).unwrap();
        let payload: Vec<u32> = (0..u32::from(valid)).map(|offset| 0x69 + offset).collect();
        fifo.write(&payload).unwrap();
        fifo.pad_iop_tail(valid).unwrap();
        let mut actual = [0; 4];
        fifo.read(&mut actual).unwrap();
        assert_eq!(&actual[..valid as usize], payload);
        assert_eq!(&actual[valid as usize..], &forwarded[valid as usize..]);
        assert!(fifo.is_empty());
    }
}

#[test]
fn longer_iop_payload_fills_only_the_missing_lanes_from_the_previous_complete_payload() {
    for valid in 1..=3u8 {
        let mut fifo = Fifo::new();
        fifo.write(&[0x1000_0002, 0x0015_0080, 0x8001_a170, 0x10])
            .unwrap();
        fifo.write(&[0x21, 0x22, 0x23, 0x24]).unwrap();
        let tail: Vec<u32> = (0..u32::from(valid)).map(|offset| 0x25 + offset).collect();
        fifo.write(&tail).unwrap();
        fifo.pad_iop_tail(valid).unwrap();
        let mut actual = [0; 12];
        fifo.read(&mut actual).unwrap();
        assert_eq!(&actual[8..8 + valid as usize], tail);
        assert_eq!(
            &actual[8 + valid as usize..],
            &[0x21, 0x22, 0x23, 0x24][valid as usize..]
        );
    }
}

#[test]
fn padding_latch_survives_ring_wrap_and_consumed_data_without_reading_source_ram() {
    let mut fifo = Fifo::new();
    fifo.write(&[0; 124]).unwrap();
    fifo.read(&mut [0; 124]).unwrap();
    fifo.write(&[0x10, 0x20, 0x30, 0x40]).unwrap();
    fifo.read(&mut [0; 4]).unwrap();
    fifo.write(&[0xa0, 0xb0]).unwrap();
    fifo.pad_iop_tail(2).unwrap();
    let mut actual = [0; 4];
    fifo.read(&mut actual).unwrap();
    assert_eq!(actual, [0xa0, 0xb0, 0x30, 0x40]);
}

#[test]
fn missing_history_and_tail_overflow_are_explicit_and_atomic() {
    let mut fifo = Fifo::new();
    fifo.push_word(0x99).unwrap();
    assert_eq!(
        fifo.pad_iop_tail(1),
        Err(SifError::MissingHistory {
            available: 1,
            required: 5
        })
    );
    assert_eq!(fifo.len(), 1);
    assert_eq!(fifo.peek(0), Some(0x99));
    for valid_words in [0, 4, 255] {
        assert_eq!(
            fifo.pad_iop_tail(valid_words),
            Err(SifError::InvalidTail { valid_words })
        );
    }
    fifo.clear();
    fifo.write(&[0x55; FIFO_WORDS]).unwrap();
    assert_eq!(
        fifo.pad_iop_tail(1),
        Err(SifError::FifoFull {
            available: 0,
            requested: 3
        })
    );
    assert_eq!(fifo.len(), FIFO_WORDS);
    assert_eq!(fifo.peek(FIFO_WORDS - 1), Some(0x55));
    fifo.clear();
    assert_eq!(
        fifo.pad_iop_tail(1),
        Err(SifError::MissingHistory {
            available: 0,
            required: 5
        })
    );
    assert!(
        SifError::InvalidTail { valid_words: 0 }
            .to_string()
            .contains("InvalidTail")
    );
}
