use psp::audio::{Audio, AudioCall, AudioError, OUTPUT_CAPACITY, OUTPUT_RATE};
use psp::memory::{USER_BASE, USER_END};
use psp::{Cpu, Import, Memory};

const PCM: u32 = USER_BASE + 0x10000;
const SECOND_PCM: u32 = PCM + 0x10000;

fn call(
    audio: &mut Audio,
    memory: &Memory,
    nid: u32,
    args: &[u32],
    now: u64,
    thread: u32,
    allowed: bool,
) -> AudioCall {
    let mut cpu = Cpu::new(USER_BASE);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    audio
        .invoke_with_wait_allowed(
            &Import {
                library: "sceAudio".into(),
                nid,
                stub: USER_BASE + 0x400,
            },
            &cpu,
            memory,
            now,
            thread,
            allowed,
        )
        .unwrap()
}
fn returned(result: AudioCall, value: u32) {
    assert_eq!(
        result,
        AudioCall {
            value,
            wait_until: None,
            retry: false
        }
    );
}
fn samples(memory: &mut Memory, address: u32, frames: &[[i16; 2]]) {
    let bytes: Vec<_> = frames
        .iter()
        .flat_map(|frame| frame.iter().flat_map(|sample| sample.to_le_bytes()))
        .collect();
    memory.load(address, &bytes).unwrap();
}
fn reserve(audio: &mut Audio, memory: &Memory, channel: u32, count: u32, format: u32) {
    returned(
        call(
            audio,
            memory,
            0x5ec8_1c55,
            &[channel, count, format],
            0,
            1,
            true,
        ),
        channel,
    );
}
fn rate48(audio: &mut Audio, memory: &Memory) {
    returned(call(audio, memory, 0xa2be_aa6c, &[48000], 0, 1, true), 0);
}

#[test]
fn unknown_audio_services_remain_explicit_errors() {
    let mut audio = Audio::new();
    let cpu = Cpu::new(USER_BASE);
    let memory = Memory::new();
    for (library, nid) in [
        ("sceAudio", 0x6d4b_ec68),
        ("sceSasCore", 0x5ec8_1c55),
        ("sceAudio", 0xffff_ffff),
    ] {
        let import = Import {
            library: library.into(),
            nid,
            stub: 0,
        };
        assert!(!Audio::supports(&import));
        assert!(matches!(
            audio.invoke(&import, &cpu, &memory, 0, 1),
            Err(AudioError::UnsupportedImport { .. })
        ));
    }
}

#[test]
fn reservations_have_eight_channels_and_validate_psp_format_and_lengths() {
    let mut audio = Audio::new();
    let memory = Memory::new();
    for expected in (0..8).rev() {
        returned(
            call(
                &mut audio,
                &memory,
                0x5ec8_1c55,
                &[u32::MAX, 64, 0],
                0,
                1,
                true,
            ),
            expected,
        );
    }
    returned(
        call(
            &mut audio,
            &memory,
            0x5ec8_1c55,
            &[u32::MAX, 64, 0],
            0,
            1,
            true,
        ),
        0x8026_0005,
    );
    returned(
        call(&mut audio, &memory, 0x5ec8_1c55, &[0, 64, 0], 0, 1, true),
        0x8026_0003,
    );
    returned(call(&mut audio, &memory, 0x6fc4_6853, &[3], 0, 1, true), 0);
    for invalid in [0, 63, 65, 65536, u32::MAX] {
        returned(
            call(
                &mut audio,
                &memory,
                0x5ec8_1c55,
                &[3, invalid, 0],
                0,
                1,
                true,
            ),
            0x8026_0006,
        );
    }
    returned(
        call(&mut audio, &memory, 0x5ec8_1c55, &[3, 64, 1], 0, 1, true),
        0x8026_0007,
    );
    reserve(&mut audio, &memory, 3, 65472, 0x10);
    returned(
        call(&mut audio, &memory, 0x6fc4_6853, &[8], 0, 1, true),
        0x8026_0003,
    );
}

#[test]
fn stereo_pcm_is_signed_little_endian_and_captured_once() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    reserve(&mut audio, &memory, 0, 64, 0);
    let expected: Vec<_> = (0..64).map(|i| [i16::MIN + i, i16::MAX - i]).collect();
    samples(&mut memory, PCM, &expected);
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[0, 0x8000, PCM | 0x4000_0000],
            0,
            1,
            true,
        ),
        64,
    );
    memory.fill(PCM, 256, 0).unwrap();
    audio.advance(1334);
    assert_eq!(audio.drain_pcm(usize::MAX), expected);
    assert_eq!(audio.stats().submitted_frames, 64);
    assert_eq!(audio.stats().clipped_frames, 0);
    returned(
        call(&mut audio, &memory, 0xe9d9_7901, &[0], 1334, 1, true),
        0,
    );
}

#[test]
fn mono_expands_to_stereo_and_panned_volume_uses_fixed_point_signed_scaling() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    reserve(&mut audio, &memory, 0, 64, 0x10);
    let mono: Vec<i16> = (0..64)
        .map(|i| if i % 2 == 0 { 1000 } else { -1001 })
        .collect();
    memory
        .load(
            PCM,
            &mono
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect::<Vec<_>>(),
        )
        .unwrap();
    returned(
        call(
            &mut audio,
            &memory,
            0xe2d5_6b2d,
            &[0, 0x4000, 0x8000, PCM],
            0,
            1,
            true,
        ),
        64,
    );
    audio.advance(1334);
    let pcm = audio.drain_pcm(64);
    assert_eq!(pcm[0], [500, 1000]);
    assert_eq!(pcm[1], [-501, -1001]);
}

#[test]
fn channels_accumulate_before_the_single_final_saturation() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    for (channel, value) in [(0, 30000), (1, 30000), (2, -30000)] {
        reserve(&mut audio, &memory, channel, 64, 0);
        samples(&mut memory, PCM, &[[value, -value]; 64]);
        returned(
            call(
                &mut audio,
                &memory,
                0x8c10_09b2,
                &[channel, 0x8000, PCM],
                0,
                1,
                true,
            ),
            64,
        );
    }
    audio.advance(667);
    assert!(
        audio
            .drain_pcm(32)
            .iter()
            .all(|sample| *sample == [30000, -30000])
    );
    reserve(&mut audio, &memory, 3, 64, 0);
    samples(&mut memory, PCM, &[[10000, -10000]; 64]);
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[3, 0x8000, PCM],
            667,
            1,
            true,
        ),
        64,
    );
    audio.advance(1334);
    assert!(
        audio
            .drain_pcm(32)
            .iter()
            .all(|sample| *sample == [32767, -32768])
    );
    assert_eq!(audio.stats().clipped_frames, 32);
}

#[test]
fn blocking_output_has_one_parked_caller_and_retry_does_not_duplicate_pcm() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    reserve(&mut audio, &memory, 0, 64, 0);
    samples(&mut memory, PCM, &[[100; 2]; 64]);
    samples(&mut memory, SECOND_PCM, &[[200; 2]; 64]);
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[0, 0x8000, PCM],
            0,
            1,
            true,
        ),
        64,
    );
    let waiting = call(
        &mut audio,
        &memory,
        0x136c_af51,
        &[0, 0x8000, SECOND_PCM],
        0,
        7,
        true,
    );
    assert_eq!(
        waiting,
        AudioCall {
            value: 64,
            wait_until: Some(1334),
            retry: true
        }
    );
    returned(
        call(
            &mut audio,
            &memory,
            0x136c_af51,
            &[0, 0x8000, PCM],
            0,
            8,
            true,
        ),
        0x8026_0002,
    );
    returned(
        call(&mut audio, &memory, 0xe9d9_7901, &[0], 0, 1, true),
        128,
    );
    returned(
        call(&mut audio, &memory, 0x6fc4_6853, &[0], 0, 1, true),
        0x8026_0002,
    );
    memory.fill(SECOND_PCM, 256, 0).unwrap();
    returned(
        call(
            &mut audio,
            &memory,
            0x136c_af51,
            &[0, 0x8000, SECOND_PCM],
            1334,
            7,
            false,
        ),
        64,
    );
    audio.advance(2667);
    let pcm = audio.drain_pcm(usize::MAX);
    assert_eq!(pcm.len(), 128);
    assert!(pcm[..64].iter().all(|sample| *sample == [100; 2]));
    assert!(pcm[64..].iter().all(|sample| *sample == [200; 2]));
    assert_eq!(audio.stats().submitted_frames, 128);
}

#[test]
fn rejected_callback_wait_preserves_the_existing_buffer_and_accepts_no_new_pcm() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    reserve(&mut audio, &memory, 0, 64, 0);
    samples(&mut memory, PCM, &[[100; 2]; 64]);
    returned(
        call(
            &mut audio,
            &memory,
            0x136c_af51,
            &[0, 0x8000, PCM],
            0,
            1,
            false,
        ),
        64,
    );
    returned(
        call(
            &mut audio,
            &memory,
            0x136c_af51,
            &[0, 0x8000, USER_END - 4],
            0,
            7,
            false,
        ),
        0x8002_01a7,
    );
    assert_eq!(audio.stats().submitted_frames, 64);
    returned(call(&mut audio, &memory, 0xe9d9_7901, &[0], 0, 1, true), 64);
    audio.advance(2667);
    let pcm = audio.drain_pcm(usize::MAX);
    assert!(pcm[..64].iter().all(|sample| *sample == [100; 2]));
    assert!(pcm[64..].iter().all(|sample| *sample == [0; 2]));
}

#[test]
fn release_keeps_a_buffer_playing_and_auto_reserve_waits_until_it_is_free() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    reserve(&mut audio, &memory, 7, 64, 0);
    samples(&mut memory, PCM, &[[123; 2]; 64]);
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[7, 0x8000, PCM],
            0,
            1,
            true,
        ),
        64,
    );
    returned(call(&mut audio, &memory, 0x6fc4_6853, &[7], 0, 1, true), 0);
    returned(
        call(
            &mut audio,
            &memory,
            0x5ec8_1c55,
            &[u32::MAX, 64, 0],
            0,
            1,
            true,
        ),
        6,
    );
    audio.advance(1334);
    assert!(audio.drain_pcm(64).iter().all(|sample| *sample == [123; 2]));
    returned(
        call(
            &mut audio,
            &memory,
            0x5ec8_1c55,
            &[u32::MAX, 64, 0],
            1334,
            1,
            true,
        ),
        7,
    );
}

#[test]
fn live_channel_volume_changes_affect_unplayed_samples_and_negative_volume_keeps_a_side() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    reserve(&mut audio, &memory, 0, 64, 0);
    samples(&mut memory, PCM, &[[1000; 2]; 64]);
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[0, 0x8000, PCM],
            0,
            1,
            true,
        ),
        64,
    );
    returned(
        call(
            &mut audio,
            &memory,
            0xb7e1_d8e7,
            &[0, u32::MAX, 0],
            667,
            1,
            true,
        ),
        0,
    );
    audio.advance(1334);
    let pcm = audio.drain_pcm(64);
    assert!(pcm[..32].iter().all(|sample| *sample == [1000; 2]));
    assert!(pcm[32..].iter().all(|sample| *sample == [1000, 0]));
    returned(
        call(
            &mut audio,
            &memory,
            0x13f5_92bc,
            &[0, u32::MAX, 1, PCM],
            1334,
            1,
            true,
        ),
        0x8026_000b,
    );
}

#[test]
fn null_pcm_output_preserves_the_two_distinct_rest_length_abis() {
    let mut audio = Audio::new();
    let memory = Memory::new();
    reserve(&mut audio, &memory, 0, 64, 0);
    returned(
        call(
            &mut audio,
            &memory,
            0x136c_af51,
            &[0, 0x8000, 0],
            0,
            1,
            true,
        ),
        64,
    );
    returned(call(&mut audio, &memory, 0xe9d9_7901, &[0], 0, 1, true), 64);
    returned(call(&mut audio, &memory, 0xb011_922f, &[0], 0, 1, true), 0);
    assert_eq!(audio.stats().submitted_frames, 0);
}

#[test]
fn malformed_pcm_and_invalid_arguments_leave_channels_usable() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    reserve(&mut audio, &memory, 0, 64, 0);
    for address in [PCM + 1, USER_END - 4, 4, u32::MAX] {
        returned(
            call(
                &mut audio,
                &memory,
                0x8c10_09b2,
                &[0, 0x8000, address],
                0,
                1,
                true,
            ),
            0x8002_00d3,
        );
    }
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[0, 0x10000, PCM],
            0,
            1,
            true,
        ),
        0x8026_000b,
    );
    returned(
        call(&mut audio, &memory, 0xa2be_aa6c, &[22050], 0, 1, true),
        0x8026_000a,
    );
    assert_eq!(audio.frequency(), 48000);
    assert_eq!(audio.stats().submitted_frames, 0);
    samples(&mut memory, PCM, &[[42; 2]; 64]);
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[0, 0x8000, PCM],
            0,
            1,
            true,
        ),
        64,
    );
    audio.advance(1334);
    assert!(audio.drain_pcm(64).iter().all(|sample| *sample == [42; 2]));
}

#[test]
fn output2_and_src_share_two_descriptors_and_retry_retains_the_original_length() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    returned(
        call(
            &mut audio,
            &memory,
            0x3855_3111,
            &[32, 24000, 2],
            0,
            1,
            true,
        ),
        0,
    );
    returned(
        call(&mut audio, &memory, 0x0156_2ba3, &[32], 0, 1, true),
        0x8026_8002,
    );
    let first: Vec<_> = (0..32).map(|n| [n, -n]).collect();
    samples(&mut memory, PCM, &first);
    samples(&mut memory, SECOND_PCM, &[[200; 2]; 32]);
    returned(
        call(&mut audio, &memory, 0xe072_7056, &[0x8000, PCM], 0, 1, true),
        32,
    );
    let wait = call(
        &mut audio,
        &memory,
        0x2d53_f36e,
        &[0x8000, SECOND_PCM],
        0,
        2,
        true,
    );
    assert_eq!(wait.wait_until, Some(1334));
    assert!(wait.retry);
    returned(
        call(&mut audio, &memory, 0xe072_7056, &[0x8000, PCM], 0, 3, true),
        0x8026_0002,
    );
    returned(call(&mut audio, &memory, 0x63f2_889c, &[64], 0, 1, true), 0);
    returned(call(&mut audio, &memory, 0x647c_ef33, &[], 0, 1, true), 128);
    returned(
        call(&mut audio, &memory, 0x4319_6845, &[], 0, 1, true),
        0x8026_8002,
    );
    memory.fill(SECOND_PCM, 128, 0).unwrap();
    returned(
        call(
            &mut audio,
            &memory,
            0x2d53_f36e,
            &[0x8000, SECOND_PCM],
            1334,
            2,
            false,
        ),
        32,
    );
    returned(
        call(&mut audio, &memory, 0x647c_ef33, &[], 1334, 1, true),
        64,
    );
    audio.advance(2667);
    let pcm = audio.drain_pcm(128);
    for (n, sample) in pcm[..64].iter().enumerate() {
        assert_eq!(*sample, first[n / 2]);
    }
    assert!(pcm[64..].iter().all(|sample| *sample == [200; 2]));
    returned(
        call(&mut audio, &memory, 0x5c37_c0ae, &[], 2667, 1, true),
        0,
    );
}

#[test]
fn src_rejected_callback_wait_does_not_arm_a_second_descriptor() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    returned(
        call(
            &mut audio,
            &memory,
            0x3855_3111,
            &[64, 48000, 2],
            0,
            1,
            true,
        ),
        0,
    );
    samples(&mut memory, PCM, &[[123; 2]; 64]);
    returned(
        call(
            &mut audio,
            &memory,
            0xe072_7056,
            &[0x8000, PCM],
            0,
            1,
            false,
        ),
        64,
    );
    returned(
        call(
            &mut audio,
            &memory,
            0xe072_7056,
            &[0x8000, PCM],
            0,
            2,
            false,
        ),
        0x8002_01a7,
    );
    returned(call(&mut audio, &memory, 0x647c_ef33, &[], 0, 1, true), 64);
    assert_eq!(audio.stats().submitted_frames, 64);
}

#[test]
fn src_null_output_waits_for_one_descriptor_to_retire_without_queuing_silence() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    returned(
        call(
            &mut audio,
            &memory,
            0x3855_3111,
            &[64, 48000, 2],
            0,
            1,
            true,
        ),
        0,
    );
    samples(&mut memory, PCM, &[[123; 2]; 64]);
    returned(
        call(&mut audio, &memory, 0xe072_7056, &[0x8000, PCM], 0, 1, true),
        64,
    );
    assert_eq!(
        call(&mut audio, &memory, 0xe072_7056, &[0x8000, 0], 0, 2, true).wait_until,
        Some(1334)
    );
    returned(
        call(
            &mut audio,
            &memory,
            0xe072_7056,
            &[0x8000, 0],
            1334,
            2,
            true,
        ),
        0,
    );
    assert_eq!(audio.stats().submitted_frames, 64);
}

#[test]
fn resampling_44100_hz_produces_the_exact_deterministic_48k_sequence() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    reserve(&mut audio, &memory, 0, 64, 0);
    let frames: Vec<_> = (0..64).map(|n| [n, -n]).collect();
    samples(&mut memory, PCM, &frames);
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[0, 0x8000, PCM],
            0,
            1,
            true,
        ),
        64,
    );
    audio.advance(1459);
    let pcm = audio.drain_pcm(usize::MAX);
    assert_eq!(pcm.len(), 70);
    for (index, sample) in pcm.iter().enumerate() {
        assert_eq!(*sample, frames[index * 44100 / OUTPUT_RATE as usize]);
    }
}

#[test]
fn canceling_a_parked_thread_discards_only_its_unsubmitted_normal_buffer() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    reserve(&mut audio, &memory, 0, 64, 0);
    samples(&mut memory, PCM, &[[10; 2]; 64]);
    samples(&mut memory, SECOND_PCM, &[[20; 2]; 64]);
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[0, 0x8000, PCM],
            0,
            1,
            true,
        ),
        64,
    );
    assert!(
        call(
            &mut audio,
            &memory,
            0x136c_af51,
            &[0, 0x8000, SECOND_PCM],
            0,
            2,
            true
        )
        .retry
    );
    audio.cancel_thread(2);
    returned(call(&mut audio, &memory, 0xe9d9_7901, &[0], 0, 1, true), 64);
    audio.advance(2667);
    let pcm = audio.drain_pcm(128);
    assert!(pcm[..64].iter().all(|sample| *sample == [10; 2]));
    assert!(pcm[64..].iter().all(|sample| *sample == [0; 2]));
}

#[test]
fn host_capture_is_bounded_and_large_idle_clock_jumps_do_not_loop_over_every_sample() {
    let mut audio = Audio::new();
    audio.advance(10_000_000);
    assert_eq!(audio.available_frames(), OUTPUT_CAPACITY);
    assert_eq!(audio.stats().rendered_frames, 480000);
    assert_eq!(audio.stats().dropped_host_frames, 432000);
    audio.advance(u64::MAX);
    assert_eq!(audio.available_frames(), OUTPUT_CAPACITY);
    assert_eq!(audio.drain_pcm(10), [[0; 2]; 10]);
    assert_eq!(audio.available_frames(), OUTPUT_CAPACITY - 10);
}

#[test]
fn src_and_normal_pcm_mix_on_one_host_timeline_with_separate_source_rates() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    reserve(&mut audio, &memory, 0, 64, 0);
    samples(&mut memory, PCM, &[[1000, -1000]; 64]);
    samples(&mut memory, SECOND_PCM, &[[2000, -2000]; 32]);
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[0, 0x8000, PCM],
            0,
            1,
            true,
        ),
        64,
    );
    returned(
        call(
            &mut audio,
            &memory,
            0x3855_3111,
            &[32, 24000, 2],
            0,
            1,
            true,
        ),
        0,
    );
    returned(
        call(
            &mut audio,
            &memory,
            0xe072_7056,
            &[0x4000, SECOND_PCM],
            0,
            1,
            true,
        ),
        32,
    );
    audio.advance(1334);
    assert!(
        audio
            .drain_pcm(64)
            .iter()
            .all(|sample| *sample == [2000, -2000])
    );
    assert_eq!(audio.stats().submitted_frames, 96);
}

#[test]
fn negative_volume_on_a_parked_call_uses_the_volume_at_promotion_time() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    rate48(&mut audio, &memory);
    reserve(&mut audio, &memory, 0, 64, 0);
    samples(&mut memory, PCM, &[[1000; 2]; 64]);
    returned(
        call(
            &mut audio,
            &memory,
            0x8c10_09b2,
            &[0, 0x8000, PCM],
            0,
            1,
            true,
        ),
        64,
    );
    assert!(
        call(
            &mut audio,
            &memory,
            0x136c_af51,
            &[0, u32::MAX, PCM],
            0,
            2,
            true
        )
        .retry
    );
    returned(
        call(
            &mut audio,
            &memory,
            0xb7e1_d8e7,
            &[0, 0x4000, 0x4000],
            0,
            1,
            true,
        ),
        0,
    );
    returned(
        call(
            &mut audio,
            &memory,
            0x136c_af51,
            &[0, u32::MAX, PCM],
            1334,
            2,
            true,
        ),
        64,
    );
    audio.advance(2667);
    assert!(
        audio
            .drain_pcm(128)
            .iter()
            .all(|sample| *sample == [500; 2])
    );
}

#[test]
fn src_argument_ranges_match_the_shared_output2_driver() {
    let mut audio = Audio::new();
    let memory = Memory::new();
    returned(
        call(
            &mut audio,
            &memory,
            0x3855_3111,
            &[32, 48000, 4],
            0,
            1,
            true,
        ),
        0x8000_0003,
    );
    returned(
        call(
            &mut audio,
            &memory,
            0x3855_3111,
            &[32, 48000, 1],
            0,
            1,
            true,
        ),
        0x8000_0104,
    );
    for count in [0, 16, 4112, u32::MAX] {
        returned(
            call(&mut audio, &memory, 0x0156_2ba3, &[count], 0, 1, true),
            0x8000_0104,
        );
    }
    returned(
        call(
            &mut audio,
            &memory,
            0x3855_3111,
            &[32, 11050, 2],
            0,
            1,
            true,
        ),
        0x8026_000a,
    );
    returned(
        call(
            &mut audio,
            &memory,
            0x3855_3111,
            &[0x8000_0020, 11025, 2],
            0,
            1,
            true,
        ),
        0,
    );
    returned(
        call(&mut audio, &memory, 0x63f2_889c, &[4112], 0, 1, true),
        0x8026_0006,
    );
    returned(
        call(
            &mut audio,
            &memory,
            0x2d53_f36e,
            &[0x100000, PCM],
            0,
            1,
            true,
        ),
        0x8026_000b,
    );
}

#[test]
fn cancelling_a_src_wait_does_not_discard_the_descriptor_already_armed() {
    let mut audio = Audio::new();
    let mut memory = Memory::new();
    returned(
        call(
            &mut audio,
            &memory,
            0x3855_3111,
            &[64, 48000, 2],
            0,
            1,
            true,
        ),
        0,
    );
    samples(&mut memory, PCM, &[[10; 2]; 64]);
    samples(&mut memory, SECOND_PCM, &[[20; 2]; 64]);
    returned(
        call(&mut audio, &memory, 0xe072_7056, &[0x8000, PCM], 0, 1, true),
        64,
    );
    assert!(
        call(
            &mut audio,
            &memory,
            0xe072_7056,
            &[0x8000, SECOND_PCM],
            0,
            2,
            true
        )
        .retry
    );
    audio.cancel_thread(2);
    audio.advance(2667);
    let pcm = audio.drain_pcm(128);
    assert!(pcm[..64].iter().all(|sample| *sample == [10; 2]));
    assert!(pcm[64..].iter().all(|sample| *sample == [20; 2]));
}
