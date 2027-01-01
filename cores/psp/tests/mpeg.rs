mod common;
use common::*;
use psp::mpeg::decoder::{Codec, DecoderError};
use psp::mpeg::{Au, Mpeg, MpegCall, MpegError};
use psp::{Cpu, Memory};

#[test]
fn pcm_buffer_query_is_context_owned_and_validates_both_outputs_before_writing() {
    let (mut mpeg, mut memory) = setup(8);
    assert_eq!(
        call(&mut mpeg, &mut memory, 0xc02cf6b5, &[HANDLE, AU, AU + 4]),
        0
    );
    assert_eq!(
        (
            memory.read_u32(AU).unwrap(),
            memory.read_u32(AU + 4).unwrap()
        ),
        (320, 320)
    );
    let before = mpeg.stats();
    for bad in [0, AU + 1, 0x09ff_ffff] {
        memory.fill(AU, 8, 0xa5).unwrap();
        let generation = memory.write_generation();
        assert_eq!(
            call(&mut mpeg, &mut memory, 0xc02cf6b5, &[HANDLE, AU, bad]),
            0x80610103
        );
        assert_eq!(
            call(&mut mpeg, &mut memory, 0xc02cf6b5, &[HANDLE, bad, AU]),
            0x80610103
        );
        assert_eq!(memory.write_generation(), generation);
        assert_eq!(memory.read(AU, 8).unwrap(), [0xa5; 8]);
    }
    assert_eq!(mpeg.stats(), before);
    assert!(!Mpeg::supports(&psp::Import {
        library: "sceMpeg".into(),
        nid: 0x8c1e027d,
        stub: 0
    }));
    assert_eq!(call(&mut mpeg, &mut memory, 0x606a4649, &[HANDLE]), 0);
    let generation = memory.write_generation();
    assert_ne!(
        call(&mut mpeg, &mut memory, 0xc02cf6b5, &[HANDLE, AU, AU + 4]),
        0
    );
    assert_eq!(memory.write_generation(), generation);
}

#[test]
fn hardware_query_wrapping_and_destruct_are_real_measured_no_write_operations() {
    let mut mpeg = Mpeg::new();
    let mut memory = Memory::new();
    for (packets, expected) in [
        (0, 0),
        (1, 0x868),
        (512, 0x10d000),
        (u32::MAX, 0xfffff798),
        (0x80000000, 0),
    ] {
        assert_eq!(
            call(&mut mpeg, &mut memory, 0xd7a29f46, &[packets]),
            expected
        );
    }
    assert_eq!(call(&mut mpeg, &mut memory, 0xc132e22f, &[0]), 0x10000);
    memory.load(RING, &[0xa5; 48]).unwrap();
    let generation = memory.write_generation();
    for ring in [RING, RING, 0xdeadbeef, 0] {
        assert_eq!(call(&mut mpeg, &mut memory, 0x13407f13, &[ring]), 0);
    }
    assert_eq!(memory.read_copy(RING, 48).unwrap(), [0xa5; 48]);
    assert_eq!(memory.write_generation(), generation);
}

#[test]
fn hardware_ring_has_48_bytes_gp_and_sixth_argument_and_create_aligns_context() {
    let (mpeg, memory) = setup(512);
    let words: Vec<_> = memory
        .read_copy(RING, 48)
        .unwrap()
        .chunks_exact(4)
        .map(|v| u32::from_le_bytes(v.try_into().unwrap()))
        .collect();
    assert_eq!(
        words,
        [
            512,
            0,
            0,
            0,
            2048,
            DATA,
            CALLBACK,
            SOURCE,
            DATA + 512 * 2048,
            0,
            HANDLE,
            GP
        ]
    );
    let context = memory.read_u32(HANDLE).unwrap();
    assert_eq!(context, WORK + 32);
    assert_eq!(memory.read_copy(context, 8).unwrap(), b"LIBMPEG\0");
    assert_eq!(memory.read_copy(context + 8, 4).unwrap(), b"001\0");
    assert_eq!(memory.read_u32(context + 12).unwrap(), u32::MAX);
    assert_eq!(memory.read_u32(context + 16).unwrap(), RING);
    assert_eq!(mpeg.stats().contexts, 1);
}

#[test]
fn available_observes_guest_occupancy_and_deleted_context_state() {
    let (mut mpeg, mut memory) = setup(512);
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 512);
    memory.write_u32(RING + 12, 512).unwrap();
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 0);
    memory.write_u32(RING + 12, 1).unwrap();
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 511);
    assert_eq!(call(&mut mpeg, &mut memory, 0x606a4649, &[HANDLE]), 0);
    assert_eq!(
        call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]),
        0x80618009
    );
}

#[test]
fn streams_are_context_owned_and_au_initial_timestamps_are_zero_with_real_es_handle() {
    let (mut mpeg, mut memory) = setup(8);
    let context = memory.read_u32(HANDLE).unwrap();
    assert_eq!(
        call(&mut mpeg, &mut memory, 0x42560f23, &[HANDLE, 0, 0]),
        context + 0x12c0
    );
    assert_eq!(
        call(&mut mpeg, &mut memory, 0x42560f23, &[HANDLE, 1, 0]),
        context + 0x1700
    );
    assert_eq!(
        call(&mut mpeg, &mut memory, 0x42560f23, &[HANDLE, 0, 0]),
        0x80618005
    );
    assert_eq!(call(&mut mpeg, &mut memory, 0xa780cf7e, &[HANDLE]), 1);
    assert_eq!(call(&mut mpeg, &mut memory, 0xa780cf7e, &[HANDLE]), 2);
    assert_eq!(call(&mut mpeg, &mut memory, 0xa780cf7e, &[HANDLE]), 0);
    assert_eq!(
        call(&mut mpeg, &mut memory, 0x167afd9e, &[HANDLE, 1, AU]),
        0
    );
    assert_eq!(
        Au::read(&memory, AU).unwrap(),
        Au {
            pts: Some(0),
            dts: Some(0),
            es_buffer: 1,
            size: 0
        }
    );
    let au = Au {
        pts: None,
        dts: Some(0x1ffffffff),
        es_buffer: SOURCE,
        size: 123,
    };
    au.write(&mut memory, AU).unwrap();
    assert_eq!(Au::read(&memory, AU).unwrap(), au);
    assert_eq!(memory.read_u32(AU).unwrap(), u32::MAX);
    memory.write_u32(AU + 28, 0xaabbccdd).unwrap();
    assert_eq!(
        call(&mut mpeg, &mut memory, 0xf8dcb679, &[HANDLE, AU, AU + 4]),
        0
    );
    assert_eq!(
        (
            memory.read_u32(AU).unwrap(),
            memory.read_u32(AU + 4).unwrap()
        ),
        (0x840, 0x2000)
    );
    assert_eq!(memory.read_u32(AU + 28).unwrap(), 0xaabbccdd);
    assert_eq!(
        call(
            &mut mpeg,
            &mut memory,
            0x591a4aa2,
            &[HANDLE, context + 0x12c0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut mpeg,
            &mut memory,
            0x591a4aa2,
            &[HANDLE, context + 0x12c0]
        ),
        0x80618007
    );
}

#[test]
fn malformed_options_or_destinations_cannot_partially_create_or_write_queries() {
    let (mut mpeg, mut memory) = setup(4);
    let before = mpeg.stats();
    let generation = memory.write_generation();
    assert_eq!(
        call(
            &mut mpeg,
            &mut memory,
            0xd8c5f121,
            &[HANDLE + 4, WORK + 0x10000, 0x10000, RING, 512, 0, 1]
        ),
        0x806101fe
    );
    assert_eq!(
        call(
            &mut mpeg,
            &mut memory,
            0x37295ed8,
            &[RING + 0x400, 5, DATA, 0x868, CALLBACK, SOURCE]
        ),
        0x80610022
    );
    assert_eq!(
        call(
            &mut mpeg,
            &mut memory,
            0xf8dcb679,
            &[HANDLE, AU, 0x09ffffff]
        ),
        0x80610103
    );
    assert_eq!(mpeg.stats(), before);
    assert_eq!(memory.write_generation(), generation);
}

#[test]
fn psmf_header_queries_read_big_endian_fields_and_reject_without_output_mutation() {
    let (mut mpeg, mut memory) = setup(4);
    let mut header = [0; 16];
    header[..8].copy_from_slice(b"PSMF0014");
    header[8..12].copy_from_slice(&0x800u32.to_be_bytes());
    header[12..].copy_from_slice(&0x40800u32.to_be_bytes());
    memory.load(SOURCE, &header).unwrap();
    assert_eq!(
        call(&mut mpeg, &mut memory, 0x21ff80e4, &[HANDLE, SOURCE, AU]),
        0
    );
    assert_eq!(
        call(&mut mpeg, &mut memory, 0x611e9e11, &[SOURCE, AU + 4]),
        0
    );
    assert_eq!(
        (
            memory.read_u32(AU).unwrap(),
            memory.read_u32(AU + 4).unwrap()
        ),
        (0x800, 0x40800)
    );
    memory.write_u8(SOURCE + 11, 1).unwrap();
    let generation = memory.write_generation();
    assert_ne!(
        call(&mut mpeg, &mut memory, 0x21ff80e4, &[HANDLE, SOURCE, AU]),
        0
    );
    assert_eq!(memory.read_u32(AU).unwrap(), 0x800);
    assert_eq!(memory.write_generation(), generation);
}

#[test]
fn put_requires_real_guest_callback_and_commits_pes_only_after_its_return() {
    let (mut mpeg, mut memory) = setup(2);
    let bytes = padded(
        pes(0xe0, b"actual elementary bytes", Some(90000), Some(86997)),
        2048,
    );
    memory.load(SOURCE, &bytes).unwrap();
    let first = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 1, 2], 11).unwrap());
    assert_eq!(first.args, [DATA, 1, SOURCE]);
    assert_eq!(first.gp, GP);
    assert_eq!(mpeg.stats().packets_committed, 0);
    assert!(mpeg.take_pes(HANDLE, 0xe0, &memory).unwrap().is_none());
    // Actual guest MIPS copies one packet and returns v0=1. The test runner is
    // the kernel integration boundary; it does not manufacture that return.
    let code = [
        0x24090200u32,
        0x8cc80000,
        0xac880000,
        0x24840004,
        0x24c60004,
        0x2529ffff,
        0x1520fffa,
        0,
        0x03e00008,
        0x24020001,
    ];
    memory
        .load(
            CALLBACK,
            &code
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
    let mut cpu = Cpu::new(first.entry);
    cpu.r[4..7].copy_from_slice(&first.args);
    cpu.r[28] = first.gp;
    cpu.r[31] = CALLBACK + 0x100;
    for _ in 0..4000 {
        if cpu.pc == CALLBACK + 0x100 {
            break;
        }
        cpu.step(&mut memory).unwrap();
    }
    assert_eq!(cpu.pc, CALLBACK + 0x100);
    assert_eq!(cpu.r[2], 1);
    assert_eq!(
        mpeg.complete_callback(first.token, 11, cpu.r[2] as i32, &mut memory)
            .unwrap(),
        MpegCall::Return { value: 1 }
    );
    let packet = mpeg.take_pes(HANDLE, 0xe0, &memory).unwrap().unwrap();
    assert_eq!(packet.payload, b"actual elementary bytes");
    assert_eq!((packet.pts, packet.dts), (Some(90000), Some(86997)));
    assert_eq!(memory.read_u32(RING + 4).unwrap(), 1);
    assert_eq!(memory.read_u32(RING + 8).unwrap(), 1);
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 2);
    assert!(
        mpeg.complete_callback(first.token, 11, 1, &mut memory)
            .is_err()
    );
}

#[test]
fn short_callback_requests_remainder_and_wraps_without_inventing_data() {
    let (mut mpeg, mut memory) = setup(4);
    let bytes = padded(pes(0xe0, &[7], None, None), 2048);
    let first = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 3, 4], 1).unwrap());
    memory.load(first.args[0], &bytes).unwrap();
    let second = action(
        mpeg.complete_callback(first.token, 1, 1, &mut memory)
            .unwrap(),
    );
    assert_eq!(second.args[..2], [DATA + 2048, 2]);
    assert_eq!(
        mpeg.complete_callback(second.token, 1, 0, &mut memory)
            .unwrap(),
        MpegCall::Return { value: 1 }
    );
    mpeg.take_pes(HANDLE, 0xe0, &memory).unwrap();
    let first = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 4, 4], 1).unwrap());
    assert_eq!(first.args[..2], [DATA + 2048, 3]);
    memory.load(first.args[0], &bytes.repeat(3)).unwrap();
    let second = action(
        mpeg.complete_callback(first.token, 1, 3, &mut memory)
            .unwrap(),
    );
    assert_eq!(second.args[..2], [DATA, 1]);
    memory.load(DATA, &bytes).unwrap();
    assert_eq!(
        mpeg.complete_callback(second.token, 1, 1, &mut memory)
            .unwrap(),
        MpegCall::Return { value: 4 }
    );
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 0);
    for _ in 0..4 {
        assert!(mpeg.take_pes(HANDLE, 0xe0, &memory).unwrap().is_some());
    }
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 4);
}

#[test]
fn incomplete_pes_holds_ring_slots_until_all_parts_arrive_and_consumer_releases_them() {
    let (mut mpeg, mut memory) = setup(2);
    let payload = vec![0x35; 3000];
    let bytes = padded(pes(0xe0, &payload, Some(0x1ffffffff), None), 4096);
    let first = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 2, 2], 1).unwrap());
    memory.load(first.args[0], &bytes[..2048]).unwrap();
    let second = action(
        mpeg.complete_callback(first.token, 1, 1, &mut memory)
            .unwrap(),
    );
    assert!(mpeg.take_pes(HANDLE, 0xe0, &memory).unwrap().is_none());
    memory.load(second.args[0], &bytes[2048..]).unwrap();
    assert_eq!(
        mpeg.complete_callback(second.token, 1, 1, &mut memory)
            .unwrap(),
        MpegCall::Return { value: 2 }
    );
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 0);
    let packet = mpeg.take_pes(HANDLE, 0xe0, &memory).unwrap().unwrap();
    assert_eq!(packet.payload, payload);
    assert_eq!(packet.pts, Some(0x1ffffffff));
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 2);
}

#[test]
fn bad_callback_tokens_counts_or_demux_preserve_state_and_control_words() {
    let (mut mpeg, mut memory) = setup(2);
    let first = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 1, 2], 1).unwrap());
    let stats = mpeg.stats();
    let generation = memory.write_generation();
    assert!(
        mpeg.complete_callback(first.token, 2, 1, &mut memory)
            .is_err()
    );
    assert!(
        mpeg.complete_callback(first.token, 1, 2, &mut memory)
            .is_err()
    );
    assert_eq!(mpeg.stats(), stats);
    assert_eq!(memory.write_generation(), generation);
    memory.load(DATA, &[0xcc; 2048]).unwrap();
    let generation = memory.write_generation();
    assert!(matches!(
        mpeg.complete_callback(first.token, 1, 1, &mut memory),
        Err(MpegError::Demux(_))
    ));
    assert_eq!(mpeg.stats(), stats);
    assert_eq!(memory.write_generation(), generation);
    assert_eq!(memory.read_u32(RING + 4).unwrap(), 0);
    mpeg.cancel_thread(1);
    assert!(
        mpeg.complete_callback(first.token, 1, 0, &mut memory)
            .is_err()
    );
}

#[test]
fn no_backend_means_explicit_decode_error_without_black_pixels_or_pcm() {
    let (mut mpeg, mut memory) = setup(2);
    memory.load(SOURCE, &[0x77; 4096]).unwrap();
    let stats = mpeg.stats();
    let generation = memory.write_generation();
    for (nid, codec) in [
        (0x0e3c2e9d, Codec::H264),
        (0xf0eb1125, Codec::H264),
        (0x800c44df, Codec::Atrac3Plus),
    ] {
        assert_eq!(
            invoke(
                &mut mpeg,
                &mut memory,
                nid,
                &[HANDLE, AU, 512, SOURCE, AU + 32],
                1
            ),
            Err(MpegError::Decoder(DecoderError::Unavailable(codec)))
        );
    }
    assert_eq!(memory.read_copy(SOURCE, 4096).unwrap(), [0x77; 4096]);
    assert_eq!(mpeg.stats(), stats);
    assert_eq!(memory.write_generation(), generation);
}

#[test]
fn ring_and_context_counts_are_bounded_and_allocation_failure_is_atomic() {
    let mut mpeg = Mpeg::new();
    let mut memory = Memory::new();
    call(&mut mpeg, &mut memory, 0x682a619b, &[]);
    for index in 0..16 {
        assert_eq!(
            call(
                &mut mpeg,
                &mut memory,
                0x37295ed8,
                &[RING + index * 0x100, 1, DATA, 0x868, CALLBACK, SOURCE]
            ),
            0
        );
    }
    let generation = memory.write_generation();
    let stats = mpeg.stats();
    assert_eq!(
        call(
            &mut mpeg,
            &mut memory,
            0x37295ed8,
            &[RING + 16 * 0x100, 1, DATA, 0x868, CALLBACK, SOURCE]
        ),
        0x80610022
    );
    assert_eq!(mpeg.stats(), stats);
    assert_eq!(memory.write_generation(), generation);
    let mut mpeg = Mpeg::new();
    call(&mut mpeg, &mut memory, 0x682a619b, &[]);
    for index in 0..9 {
        let ring = RING + index * 0x100;
        let handle = RING + 0x4000 + index * 4;
        assert_eq!(
            call(
                &mut mpeg,
                &mut memory,
                0x37295ed8,
                &[
                    ring,
                    1,
                    0x09000000 + index * 0x4000,
                    0x868,
                    CALLBACK,
                    SOURCE
                ]
            ),
            0
        );
        let generation = memory.write_generation();
        let result = call(
            &mut mpeg,
            &mut memory,
            0xd8c5f121,
            &[handle, WORK + index * 0x20000, 0x10000, ring, 512, 0, 0],
        );
        if index == 8 {
            assert_eq!(result, 0x80610022);
            assert_eq!(memory.write_generation(), generation);
        } else {
            assert_eq!(result, 0);
        }
    }
    assert_eq!(mpeg.stats().contexts, 8);
}

#[test]
fn flush_releases_only_the_selected_stream_and_all_flush_releases_remaining_bytes() {
    let (mut mpeg, mut memory) = setup(2);
    let video = call(&mut mpeg, &mut memory, 0x42560f23, &[HANDLE, 0, 0]);
    call(&mut mpeg, &mut memory, 0x42560f23, &[HANDLE, 1, 0]);
    let bytes = padded(
        [
            pes(0xe0, b"video", None, None),
            pes(0xbd, b"private audio", None, None),
        ]
        .concat(),
        2048,
    );
    let cb = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 1, 2], 1).unwrap());
    memory.load(cb.args[0], &bytes).unwrap();
    mpeg.complete_callback(cb.token, 1, 1, &mut memory).unwrap();
    assert_eq!(
        call(&mut mpeg, &mut memory, 0x500f0429, &[HANDLE, video]),
        0
    );
    assert!(mpeg.take_pes(HANDLE, 0xe0, &memory).unwrap().is_none());
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 1);
    assert_eq!(call(&mut mpeg, &mut memory, 0x707b7629, &[HANDLE]), 0);
    assert!(mpeg.take_pes(HANDLE, 0xbd, &memory).unwrap().is_none());
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 2);
}

#[test]
fn delete_or_finish_invalidates_inflight_callbacks_and_tokens_are_never_reused() {
    let (mut mpeg, mut memory) = setup(2);
    let cb = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 1, 2], 1).unwrap());
    call(&mut mpeg, &mut memory, 0x606a4649, &[HANDLE]);
    assert!(mpeg.complete_callback(cb.token, 1, 0, &mut memory).is_err());
    assert_eq!(
        call(
            &mut mpeg,
            &mut memory,
            0xd8c5f121,
            &[HANDLE, WORK, 0x10000, RING, 512, 0, 0]
        ),
        0
    );
    let next = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 1, 2], 1).unwrap());
    assert!(next.token > cb.token);
    call(&mut mpeg, &mut memory, 0x874624d6, &[]);
    assert!(
        mpeg.complete_callback(next.token, 1, 0, &mut memory)
            .is_err()
    );
    assert_eq!(mpeg.stats().contexts, 0);
    assert_eq!(mpeg.stats().rings, 0);
}

#[test]
fn recreating_a_context_releases_old_packets_and_preserves_the_ring_write_position() {
    let (mut mpeg, mut memory) = setup(2);
    let bytes = padded(pes(0xe0, b"old", None, None), 2048);
    let cb = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 1, 2], 1).unwrap());
    memory.load(cb.args[0], &bytes).unwrap();
    mpeg.complete_callback(cb.token, 1, 1, &mut memory).unwrap();
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 1);
    call(&mut mpeg, &mut memory, 0x606a4649, &[HANDLE]);
    assert_eq!(
        call(
            &mut mpeg,
            &mut memory,
            0xd8c5f121,
            &[HANDLE, WORK, 0x10000, RING, 512, 0, 0]
        ),
        0
    );
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 2);
    let cb = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 1, 2], 1).unwrap());
    assert_eq!(cb.args[0], DATA + 2048);
    memory
        .load(cb.args[0], &padded(pes(0xe0, b"new", None, None), 2048))
        .unwrap();
    mpeg.complete_callback(cb.token, 1, 1, &mut memory).unwrap();
    let packet = mpeg.take_pes(HANDLE, 0xe0, &memory).unwrap().unwrap();
    assert_eq!(packet.payload, b"new");
    assert_eq!(packet.source_start, 2048);
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 2);
}

#[test]
fn unregistering_a_stream_releases_its_queued_transport_ownership() {
    let (mut mpeg, mut memory) = setup(2);
    let video = call(&mut mpeg, &mut memory, 0x42560f23, &[HANDLE, 0, 0]);
    let cb = action(invoke(&mut mpeg, &mut memory, 0xb240a59e, &[RING, 1, 2], 1).unwrap());
    memory
        .load(
            cb.args[0],
            &padded(pes(0xe0, b"discard on unregister", None, None), 2048),
        )
        .unwrap();
    mpeg.complete_callback(cb.token, 1, 1, &mut memory).unwrap();
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 1);
    assert_eq!(
        call(&mut mpeg, &mut memory, 0x591a4aa2, &[HANDLE, video]),
        0
    );
    assert!(mpeg.take_pes(HANDLE, 0xe0, &memory).unwrap().is_none());
    assert_eq!(call(&mut mpeg, &mut memory, 0xb5f6dc87, &[RING]), 2);
}
