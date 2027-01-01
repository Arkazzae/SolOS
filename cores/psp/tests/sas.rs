use psp::sas::{CORE_SIZE, Sas, SasError};
use psp::{Cpu, Import, Memory};

const BASE: u32 = 0x0880_4000;
const PCM: u32 = BASE + 0x4000;
const OUT: u32 = BASE + 0x10000;
const INIT: u32 = 0x4277_8a9f;
const RENDER: u32 = 0xa358_9d81;
const PCM_VOICE: u32 = 0xe1cd_9561;
const VAG: u32 = 0x9994_4089;
const ON: u32 = 0x76f0_1aca;
const OFF: u32 = 0xa0cf_2fa4;
const END: u32 = 0x68a4_6b95;
const HEIGHT: u32 = 0x74ae_582a;

fn invoke(sas: &mut Sas, memory: &mut Memory, nid: u32, args: &[u32]) -> Result<u32, SasError> {
    let mut cpu = Cpu::new(BASE);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    sas.invoke(
        &Import {
            library: "sceSasCore".into(),
            nid,
            stub: BASE + 0x2000,
        },
        &cpu,
        memory,
    )
}
fn call(sas: &mut Sas, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    invoke(sas, memory, nid, args).unwrap()
}
fn setup(grain: u32, mode: u32) -> (Sas, Memory) {
    let mut sas = Sas::new();
    let mut memory = Memory::new();
    assert_eq!(
        call(&mut sas, &mut memory, INIT, &[BASE, grain, 32, mode, 44100]),
        0
    );
    (sas, memory)
}
fn pcm(memory: &mut Memory, samples: &[i16]) {
    let bytes: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
    memory.load(PCM, &bytes).unwrap();
}
fn output(memory: &Memory, samples: usize) -> Vec<i16> {
    memory
        .read_copy(OUT, samples * 2)
        .unwrap()
        .chunks_exact(2)
        .map(|v| i16::from_le_bytes([v[0], v[1]]))
        .collect()
}
fn direct(sas: &mut Sas, memory: &mut Memory, voice: u32) {
    assert_eq!(
        call(sas, memory, 0x9ec3_676a, &[BASE, voice, 15, 0, 5, 5, 5]),
        0
    );
    assert_eq!(
        call(
            sas,
            memory,
            0x019b_25eb,
            &[BASE, voice, 15, 0x40000000, 0x40000000, 0x40000000, 0]
        ),
        0
    );
}

#[test]
fn init_validation_reinitialization_and_aliases_match_hardware_errors_atomically() {
    let (mut sas, mut memory) = setup(256, 0);
    assert_eq!(
        call(&mut sas, &mut memory, 0xbd11_b7c2, &[BASE | 0x40000000]),
        256
    );
    for (args, error) in [
        ([BASE + 1, 256, 32, 0, 44100], 0x80420005),
        ([0, 256, 32, 0, 44100], 0x80420005),
        ([0x09ffffc0, 256, 32, 0, 44100], 0x80420005),
        ([BASE, 0, 32, 0, 44100], 0x80420001),
        ([BASE, 65, 32, 0, 44100], 0x80420001),
        ([BASE, 2049, 32, 0, 44100], 0x80420001),
        ([BASE, 256, 0, 0, 44100], 0x80420002),
        ([BASE, 256, 33, 0, 44100], 0x80420002),
        ([BASE, 256, 32, 2, 44100], 0x80420003),
        ([BASE, 256, 32, 0, 48000], 0x80420004),
    ] {
        let before = sas.clone();
        let generation = memory.write_generation();
        assert_eq!(call(&mut sas, &mut memory, INIT, &args), error);
        assert_eq!(sas, before);
        assert_eq!(memory.write_generation(), generation);
    }
    assert_eq!(
        call(&mut sas, &mut memory, INIT, &[BASE, 512, 32, 1, 44100]),
        0
    );
    assert_eq!(call(&mut sas, &mut memory, 0xbd11_b7c2, &[BASE]), 512);
    assert_eq!(call(&mut sas, &mut memory, END, &[BASE]), u32::MAX);
    assert_eq!(
        call(&mut sas, &mut memory, HEIGHT, &[BASE + 0x1000, 0]),
        0x80420100
    );
    assert_eq!(CORE_SIZE, 3616);
}

#[test]
fn pcm_outputs_actual_samples_with_keyon_delay_loops_and_refreshes_endflag_only_on_render() {
    let (mut sas, mut memory) = setup(512, 0);
    let data: Vec<i16> = (0..256).map(|i| -1 - i).collect();
    pcm(&mut memory, &data);
    direct(&mut sas, &mut memory, 0);
    assert_eq!(
        call(
            &mut sas,
            &mut memory,
            PCM_VOICE,
            &[BASE, 0, PCM, 256, u32::MAX]
        ),
        0
    );
    assert_eq!(call(&mut sas, &mut memory, ON, &[BASE, 0]), 0);
    assert_eq!(call(&mut sas, &mut memory, END, &[BASE]), u32::MAX);
    assert_eq!(call(&mut sas, &mut memory, RENDER, &[BASE, OUT]), 0);
    let out = output(&memory, 1024);
    assert!(out[..64].iter().all(|v| *v == 0));
    assert_eq!(&out[64..70], &[0, 0, -2, -2, -3, -3]);
    assert_eq!(&out[0x11e * 2..0x11e * 2 + 2], &[-255, -255]);
    assert_eq!(&out[0x120 * 2..0x120 * 2 + 2], &[0, 0]);
    assert_eq!(call(&mut sas, &mut memory, END, &[BASE]), u32::MAX);
    for (loop_start, expected) in [(0, -1), (254, -255)] {
        assert_eq!(
            call(
                &mut sas,
                &mut memory,
                PCM_VOICE,
                &[BASE, 0, PCM, 256, loop_start]
            ),
            0
        );
        assert_eq!(call(&mut sas, &mut memory, ON, &[BASE, 0]), 0);
        assert_eq!(call(&mut sas, &mut memory, RENDER, &[BASE, OUT]), 0);
        assert_eq!(
            &output(&memory, 1024)[0x120 * 2..0x120 * 2 + 2],
            &[expected, expected]
        );
        assert_eq!(call(&mut sas, &mut memory, END, &[BASE]), u32::MAX - 1);
        assert_eq!(call(&mut sas, &mut memory, OFF, &[BASE, 0]), 0);
        call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    }
}

#[test]
fn vag_rendered_predictor_prefixes_match_psp_hardware_samples() {
    for (predictor, prefix) in [
        (0, [0x3000, 0x2000, 0x3000, 0x3000, 0x3000, 0x4000, 0x3000]),
        (1, [0x3000, 0x4d00, 0x7830, 0x7fff, 0x7fff, 0x7fff, 0x7fff]),
        (2, [0x3000, 0x7640, 0x7fff, 0x7fff, 0x7fff, 0x7fff, 0x7fff]),
        (3, [0x3000, 0x6980, 0x7fff, 0x7fff, 0x7fff, 0x7fff, 0x7fff]),
        (4, [0x3000, 0x7b80, 0x7fff, 0x7fff, 0x7fff, 0x7fff, 0x7fff]),
    ] {
        let (mut sas, mut memory) = setup(128, 0);
        let mut block = [0; 16];
        block[0] = predictor << 4;
        block[1] = 1;
        for (i, v) in block.iter_mut().enumerate().skip(2) {
            *v = ((i as u8) << 4) | 3;
        }
        memory.load(PCM, &block).unwrap();
        direct(&mut sas, &mut memory, 0);
        assert_eq!(call(&mut sas, &mut memory, VAG, &[BASE, 0, PCM, 16, 0]), 0);
        call(&mut sas, &mut memory, ON, &[BASE, 0]);
        call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
        let out = output(&memory, 256);
        assert_eq!(&out[64..66], &[0, 0]);
        for (index, value) in prefix.into_iter().enumerate() {
            assert_eq!(
                &out[(33 + index) * 2..(34 + index) * 2],
                &[value, value],
                "predictor {predictor}"
            );
        }
        assert_eq!(call(&mut sas, &mut memory, END, &[BASE]), u32::MAX);
    }
}

#[test]
fn vag_marked_loops_require_both_api_and_end_repeat_flag() {
    for (looping, end_flag, playing) in [(0, 3, false), (1, 3, true), (1, 1, false), (1, 7, false)]
    {
        let (mut sas, mut memory) = setup(128, 0);
        let mut blocks = [0x11; 32];
        blocks[0] = 12;
        blocks[1] = 6;
        blocks[16] = 12;
        blocks[17] = end_flag;
        blocks[18..].fill(0x22);
        memory.load(PCM, &blocks).unwrap();
        direct(&mut sas, &mut memory, 0);
        call(&mut sas, &mut memory, VAG, &[BASE, 0, PCM, 32, looping]);
        call(&mut sas, &mut memory, ON, &[BASE, 0]);
        call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
        let out = output(&memory, 256);
        assert_eq!(&out[33 * 2..34 * 2], &[1, 1]);
        assert_eq!(&out[61 * 2..62 * 2], &[2, 2]);
        assert_eq!(
            &out[89 * 2..90 * 2],
            if playing { &[1, 1] } else { &[0, 0] }
        );
        assert_eq!(
            call(&mut sas, &mut memory, END, &[BASE]),
            if playing { u32::MAX - 1 } else { u32::MAX }
        );
    }
}

#[test]
fn live_pcm_changes_are_read_on_later_grains() {
    let (mut sas, mut memory) = setup(64, 0);
    pcm(&mut memory, &[1000; 256]);
    direct(&mut sas, &mut memory, 0);
    call(&mut sas, &mut memory, PCM_VOICE, &[BASE, 0, PCM, 256, 0]);
    call(&mut sas, &mut memory, ON, &[BASE, 0]);
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    memory.write_u16(PCM + 34 * 2, 2222).unwrap();
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    assert_eq!(&output(&memory, 128)[4..6], &[2222, 2222]);
}

#[test]
fn pitch_fraction_and_zero_control_real_source_progression() {
    for (pitch, expected) in [
        (0, vec![1000, 1000, 1000]),
        (0x800, vec![1050, 1100, 1150]),
        (0x1000, vec![1100, 1200, 1300]),
        (0x2000, vec![1200, 1400, 1600]),
    ] {
        let (mut sas, mut memory) = setup(64, 0);
        let data: Vec<i16> = (0..64).map(|i| 1000 + i * 100).collect();
        pcm(&mut memory, &data);
        direct(&mut sas, &mut memory, 0);
        call(&mut sas, &mut memory, PCM_VOICE, &[BASE, 0, PCM, 64, 0]);
        assert_eq!(
            call(&mut sas, &mut memory, 0xad84_d37f, &[BASE, 0, pitch]),
            0
        );
        call(&mut sas, &mut memory, ON, &[BASE, 0]);
        call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
        let out = output(&memory, 128);
        assert_eq!((33..36).map(|i| out[i * 2]).collect::<Vec<_>>(), expected);
    }
}

#[test]
fn voice_mix_accumulates_before_final_clipping_and_supports_signed_panning() {
    let (mut sas, mut memory) = setup(64, 0);
    for (voice, value) in [(0, 30000i16), (1, 30000), (2, -30000)] {
        let address = PCM + voice * 128;
        memory.load(address, &value.to_le_bytes()).unwrap();
        direct(&mut sas, &mut memory, voice);
        call(
            &mut sas,
            &mut memory,
            PCM_VOICE,
            &[BASE, voice, address, 1, 0],
        );
        call(&mut sas, &mut memory, ON, &[BASE, voice]);
    }
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    assert_eq!(&output(&memory, 128)[66..68], &[30000, 30000]);
    assert_eq!(sas.stats().clipped_samples, 0);
    call(&mut sas, &mut memory, OFF, &[BASE, 2]);
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    assert_eq!(&output(&memory, 128)[2..4], &[i16::MAX, i16::MAX]);
    assert!(sas.stats().clipped_samples > 0);
    let (mut sas, mut memory) = setup(64, 0);
    pcm(&mut memory, &[1000]);
    direct(&mut sas, &mut memory, 0);
    call(&mut sas, &mut memory, PCM_VOICE, &[BASE, 0, PCM, 1, 0]);
    call(
        &mut sas,
        &mut memory,
        0x440c_a7d8,
        &[BASE, 0, (-4096i32) as u32, 2048, 0, 0],
    );
    call(&mut sas, &mut memory, ON, &[BASE, 0]);
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    assert_eq!(&output(&memory, 128)[66..68], &[-1000, 500]);
}

#[test]
fn multichannel_output_is_four_planar_real_sample_streams_with_exact_extent() {
    let (mut sas, mut memory) = setup(64, 1);
    pcm(&mut memory, &[8000]);
    direct(&mut sas, &mut memory, 0);
    call(&mut sas, &mut memory, PCM_VOICE, &[BASE, 0, PCM, 1, 0]);
    call(
        &mut sas,
        &mut memory,
        0x440c_a7d8,
        &[BASE, 0, 4096, 2048, (-2048i32) as u32, 1024],
    );
    call(&mut sas, &mut memory, ON, &[BASE, 0]);
    memory.fill(OUT, 520, 0x5a).unwrap();
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    let out = output(&memory, 256);
    assert_eq!(
        [out[33], out[64 + 33], out[128 + 33], out[192 + 33]],
        [8000, 4000, -4000, 2000]
    );
    assert_eq!(memory.read_copy(OUT + 512, 8).unwrap(), [0x5a; 8]);
    let before = sas.clone();
    let previous = memory.read_copy(OUT, 512).unwrap();
    assert_eq!(
        call(&mut sas, &mut memory, 0x50a1_4dfc, &[BASE, OUT, 4096, 4096]),
        0x80000004
    );
    assert_eq!(sas, before);
    assert_eq!(memory.read_copy(OUT, 512).unwrap(), previous);
}

#[test]
fn core_with_mix_scales_existing_pcm_and_adds_synthesized_audio() {
    let (mut sas, mut memory) = setup(64, 0);
    pcm(&mut memory, &[1000]);
    direct(&mut sas, &mut memory, 0);
    call(&mut sas, &mut memory, PCM_VOICE, &[BASE, 0, PCM, 1, 0]);
    call(&mut sas, &mut memory, ON, &[BASE, 0]);
    let old: Vec<u8> = [100i16, -100]
        .repeat(64)
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    memory.load(OUT, &old).unwrap();
    assert_eq!(
        call(&mut sas, &mut memory, 0x50a1_4dfc, &[BASE, OUT, 2048, 4096]),
        0
    );
    let out = output(&memory, 128);
    assert_eq!(&out[..2], &[50, -100]);
    assert_eq!(&out[66..68], &[1050, 900]);
}

#[test]
fn paused_voice_does_not_consume_source_or_envelope_and_keyoff_runs_release() {
    let (mut sas, mut memory) = setup(64, 0);
    let data: Vec<i16> = (0..256).map(|i| 1000 + i).collect();
    pcm(&mut memory, &data);
    direct(&mut sas, &mut memory, 0);
    call(&mut sas, &mut memory, PCM_VOICE, &[BASE, 0, PCM, 256, 0]);
    call(&mut sas, &mut memory, ON, &[BASE, 0]);
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    assert_eq!(call(&mut sas, &mut memory, 0x787d_04d5, &[BASE, 1, 1]), 0);
    assert_eq!(call(&mut sas, &mut memory, ON, &[BASE, 0]), 0x80420016);
    let height = call(&mut sas, &mut memory, HEIGHT, &[BASE, 0]);
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    assert_eq!(output(&memory, 128), vec![0; 128]);
    assert_eq!(call(&mut sas, &mut memory, HEIGHT, &[BASE, 0]), height);
    call(&mut sas, &mut memory, 0x787d_04d5, &[BASE, 1, 0]);
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    assert_eq!(&output(&memory, 128)[..2], &[1032, 1032]);
    call(
        &mut sas,
        &mut memory,
        0x9ec3_676a,
        &[BASE, 0, 8, 0, 0, 0, 1],
    );
    call(
        &mut sas,
        &mut memory,
        0x019b_25eb,
        &[BASE, 0, 8, 0, 0, 0, 0x08000000],
    );
    assert_eq!(call(&mut sas, &mut memory, OFF, &[BASE, 0]), 0);
    assert_eq!(call(&mut sas, &mut memory, OFF, &[BASE, 0]), 0x80420016);
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    assert_eq!(call(&mut sas, &mut memory, HEIGHT, &[BASE, 0]), 0);
    assert_eq!(call(&mut sas, &mut memory, END, &[BASE]), u32::MAX);
    assert!(output(&memory, 128)[16..].iter().all(|v| *v == 0));
}

#[test]
fn envelope_heights_match_hardware_keyon_and_keyoff_grains() {
    let (mut sas, mut memory) = setup(128, 0);
    pcm(&mut memory, &[1000; 256]);
    call(&mut sas, &mut memory, PCM_VOICE, &[BASE, 0, PCM, 256, 0]);
    call(
        &mut sas,
        &mut memory,
        0x9ec3_676a,
        &[BASE, 0, 15, 0, 1, 1, 1],
    );
    call(
        &mut sas,
        &mut memory,
        0x019b_25eb,
        &[BASE, 0, 15, 0x1000, 0x1000, 0x1000, 0x1000],
    );
    call(&mut sas, &mut memory, 0x5f95_29f6, &[BASE, 0, 0x12345678]);
    call(&mut sas, &mut memory, ON, &[BASE, 0]);
    for height in [0x60000, 0xe0000, 0x160000, 0x1e0000] {
        call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
        assert_eq!(call(&mut sas, &mut memory, HEIGHT, &[BASE, 0]), height);
    }
    call(&mut sas, &mut memory, OFF, &[BASE, 0]);
    call(&mut sas, &mut memory, RENDER, &[BASE, OUT]);
    assert_eq!(call(&mut sas, &mut memory, HEIGHT, &[BASE, 0]), 0x160000);
    memory.fill(OUT + 0x1000, 132, 0xcc).unwrap();
    assert_eq!(
        call(&mut sas, &mut memory, 0x07f5_8c24, &[BASE, OUT + 0x1000]),
        0
    );
    assert_eq!(memory.read_u32(OUT + 0x1000).unwrap(), 0x160000);
    assert_eq!(memory.read_u32(OUT + 0x107c).unwrap(), 0);
    assert_eq!(memory.read_u32(OUT + 0x1080).unwrap(), 0xcccccccc);
}

#[test]
fn invalid_parameters_do_not_partially_update_voice_or_envelope() {
    let (mut sas, mut memory) = setup(64, 0);
    direct(&mut sas, &mut memory, 0);
    for (nid, args, error) in [
        (PCM_VOICE, vec![BASE, 32, PCM, 1, 0], 0x80420010),
        (PCM_VOICE, vec![BASE, 0, PCM, 0, 0], 0x8042001a),
        (PCM_VOICE, vec![BASE, 0, PCM, 65537, 0], 0x8042001a),
        (PCM_VOICE, vec![BASE, 0, PCM, 1, 1], 0x80420015),
        (VAG, vec![BASE, 0, PCM, 17, 0], 0x80420014),
        (VAG, vec![BASE, 0, PCM, 16, 2], 0x80420015),
        (0xad84_d37f, vec![BASE, 0, 0x4001], 0x80420012),
        (0x440c_a7d8, vec![BASE, 0, 4096, 4097, 0, 0], 0x80420018),
        (0x9ec3_676a, vec![BASE, 0, 15, 0, 1, 1, 0], 0x80420013),
        (
            0x019b_25eb,
            vec![BASE, 0, 15, 1, 2, 3, u32::MAX],
            0x80420019,
        ),
        (0xcbcd_4f79, vec![BASE, 0, 0, 1 << 13], 0x80420013),
    ] {
        let before = sas.clone();
        assert_eq!(call(&mut sas, &mut memory, nid, &args), error);
        assert_eq!(sas, before);
    }
    let before = sas.clone();
    call(
        &mut sas,
        &mut memory,
        0x019b_25eb,
        &[BASE, 0, 0, u32::MAX, u32::MAX, u32::MAX, u32::MAX],
    );
    assert_eq!(sas, before);
    call(
        &mut sas,
        &mut memory,
        0x9ec3_676a,
        &[BASE, 0, 0, u32::MAX, u32::MAX, u32::MAX, u32::MAX],
    );
    assert_eq!(sas, before);
}

#[test]
fn rendering_failures_leave_all_voices_destination_and_statistics_unchanged() {
    let (mut sas, mut memory) = setup(64, 0);
    pcm(&mut memory, &[1000]);
    direct(&mut sas, &mut memory, 0);
    call(&mut sas, &mut memory, PCM_VOICE, &[BASE, 0, PCM, 1, 0]);
    call(&mut sas, &mut memory, ON, &[BASE, 0]);
    let before = sas.clone();
    memory.load(0x09fffff8, &[0x5a; 8]).unwrap();
    assert_eq!(
        call(&mut sas, &mut memory, RENDER, &[BASE, 0x09fffff8]),
        0x80420005
    );
    assert_eq!(sas, before);
    assert_eq!(memory.read_copy(0x09fffff8, 8).unwrap(), [0x5a; 8]);
    // The hardware accepts a descriptor without dereferencing its source.
    direct(&mut sas, &mut memory, 1);
    call(&mut sas, &mut memory, PCM_VOICE, &[BASE, 1, 0, 1, 0]);
    call(&mut sas, &mut memory, ON, &[BASE, 1]);
    memory.fill(OUT, 256, 0xa5).unwrap();
    let before = sas.clone();
    assert_eq!(
        call(&mut sas, &mut memory, RENDER, &[BASE, OUT]),
        0x80420005
    );
    assert_eq!(sas, before);
    assert_eq!(memory.read_copy(OUT, 256).unwrap(), [0xa5; 256]);
    let mut block = [0; 16];
    block[0] = 0x50;
    memory.load(PCM + 128, &block).unwrap();
    call(&mut sas, &mut memory, VAG, &[BASE, 1, PCM + 128, 16, 0]);
    let before = sas.clone();
    assert!(matches!(
        invoke(&mut sas, &mut memory, RENDER, &[BASE, OUT]),
        Err(SasError::UnsupportedAdpcm {
            predictor: 5,
            shift: 0
        })
    ));
    assert_eq!(sas, before);
    assert_eq!(memory.read_copy(OUT, 256).unwrap(), [0xa5; 256]);
}

#[test]
fn unknown_codecs_and_invalid_effects_do_not_become_silent_success() {
    let (mut sas, mut memory) = setup(64, 0);
    let before = sas.clone();
    assert_eq!(
        call(&mut sas, &mut memory, 0x33d4_ab37, &[BASE, 9]),
        0x80420020
    );
    assert_eq!(sas, before);
    assert!(matches!(
        invoke(&mut sas, &mut memory, 0x4aa9_ead6, &[BASE, 0, PCM]),
        Err(SasError::UnsupportedImport { .. })
    ));
    assert_eq!(sas, before);
    assert_eq!(
        call(&mut sas, &mut memory, 0x33d4_ab37, &[BASE, u32::MAX]),
        0
    );
}

fn effect_setup(kind: u32, grain: u32) -> (Sas, Memory) {
    let (mut sas, mut memory) = setup(grain, 0);
    // The first nonzero input is source frame 1: after the measured startup,
    // frame 33 has reached full envelope height and excites a single impulse.
    pcm(&mut memory, &[0, 16384]);
    direct(&mut sas, &mut memory, 0);
    assert_eq!(
        call(
            &mut sas,
            &mut memory,
            PCM_VOICE,
            &[BASE, 0, PCM, 2, u32::MAX]
        ),
        0
    );
    assert_eq!(
        call(
            &mut sas,
            &mut memory,
            0x440c_a7d8,
            &[BASE, 0, 0x1000, 0x800, 0x1000, 0x800]
        ),
        0
    );
    assert_eq!(call(&mut sas, &mut memory, 0x33d4_ab37, &[BASE, kind]), 0);
    assert_eq!(
        call(&mut sas, &mut memory, 0xd5a2_29c9, &[BASE, 0x1000, 0x1000]),
        0
    );
    assert_eq!(call(&mut sas, &mut memory, 0xf983_b186, &[BASE, 0, 1]), 0);
    assert_eq!(call(&mut sas, &mut memory, ON, &[BASE, 0]), 0);
    (sas, memory)
}

fn effect_frames(sas: &mut Sas, memory: &mut Memory, count: usize) -> Vec<[i16; 2]> {
    let grain = call(sas, memory, 0xbd11_b7c2, &[BASE]) as usize;
    assert!(count.is_multiple_of(grain));
    let mut frames = Vec::with_capacity(count);
    for _ in 0..count / grain {
        assert_eq!(call(sas, memory, RENDER, &[BASE, OUT]), 0);
        frames.extend(
            output(memory, grain * 2)
                .chunks_exact(2)
                .map(|sample| [sample[0], sample[1]]),
        );
    }
    frames
}

#[test]
fn delay_consumes_send_volume_and_emits_a_real_delayed_impulse_after_voice_end() {
    let (mut sas, mut memory) = effect_setup(7, 64);
    assert_eq!(
        call(&mut sas, &mut memory, 0xd5a2_29c9, &[BASE, 0x800, 0x800]),
        0
    );
    assert_eq!(call(&mut sas, &mut memory, 0x267a_6dd2, &[BASE, 0, 128]), 0);
    let frames = effect_frames(&mut sas, &mut memory, 1024);
    assert_eq!(frames[33 + 441], [8192, 4096]);
    assert_eq!(frames.iter().filter(|sample| **sample != [0, 0]).count(), 1);
    assert_eq!(call(&mut sas, &mut memory, END, &[BASE]), u32::MAX);
    // A dry-only voice cannot excite an effect if both send volumes are zero.
    let (mut sas, mut memory) = effect_setup(7, 64);
    call(
        &mut sas,
        &mut memory,
        0x440c_a7d8,
        &[BASE, 0, 0x1000, 0x1000, 0, 0],
    );
    assert!(
        effect_frames(&mut sas, &mut memory, 1024)
            .iter()
            .all(|frame| *frame == [0, 0])
    );
}

#[test]
fn echo_delay_and_feedback_control_real_repeats_across_grain_boundaries() {
    let (mut sas, mut memory) = effect_setup(6, 64);
    call(&mut sas, &mut memory, 0x267a_6dd2, &[BASE, 2, 64]);
    let frames = effect_frames(&mut sas, &mut memory, 4096);
    assert_eq!(frames[33 + 1323], [16384, 8192]);
    assert_eq!(frames[33 + 2646], [8192, 4096]);
    assert_eq!(frames[33 + 3969], [4096, 2048]);
    assert_eq!(frames.iter().filter(|sample| **sample != [0, 0]).count(), 3);
    assert_eq!(call(&mut sas, &mut memory, END, &[BASE]), u32::MAX);
}

#[test]
fn every_effect_preset_has_a_nonzero_distinct_impulse_response() {
    let mut responses = Vec::new();
    for kind in 0..=8 {
        let (mut sas, mut memory) = effect_setup(kind, 256);
        call(&mut sas, &mut memory, 0x267a_6dd2, &[BASE, 0, 64]);
        let frames = effect_frames(&mut sas, &mut memory, 8192);
        let first = frames.iter().position(|sample| *sample != [0, 0]).unwrap();
        let expected_first = [386, 272, 634, 1124, 1456, 2414, 474, 474, 122][kind as usize];
        assert_eq!(first, expected_first);
        if !matches!(kind, 6 | 7) {
            assert!(
                frames[4096..].iter().any(|sample| *sample != [0, 0]),
                "missing tail for preset {kind}"
            );
        }
        assert!(
            !responses.contains(&frames),
            "duplicate effect preset {kind}"
        );
        responses.push(frames);
    }
}

#[test]
fn dry_and_wet_gates_mix_independently_and_wet_mute_does_not_freeze_a_tail() {
    let (sas, mut memory) = effect_setup(6, 64);
    let mut configured = sas;
    call(&mut configured, &mut memory, 0x267a_6dd2, &[BASE, 0, 64]);
    let mut streams = Vec::new();
    for (dry, wet) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let mut sas = configured.clone();
        call(&mut sas, &mut memory, 0xf983_b186, &[BASE, dry, wet]);
        streams.push(effect_frames(&mut sas, &mut memory, 1024));
    }
    assert!(streams[0].iter().all(|sample| *sample == [0, 0]));
    assert_eq!(streams[1][33], [16384, 8192]);
    assert_eq!(
        streams[1]
            .iter()
            .filter(|sample| **sample != [0, 0])
            .count(),
        1
    );
    for ((mixed, dry), wet) in streams[3].iter().zip(&streams[1]).zip(&streams[2]) {
        for ((mixed, dry), wet) in mixed.iter().zip(dry).zip(wet) {
            assert_eq!(i32::from(*mixed), i32::from(*dry) + i32::from(*wet));
        }
    }
    let mut muted = configured;
    call(&mut muted, &mut memory, 0xf983_b186, &[BASE, 0, 0]);
    assert!(
        effect_frames(&mut muted, &mut memory, 512)
            .iter()
            .all(|sample| *sample == [0, 0])
    );
    call(&mut muted, &mut memory, 0xf983_b186, &[BASE, 0, 1]);
    assert_eq!(
        effect_frames(&mut muted, &mut memory, 512),
        streams[2][512..]
    );
}

#[test]
fn effect_volume_scales_stereo_tails_without_muting_or_resetting_the_network() {
    let (mut sas, mut memory) = effect_setup(6, 64);
    call(&mut sas, &mut memory, 0x267a_6dd2, &[BASE, 0, 64]);
    call(&mut sas, &mut memory, 0xd5a2_29c9, &[BASE, 0, 0]);
    assert!(
        effect_frames(&mut sas, &mut memory, 512)
            .iter()
            .all(|sample| *sample == [0, 0])
    );
    call(&mut sas, &mut memory, 0xd5a2_29c9, &[BASE, 0x800, 0x400]);
    let frames = effect_frames(&mut sas, &mut memory, 512);
    assert_eq!(frames[33 + 882 - 512], [4096, 1024]);
}

#[test]
fn type_transitions_clear_history_but_reselecting_the_same_type_preserves_it() {
    let (mut original, mut memory) = effect_setup(6, 64);
    call(&mut original, &mut memory, 0x267a_6dd2, &[BASE, 0, 64]);
    effect_frames(&mut original, &mut memory, 256);
    let mut same = original.clone();
    call(&mut same, &mut memory, 0x33d4_ab37, &[BASE, 6]);
    assert_eq!(same, original);
    let expected = effect_frames(&mut original, &mut memory, 1024);
    assert_eq!(effect_frames(&mut same, &mut memory, 1024), expected);
    for kind in [u32::MAX, 7, 4] {
        let mut changed = same.clone();
        call(&mut changed, &mut memory, 0x33d4_ab37, &[BASE, kind]);
        assert!(
            effect_frames(&mut changed, &mut memory, 4096)
                .iter()
                .all(|sample| *sample == [0, 0])
        );
    }
}

#[test]
fn parameter_changes_reuse_history_and_maximum_echo_delay_is_bounded_and_live() {
    let (mut sas, mut memory) = effect_setup(6, 64);
    call(&mut sas, &mut memory, 0x267a_6dd2, &[BASE, 2, 0]);
    effect_frames(&mut sas, &mut memory, 256);
    call(&mut sas, &mut memory, 0x267a_6dd2, &[BASE, 0, 0]);
    let frames = effect_frames(&mut sas, &mut memory, 256);
    assert_eq!(frames[33 + 441 - 256], [16384, 8192]);
    let (mut sas, mut memory) = effect_setup(6, 2048);
    call(&mut sas, &mut memory, 0x267a_6dd2, &[BASE, 128, 128]);
    let frames = effect_frames(&mut sas, &mut memory, 57344);
    assert_eq!(frames[33 + 129 * 441], [16384, 8192]);
    assert_eq!(frames.iter().filter(|frame| **frame != [0, 0]).count(), 1);
}

#[test]
fn invalid_effect_parameters_and_render_failures_preserve_active_tail_and_guest_output() {
    let (mut sas, mut memory) = effect_setup(6, 64);
    call(&mut sas, &mut memory, 0x267a_6dd2, &[BASE, 0, 64]);
    effect_frames(&mut sas, &mut memory, 256);
    for (nid, args, error) in [
        (0x33d4_ab37, vec![BASE, 9], 0x80420020),
        (0x267a_6dd2, vec![BASE, 129, 64], 0x80420022),
        (0x267a_6dd2, vec![BASE, 1, 129], 0x80420021),
        (0xd5a2_29c9, vec![BASE, 1, 0x1001], 0x80420023),
    ] {
        let before = sas.clone();
        let generation = memory.write_generation();
        assert_eq!(call(&mut sas, &mut memory, nid, &args), error);
        assert_eq!(sas, before);
        assert_eq!(memory.write_generation(), generation);
    }
    let before = sas.clone();
    assert_eq!(
        call(&mut sas, &mut memory, RENDER, &[BASE, 0x09ff_ff80]),
        0x80420005
    );
    assert_eq!(sas, before);
    // Add a voice whose data is invalid; the existing effect history must not
    // advance even if an earlier voice has already been mixed successfully.
    call(
        &mut sas,
        &mut memory,
        PCM_VOICE,
        &[BASE, 1, 0, 32, u32::MAX],
    );
    call(&mut sas, &mut memory, ON, &[BASE, 1]);
    let before = sas.clone();
    memory.load(OUT, &[0xa5; 256]).unwrap();
    assert_eq!(
        call(&mut sas, &mut memory, RENDER, &[BASE, OUT]),
        0x80420005
    );
    assert_eq!(sas, before);
    assert_eq!(memory.read_copy(OUT, 256).unwrap(), [0xa5; 256]);
}

#[test]
fn multichannel_exports_unprocessed_send_planes_and_reinitialization_clears_tails() {
    let (mut sas, mut memory) = effect_setup(7, 64);
    call(&mut sas, &mut memory, 0xe855_bf76, &[BASE, 1]);
    assert_eq!(call(&mut sas, &mut memory, RENDER, &[BASE, OUT]), 0);
    let planes = output(&memory, 256);
    for (channel, expected) in [16384, 8192, 16384, 8192].into_iter().enumerate() {
        assert_eq!(planes[channel * 64 + 33], expected);
    }
    call(&mut sas, &mut memory, 0xe855_bf76, &[BASE, 0]);
    assert_eq!(
        effect_frames(&mut sas, &mut memory, 512)[33 + 441 - 64],
        [16384, 8192]
    );
    call(&mut sas, &mut memory, INIT, &[BASE, 64, 32, 0, 44100]);
    call(&mut sas, &mut memory, 0x33d4_ab37, &[BASE, 6]);
    call(&mut sas, &mut memory, 0xf983_b186, &[BASE, 0, 1]);
    call(&mut sas, &mut memory, 0xd5a2_29c9, &[BASE, 0x1000, 0x1000]);
    assert!(
        effect_frames(&mut sas, &mut memory, 1024)
            .iter()
            .all(|sample| *sample == [0, 0])
    );
}

#[test]
fn hall_tail_is_independent_of_grain_size_and_spatial_parameters_change_the_signal() {
    let mut reference = None;
    for grain in [64, 256, 512] {
        let (mut sas, mut memory) = effect_setup(4, grain);
        let frames = effect_frames(&mut sas, &mut memory, 8192);
        if let Some(reference) = &reference {
            assert_eq!(&frames, reference);
        } else {
            reference = Some(frames);
        }
    }
    let reference = reference.unwrap();
    let (mut sas, mut memory) = effect_setup(4, 256);
    call(&mut sas, &mut memory, 0x267a_6dd2, &[BASE, 10, 0]);
    let delayed = effect_frames(&mut sas, &mut memory, 8192);
    assert_eq!(&delayed[80..], &reference[..8192 - 80]);
    let (mut sas, mut memory) = effect_setup(4, 256);
    call(&mut sas, &mut memory, 0x267a_6dd2, &[BASE, 0, 128]);
    let sustained = effect_frames(&mut sas, &mut memory, 8192);
    let energy = |frames: &[[i16; 2]]| -> i64 {
        frames[4096..]
            .iter()
            .flatten()
            .map(|&sample| i64::from(sample).abs())
            .sum()
    };
    assert!(energy(&sustained) > energy(&reference));
}

#[test]
fn wet_mix_is_added_to_existing_pcm_before_one_final_clamp() {
    let (mut sas, mut memory) = effect_setup(7, 64);
    effect_frames(&mut sas, &mut memory, 448);
    // The reflection arrives 26 frames into the next grain. Add it to the
    // existing guest block through CoreWithMix, rather than replacing it.
    let pcm: Vec<_> = [20000i16; 128]
        .into_iter()
        .flat_map(i16::to_le_bytes)
        .collect();
    memory.load(OUT, &pcm).unwrap();
    assert_eq!(
        call(
            &mut sas,
            &mut memory,
            0x50a1_4dfc,
            &[BASE, OUT, 0x1000, 0x800]
        ),
        0
    );
    let output = output(&memory, 128);
    assert_eq!(&output[26 * 2..27 * 2], &[32767, 18192]);
    assert_eq!(&output[..2], &[20000, 10000]);
    assert_eq!(sas.stats().clipped_samples, 1);
}

#[test]
fn cores_are_bounded_and_reinitialization_does_not_consume_another_slot() {
    let mut sas = Sas::new();
    let mut memory = Memory::new();
    for index in 0..16 {
        assert_eq!(
            call(
                &mut sas,
                &mut memory,
                INIT,
                &[BASE + index * 0x1000, 64, 32, 0, 44100]
            ),
            0
        );
    }
    let before = sas.clone();
    assert_eq!(
        call(
            &mut sas,
            &mut memory,
            INIT,
            &[BASE + 16 * 0x1000, 64, 32, 0, 44100]
        ),
        0x80420030
    );
    assert_eq!(sas, before);
    assert_eq!(
        call(&mut sas, &mut memory, INIT, &[BASE, 512, 32, 0, 44100]),
        0
    );
    assert_eq!(call(&mut sas, &mut memory, 0xbd11_b7c2, &[BASE]), 512);
}
