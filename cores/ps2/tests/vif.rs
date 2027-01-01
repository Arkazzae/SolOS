#[path = "../src/vif.rs"]
mod vif;

use vif::{Effect, QUEUE_CAPACITY, Vif, VifError};

fn command(code: u8, count: u8, immediate: u16) -> u32 {
    u32::from(code) << 24 | u32::from(count) << 16 | u32::from(immediate)
}
fn send(vif: &mut Vif, words: &[u32]) {
    for word in words {
        vif.push_word(*word).unwrap();
    }
}
fn memories(unit: u8) -> (Vec<u8>, Vec<u8>) {
    let size = if unit == 0 { 4096 } else { 16384 };
    (vec![0; size], vec![0; size])
}
fn vector(data: &[u8], address: usize) -> [u32; 4] {
    std::array::from_fn(|lane| {
        u32::from_le_bytes(
            data[address * 16 + lane * 4..address * 16 + lane * 4 + 4]
                .try_into()
                .unwrap(),
        )
    })
}
fn drain(vif: &mut Vif, data: &mut [u8], micro: &mut [u8]) -> Vec<Effect> {
    let mut effects = vec![];
    for _ in 0..2048 {
        match vif.next(data, micro, false).unwrap() {
            Some(effect) => effects.push(effect),
            None => return effects,
        }
    }
    panic!("VIF made no bounded progress");
}

#[test]
fn an_empty_fifo_with_a_pending_wait_is_not_idle() {
    let mut vif = Vif::new(1);
    let (mut data, mut micro) = memories(1);
    assert!(vif.idle());
    vif.push_word(command(0x10, 0, 0)).unwrap(); // FLUSHE
    assert!(!vif.idle());
    assert_eq!(vif.next(&mut data, &mut micro, true), Ok(None));
    assert_eq!(vif.queued_bytes(), 0);
    assert!(!vif.idle());
    assert!(vif.waiting_for_vu());
    assert_eq!(vif.next(&mut data, &mut micro, false), Ok(None));
    assert!(vif.idle());
    assert!(!vif.waiting_for_vu());
}

#[test]
fn command_registers_mark_clear_and_transfer_reset_preserve_uploaded_rows() {
    let mut vif = Vif::new(1);
    let (mut data, mut micro) = memories(1);
    assert_eq!(vif.unit(), 1);
    send(
        &mut vif,
        &[
            command(1, 0, 0x0204),
            command(5, 0, 3),
            command(0x30, 0, 0),
            1,
            2,
            3,
            4,
            command(7, 0, 0xbeef),
        ],
    );
    assert!(drain(&mut vif, &mut data, &mut micro).is_empty());
    assert_eq!(
        (
            vif.read_register(0x40),
            vif.read_register(0x50),
            vif.read_register(0x30)
        ),
        (Ok(0x0204), Ok(3), Ok(0xbeef))
    );
    assert_ne!(vif.read_register(0).unwrap() & 0x40, 0);
    vif.write_register(0x30, 0x1234_5678).unwrap();
    assert_eq!(vif.read_register(0x30), Ok(0x5678));
    assert_eq!(vif.read_register(0).unwrap() & 0x40, 0);
    vif.write_register(0x40, 0xffff).unwrap();
    assert_eq!(vif.read_register(0x40), Ok(0x0204));
    vif.push_word(command(7, 0, 0x9999)).unwrap();
    vif.write_register(0x20, 7).unwrap();
    vif.write_register(0x10, 1).unwrap();
    assert_eq!(vif.queued_bytes(), 0);
    assert_eq!(vif.read_register(0), Ok(0));
    assert_eq!(vif.read_register(0x20), Ok(0));
    assert_eq!(
        (vif.read_register(0x100), vif.read_register(0x130)),
        (Ok(1), Ok(4))
    );
    assert_eq!(vif.read_register(0x40), Ok(0x0204));
    assert_eq!(vif.read_register(1), Err(VifError::InvalidRegister(1)));
    assert_eq!(
        vif.write_register(0xf0, 1),
        Err(VifError::InvalidRegister(0xf0))
    );
}

#[test]
fn bounded_stream_queue_rejects_a_whole_quad_atomically() {
    let mut vif = Vif::new(0);
    for _ in 0..QUEUE_CAPACITY / 16 - 1 {
        vif.push_quad(0).unwrap();
    }
    for _ in 0..3 {
        vif.push_word(0).unwrap();
    }
    let before = vif.queued_bytes();
    assert_eq!(
        vif.push_quad(123),
        Err(VifError::QueueFull {
            queued: before,
            incoming: 16
        })
    );
    assert_eq!(vif.queued_bytes(), before);
    vif.push_word(0).unwrap();
    assert_eq!(
        vif.push_word(1),
        Err(VifError::QueueFull {
            queued: QUEUE_CAPACITY,
            incoming: 4
        })
    );
    let (mut data, mut micro) = memories(0);
    assert!(drain(&mut vif, &mut data, &mut micro).is_empty());
    assert_eq!(vif.queued_bytes(), 0);
}

#[test]
fn signed_and_unsigned_unpack_formats_match_ps2autotests_hardware_vectors() {
    // Independent input/output bit vectors recorded on hardware by
    // unknownbrackets/ps2autotests, tests/dma/vif/unpack.expected.
    let cases = [
        (0x62, 0, [0x88, 0, 0, 0], [0xffff_ff88; 4]),
        (0x62, 0x4000, [0x88, 0, 0, 0], [0x88; 4]),
        (0x61, 0, [0x8888, 0, 0, 0], [0xffff_8888; 4]),
        (0x61, 0x4000, [0x8888, 0, 0, 0], [0x8888; 4]),
        (0x60, 0, [0x8888_8888, 0, 0, 0], [0x8888_8888; 4]),
        (
            0x66,
            0,
            [0x9988, 0, 0, 0],
            [0xffff_ff88, 0xffff_ff99, 0xffff_ff88, 0xffff_ff99],
        ),
        (0x66, 0x4000, [0x9988, 0, 0, 0], [0x88, 0x99, 0x88, 0x99]),
        (
            0x65,
            0,
            [0x9999_8888, 0, 0, 0],
            [0xffff_8888, 0xffff_9999, 0xffff_8888, 0xffff_9999],
        ),
        (
            0x65,
            0x4000,
            [0x9999_8888, 0, 0, 0],
            [0x8888, 0x9999, 0x8888, 0x9999],
        ),
        (
            0x64,
            0,
            [0x8888_8888, 0x9999_9999, 0, 0],
            [0x8888_8888, 0x9999_9999, 0x8888_8888, 0x9999_9999],
        ),
        (
            0x6a,
            0,
            [0x00aa_9988, 0, 0, 0],
            [0xffff_ff88, 0xffff_ff99, 0xffff_ffaa, 0],
        ),
        (
            0x69,
            0,
            [0x9999_8888, 0xaaaa, 0, 0],
            [0xffff_8888, 0xffff_9999, 0xffff_aaaa, 0],
        ),
        (
            0x68,
            0,
            [0x8888_8888, 0x9999_9999, 0xaaaa_aaaa, 0],
            [0x8888_8888, 0x9999_9999, 0xaaaa_aaaa, 0],
        ),
        (
            0x6e,
            0,
            [0xbbaa_9988, 0, 0, 0],
            [0xffff_ff88, 0xffff_ff99, 0xffff_ffaa, 0xffff_ffbb],
        ),
        (
            0x6e,
            0x4000,
            [0xbbaa_9988, 0, 0, 0],
            [0x88, 0x99, 0xaa, 0xbb],
        ),
        (
            0x6d,
            0,
            [0x9999_8888, 0xbbbb_aaaa, 0, 0],
            [0xffff_8888, 0xffff_9999, 0xffff_aaaa, 0xffff_bbbb],
        ),
        (
            0x6d,
            0x4000,
            [0x9999_8888, 0xbbbb_aaaa, 0, 0],
            [0x8888, 0x9999, 0xaaaa, 0xbbbb],
        ),
        (
            0x6c,
            0,
            [0x8888_8888, 0x9999_9999, 0xaaaa_aaaa, 0xbbbb_bbbb],
            [0x8888_8888, 0x9999_9999, 0xaaaa_aaaa, 0xbbbb_bbbb],
        ),
        (0x6f, 0, [0xffff, 0, 0, 0], [0xf8, 0xf8, 0xf8, 0x80]),
    ];
    for unit in 0..2 {
        for (format, immediate, source, expected) in cases {
            let mut vif = Vif::new(unit);
            let (mut data, mut micro) = memories(unit);
            send(
                &mut vif,
                &[command(1, 0, 0x0404), command(format, 1, immediate)],
            );
            send(&mut vif, &source);
            drain(&mut vif, &mut data, &mut micro);
            assert_eq!(
                vector(&data, 0),
                expected,
                "unit={unit}, format={format:x}, immediate={immediate:x}"
            );
        }
    }
}

#[test]
fn unpack_stream_can_stop_mid_vector_cross_quads_and_discard_only_word_padding() {
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    send(
        &mut vif,
        &[command(1, 0, 0x0101), command(0x6c, 2, 0), 11, 12, 13],
    );
    assert_eq!(vif.next(&mut data, &mut micro, false).unwrap(), None);
    assert_eq!(vector(&data, 0), [0; 4]);
    assert_eq!(vif.read_register(0x60), Ok(2));
    assert_eq!(vif.read_register(0).unwrap() & 3, 1);
    vif.push_word(14).unwrap();
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vector(&data, 0), [11, 12, 13, 14]);
    assert_eq!(vif.read_register(0x60), Ok(1));
    send(
        &mut vif,
        &[
            21,
            22,
            23,
            24,
            command(0x62, 3, 2),
            0xff03_0201,
            command(7, 0, 0xbeef),
        ],
    );
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vector(&data, 1), [21, 22, 23, 24]);
    assert_eq!(vector(&data, 2), [1; 4]);
    assert_eq!(vector(&data, 3), [2; 4]);
    assert_eq!(vector(&data, 4), [3; 4]);
    assert_eq!(vif.read_register(0x30), Ok(0xbeef));
    assert_eq!(vif.queued_bytes(), 0);
}

#[test]
fn num_zero_is_256_and_data_addresses_wrap_at_each_units_real_memory_size() {
    for unit in 0..2 {
        let mut vif = Vif::new(unit);
        let (mut data, mut micro) = memories(unit);
        let last = if unit == 0 { 255 } else { 1023 };
        send(
            &mut vif,
            &[command(1, 0, 0x0101), command(0x62, 0, 0x4000 | last)],
        );
        assert_eq!(vif.next(&mut data, &mut micro, false).unwrap(), None);
        assert_eq!(vif.read_register(0x60), Ok(0));
        for word in 0..64u32 {
            vif.push_word(word * 0x0404_0404 + 0x0302_0100).unwrap();
        }
        drain(&mut vif, &mut data, &mut micro);
        assert_eq!(vector(&data, last as usize), [0; 4]);
        assert_eq!(vector(&data, 0), [1; 4]);
        assert_eq!(vector(&data, 254), [255; 4]);
        assert_eq!(vif.read_register(0x60), Ok(0));
    }
}

#[test]
fn all_mask_actions_and_mode_updates_apply_per_lane_without_changing_protected_data() {
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    data[..16].fill(0xff);
    send(
        &mut vif,
        &[
            command(1, 0, 0x0101),
            command(5, 0, 2),
            command(0x30, 0, 0),
            10,
            20,
            30,
            40,
            command(0x31, 0, 0),
            100,
            200,
            300,
            400,
            command(0x20, 0, 0),
            0xe4,
            command(0x7c, 1, 0),
            1,
            2,
            3,
            4,
        ],
    );
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vector(&data, 0), [11, 20, 100, u32::MAX]);
    assert_eq!(
        (0..4)
            .map(|lane| vif.read_register(0x100 + lane * 16).unwrap())
            .collect::<Vec<_>>(),
        [11, 20, 30, 40]
    );
}

#[test]
fn addition_modes_match_captured_normal_offset_difference_and_mode_three_results() {
    let expected = [
        [12, 13, 14, 15],
        [0x100c, 0x100d, 0x100e, 0x100f],
        [0x1018, 0x101c, 0x1020, 0x1024],
        [12, 13, 14, 15],
    ];
    for mode in 0..4u16 {
        let mut vif = Vif::new(0);
        let (mut data, mut micro) = memories(0);
        send(
            &mut vif,
            &[
                command(1, 0, 0x0404),
                command(5, 0, mode),
                command(0x30, 0, 0),
                0x1000,
                0x1000,
                0x1000,
                0x1000,
                command(0x6c, 4, 0),
            ],
        );
        send(&mut vif, &(0..16).collect::<Vec<_>>());
        drain(&mut vif, &mut data, &mut micro);
        assert_eq!(vector(&data, 3), expected[mode as usize]);
        let row = std::array::from_fn(|lane| vif.read_register(0x100 + lane as u32 * 16).unwrap());
        assert_eq!(
            row,
            if mode < 2 {
                [0x1000; 4]
            } else {
                expected[mode as usize]
            }
        );
    }
}

#[test]
fn v4_5_ignores_addition_modes_and_uses_five_bit_rgb_one_bit_alpha() {
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    send(
        &mut vif,
        &[
            command(1, 0, 0x0101),
            command(5, 0, 2),
            command(0x30, 0, 0),
            1,
            2,
            3,
            4,
            command(0x6f, 1, 0),
            0x8421,
        ],
    );
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vector(&data, 0), [8, 8, 8, 128]);
    assert_eq!(vif.read_register(0x100), Ok(1));
    assert_eq!(vif.read_register(0x130), Ok(4));
}

#[test]
fn skipping_cycles_leave_real_memory_gaps_and_restart_mask_columns() {
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    send(
        &mut vif,
        &[command(1, 0, 0x0204), command(0x60, 5, 0), 1, 2, 3, 4, 5],
    );
    drain(&mut vif, &mut data, &mut micro);
    for (address, value) in [
        (0, 1),
        (1, 2),
        (2, 0),
        (3, 0),
        (4, 3),
        (5, 4),
        (6, 0),
        (7, 0),
        (8, 5),
    ] {
        assert_eq!(vector(&data, address), [value; 4]);
    }
    let mut vif = Vif::new(0);
    data.fill(0);
    send(
        &mut vif,
        &[
            command(1, 0, 0x0203),
            command(0x31, 0, 0),
            1,
            2,
            3,
            4,
            command(0x20, 0, 0),
            0xaaaa_aaaa,
            command(0x70, 8, 0),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ],
    );
    drain(&mut vif, &mut data, &mut micro);
    let words: Vec<_> = (0..12).map(|address| vector(&data, address)[0]).collect();
    assert_eq!(words, [1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0]);
}

#[test]
fn fill_cycles_consume_only_cl_inputs_and_fill_with_updated_rows() {
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    send(
        &mut vif,
        &[
            command(1, 0, 0x0401),
            command(5, 0, 2),
            command(0x30, 0, 0),
            10,
            20,
            30,
            40,
            command(0x20, 0, 0),
            0x5555_5500,
            command(0x7c, 8, 0),
            1,
            2,
            3,
            4,
            5,
            6,
            7,
            8,
            command(7, 0, 0x1234),
        ],
    );
    drain(&mut vif, &mut data, &mut micro);
    for index in 0..4 {
        assert_eq!(vector(&data, index), [11, 22, 33, 44]);
    }
    for index in 4..8 {
        assert_eq!(vector(&data, index), [16, 28, 40, 52]);
    }
    assert_eq!(vif.read_register(0x30), Ok(0x1234));
}

#[test]
fn v3_fill_peeks_across_transfers_without_consuming_the_next_vector_or_command() {
    let mut vif = Vif::new(1);
    let (mut data, mut micro) = memories(1);
    // Two inputs, a preserved vector, then DATA for XYZ and COL for W.
    send(
        &mut vif,
        &[
            command(1, 0, 0x0402),
            command(0x20, 0, 0),
            0x80ff_8080,
            command(0x78, 8, 0),
            1, 2, 3, 4, 5, 6, 7, 8,
        ],
    );
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vector(&data, 1), [4, 5, 6, 0]);
    assert_eq!(vector(&data, 3), [0; 4]);
    assert_eq!(vif.queued_bytes(), 8);
    send(&mut vif, &[9, 10, 11, 12]);
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vector(&data, 3), [7, 8, 9, 0]);
    assert_eq!(vector(&data, 4), [7, 8, 9, 0]);
    assert_eq!(vector(&data, 5), [10, 11, 12, 0]);
    let mark = command(7, 0, 0x1234);
    send(&mut vif, &[mark, 0, 0]);
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vector(&data, 7), [mark, 0, 0, 0]);
    assert_eq!(vif.read_register(0x30), Ok(0x1234));
    assert!(vif.idle());
}

#[test]
fn zero_cl_fill_needs_no_input_and_wl_zero_is_256_with_column_clamping() {
    let mut vif = Vif::new(1);
    let (mut data, mut micro) = memories(1);
    send(
        &mut vif,
        &[
            command(1, 0, 0),
            command(0x31, 0, 0),
            1,
            2,
            3,
            4,
            command(0x20, 0, 0),
            0xaaaa_aaaa,
            command(0x7c, 8, 0),
        ],
    );
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(
        (0..8)
            .map(|index| vector(&data, index)[0])
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 4, 4, 4, 4]
    );
    assert_eq!(vif.queued_bytes(), 0);
}

#[test]
fn mscal_yields_before_following_data_and_swaps_top_itop_buffers_on_execution() {
    let mut vif = Vif::new(1);
    let (mut data, mut micro) = memories(1);
    send(
        &mut vif,
        &[
            command(3, 0, 100),
            command(2, 0, 40),
            command(4, 0, 155),
            command(0x14, 0, 7),
            command(1, 0, 0x0101),
            command(0x60, 1, 0x8002),
            123,
            command(0x17, 0, 0),
        ],
    );
    assert_eq!(
        vif.next(&mut data, &mut micro, false).unwrap(),
        Some(Effect::StartMicro { address: Some(56) })
    );
    assert_eq!(vector(&data, 142), [0; 4]);
    assert_eq!(
        (
            vif.read_register(0xd0),
            vif.read_register(0xe0),
            vif.read_register(0xc0)
        ),
        (Ok(155), Ok(100), Ok(140))
    );
    assert_ne!(vif.read_register(0).unwrap() & 0x80, 0);
    assert_eq!(vif.next(&mut data, &mut micro, true).unwrap(), None);
    assert_eq!(vector(&data, 142), [123; 4]);
    assert_ne!(vif.read_register(0).unwrap() & 4, 0);
    assert_eq!(
        vif.next(&mut data, &mut micro, false).unwrap(),
        Some(Effect::StartMicro { address: None })
    );
    assert_eq!(
        (vif.read_register(0xe0), vif.read_register(0xc0)),
        (Ok(140), Ok(100))
    );
    assert_eq!(vif.read_register(0).unwrap() & 0x80, 0);
}

#[test]
fn flushe_flush_and_flusha_wait_for_their_real_vu_and_gif_conditions() {
    for (code, p1, p2, p3, waits) in [
        (0x10, true, true, true, false),
        (0x11, true, false, false, true),
        (0x11, false, false, true, false),
        (0x13, false, false, true, true),
    ] {
        let mut vif = Vif::new(1);
        let (mut data, mut micro) = memories(1);
        send(&mut vif, &[command(code, 0, 0), command(7, 0, 0xbeef)]);
        vif.set_gif_busy(p1, p2, p3, false);
        assert_eq!(vif.next(&mut data, &mut micro, false).unwrap(), None);
        assert_eq!(vif.read_register(0x30), Ok(if waits { 0 } else { 0xbeef }));
        vif.set_gif_busy(false, false, false, false);
        drain(&mut vif, &mut data, &mut micro);
        assert_eq!(vif.read_register(0x30), Ok(0xbeef));
    }
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    send(&mut vif, &[command(0x10, 0, 0), command(7, 0, 1)]);
    assert_eq!(vif.next(&mut data, &mut micro, true).unwrap(), None);
    assert_eq!(vif.read_register(0x30), Ok(0));
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vif.read_register(0x30), Ok(1));
}

#[test]
fn mpg_stalls_for_vu_then_uploads_complete_instruction_pairs_with_wrap() {
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    send(&mut vif, &[command(0x4a, 2, 511), 0x1111_2222, 0x3333_4444]);
    assert_eq!(vif.next(&mut data, &mut micro, true).unwrap(), None);
    assert!(micro.iter().all(|value| *value == 0));
    assert_eq!(vif.read_register(0x60), Ok(2));
    assert_eq!(vif.next(&mut data, &mut micro, false).unwrap(), None);
    assert_eq!(&micro[4088..4096], &0x3333_4444_1111_2222u64.to_le_bytes());
    assert_eq!(vif.read_register(0x60), Ok(1));
    vif.push_word(0x5555_6666).unwrap();
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(&micro[..8], &[0; 8]);
    vif.push_word(0x7777_8888).unwrap();
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(&micro[..8], &0x7777_8888_5555_6666u64.to_le_bytes());
    assert!(data.iter().all(|value| *value == 0));
}

#[test]
fn direct_forwards_the_immediately_following_words_without_alignment_padding() {
    let mut vif = Vif::new(1);
    let (mut data, mut micro) = memories(1);
    send(&mut vif, &[command(0x50, 0, 2), 1, 2, 3]);
    assert_eq!(vif.next(&mut data, &mut micro, false).unwrap(), None);
    send(&mut vif, &[4, 5, 6, 7, 8, command(7, 0, 0x1234)]);
    let first = vif.next(&mut data, &mut micro, false).unwrap();
    assert_eq!(first, Some(Effect::Gif(1 | 2 << 32 | 3 << 64 | 4 << 96)));
    assert_eq!(vif.read_register(0x30), Ok(0));
    assert_eq!(
        vif.next(&mut data, &mut micro, false).unwrap(),
        Some(Effect::Gif(5 | 6 << 32 | 7 << 64 | 8 << 96))
    );
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vif.read_register(0x30), Ok(0x1234));
}

#[test]
fn directhl_waits_for_path3_image_and_maskpath3_is_an_explicit_yield() {
    let mut vif = Vif::new(1);
    let (mut data, mut micro) = memories(1);
    send(
        &mut vif,
        &[
            command(6, 0, 0x8000),
            command(0x51, 0, 1),
            1,
            2,
            3,
            4,
            command(6, 0, 0),
        ],
    );
    assert_eq!(
        vif.next(&mut data, &mut micro, false).unwrap(),
        Some(Effect::MaskPath3(true))
    );
    vif.set_gif_busy(false, false, true, true);
    assert_eq!(vif.next(&mut data, &mut micro, false).unwrap(), None);
    assert_ne!(vif.read_register(0).unwrap() & 8, 0);
    assert_eq!(vif.queued_bytes(), 20);
    vif.set_gif_busy(false, false, false, false);
    assert!(matches!(
        vif.next(&mut data, &mut micro, false).unwrap(),
        Some(Effect::Gif(_))
    ));
    assert_eq!(
        vif.next(&mut data, &mut micro, false).unwrap(),
        Some(Effect::MaskPath3(false))
    );
}

#[test]
fn irq_stall_and_mark_exception_match_console_captures_and_fbrst_ack() {
    for mark_irq in [false, true] {
        let mut vif = Vif::new(0);
        let (mut data, mut micro) = memories(0);
        send(
            &mut vif,
            &[
                command(0x20, 0, 0),
                0xaaaa_aaaa,
                command(if mark_irq { 0x87 } else { 0x80 }, 0, 0xbeef),
                command(0x20, 0, 0),
                0xcccc_cccc,
            ],
        );
        assert_eq!(
            vif.next(&mut data, &mut micro, false).unwrap(),
            Some(Effect::Irq)
        );
        assert!(vif.interrupt_pending());
        drain(&mut vif, &mut data, &mut micro);
        assert_eq!(
            vif.read_register(0x70),
            Ok(if mark_irq { 0xcccc_cccc } else { 0xaaaa_aaaa })
        );
        assert_eq!(
            vif.read_register(0).unwrap() & 0xffff,
            if mark_irq { 0x840 } else { 0xc02 }
        );
        vif.write_register(0x10, 8).unwrap();
        drain(&mut vif, &mut data, &mut micro);
        assert_eq!(vif.read_register(0x70), Ok(0xcccc_cccc));
        assert!(!vif.interrupt_pending());
    }
}

#[test]
fn multiword_irq_occurs_after_payload_and_mii_masks_stall_and_irq() {
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    vif.push_word(command(0xa0, 0, 0)).unwrap();
    assert_eq!(vif.next(&mut data, &mut micro, false).unwrap(), None);
    assert!(!vif.interrupt_pending());
    send(
        &mut vif,
        &[0x1234_5678, command(7, 0, 99), command(1, 0, 0x0101)],
    );
    assert_eq!(
        vif.next(&mut data, &mut micro, false).unwrap(),
        Some(Effect::Irq)
    );
    assert_eq!(vif.read_register(0x70), Ok(0x1234_5678));
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vif.read_register(0x30), Ok(99)); // MARK is allowed during VIS.
    assert_eq!(vif.read_register(0x40), Ok(0));
    vif.write_register(0x10, 8).unwrap();
    vif.write_register(0x20, 1).unwrap();
    send(&mut vif, &[command(0x80, 0, 0), command(7, 0, 123)]);
    assert!(drain(&mut vif, &mut data, &mut micro).is_empty());
    assert_eq!(vif.read_register(0x30), Ok(123));
    assert!(!vif.interrupt_pending());
}

#[test]
fn force_break_and_stop_preserve_pending_payload_until_acknowledged() {
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    send(&mut vif, &[command(0x30, 0, 0), 1]);
    drain(&mut vif, &mut data, &mut micro);
    vif.write_register(0x10, 4).unwrap();
    send(&mut vif, &[2, 3, 4, command(7, 0, 77)]);
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vif.read_register(0x130), Ok(4));
    assert_eq!(vif.read_register(0x30), Ok(0));
    assert_ne!(vif.read_register(0).unwrap() & 0x100, 0);
    vif.write_register(0x10, 8).unwrap();
    vif.write_register(0x10, 2).unwrap();
    assert_eq!(vif.next(&mut data, &mut micro, false).unwrap(), None);
    assert_eq!(vif.queued_bytes(), 4);
    vif.write_register(0x10, 8).unwrap();
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vif.read_register(0x30), Ok(77));
}

#[test]
fn unsupported_fill_and_reverse_fifo_are_explicit_and_invalid_commands_obey_me1() {
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    send(&mut vif, &[command(1, 0, 0x0200), command(0x60, 1, 0)]);
    assert_eq!(
        vif.next(&mut data, &mut micro, false),
        Err(VifError::IndeterminateFillData)
    );
    assert!(data.iter().all(|byte| *byte == 0));
    let mut vif = Vif::new(1);
    vif.write_register(0, 1 << 23).unwrap();
    assert_eq!(
        vif.next(&mut data, &mut micro, false),
        Err(VifError::MemorySize {
            expected: 16384,
            data: 4096,
            code: 4096
        })
    );
    let (mut data, mut micro) = memories(1);
    assert_eq!(
        vif.next(&mut data, &mut micro, false),
        Err(VifError::ReverseFifoUnsupported)
    );
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    vif.push_word(command(0x50, 0, 1)).unwrap();
    assert_eq!(
        vif.next(&mut data, &mut micro, false),
        Err(VifError::InvalidCommand {
            unit: 0,
            code: command(0x50, 0, 1),
            previous: [0; 4]
        })
    );
    assert_ne!(vif.read_register(0).unwrap() & 0x2000, 0);
    vif.write_register(0x10, 8).unwrap();
    vif.write_register(0x20, 4).unwrap();
    send(&mut vif, &[command(0x08, 0, 0), command(7, 0, 1)]);
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vif.read_register(0x30), Ok(1));
    assert!(format!("{}", VifError::IndeterminateFillData).contains("IndeterminateFillData"));
}

#[test]
fn v3_32_fifo_lookahead_depends_on_source_alignment_and_is_not_consumed() {
    for prefix_words in 0..4usize {
        let mut vif = Vif::new(0);
        let (mut data, mut micro) = memories(0);
        vif.push_word(command(1, 0, 0x0404)).unwrap();
        for _ in 0..prefix_words {
            vif.push_word(0).unwrap();
        }
        vif.push_word(command(0x68, 2, 0)).unwrap();
        send(&mut vif, &[1, 2, 3, 4, 5, 6, command(7, 0, 0x1234)]);
        drain(&mut vif, &mut data, &mut micro);
        let offset = ((prefix_words + 2) * 4) & 15;
        assert_eq!(
            vector(&data, 0),
            [1, 2, 3, if offset & 7 == 0 { 4 } else { 0 }]
        );
        assert_eq!(
            vector(&data, 1),
            [
                4,
                5,
                6,
                if (offset + 12) & 7 == 0 {
                    command(7, 0, 0x1234)
                } else {
                    0
                }
            ]
        );
        assert_eq!(vif.read_register(0x30), Ok(0x1234));
    }
}

#[test]
fn v3_16_boundary_clearing_and_v3_8_first_vector_tap_follow_fifo_positions() {
    let mut vif = Vif::new(0);
    let (mut data, mut micro) = memories(0);
    send(
        &mut vif,
        &[
            command(1, 0, 0x0404),
            command(0x69, 4, 0x4000),
            0x0002_0001,
            0x0004_0003,
            0x0006_0005,
            0x0008_0007,
            0x000a_0009,
            0x000c_000b,
            command(7, 0, 0x1234),
        ],
    );
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vector(&data, 0), [1, 2, 3, 4]);
    assert_eq!(vector(&data, 1), [4, 5, 6, 7]);
    assert_eq!(vector(&data, 2), [7, 8, 9, 10]);
    assert_eq!(vector(&data, 3), [10, 11, 12, 0]); // XYZ ends at a QW boundary.
    let mut vif = Vif::new(0);
    data.fill(0);
    send(
        &mut vif,
        &[
            command(1, 0, 0x0404),
            0,
            command(0x6a, 2, 0x4000),
            0x0403_0201,
            0x0000_0605,
            command(7, 0, 0xabcd),
        ],
    );
    drain(&mut vif, &mut data, &mut micro);
    assert_eq!(vector(&data, 0), [1, 2, 3, 4]);
    assert_eq!(vector(&data, 1), [4, 5, 6, 0]);
}
