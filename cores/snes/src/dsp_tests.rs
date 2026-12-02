use super::*;

fn tone() -> (Dsp, Vec<u8>) {
    let mut ram = vec![0; 65536];
    ram[0x1000..0x1004].copy_from_slice(&[0, 0x20, 0, 0x20]);
    ram[0x2000..0x2009].copy_from_slice(&[0xc3, 0x77, 0x77, 0x99, 0x99, 0x77, 0x77, 0x99, 0x99]);
    let mut dsp = Dsp::new();
    for (reg, value) in [
        (0x6c, 0x20),
        (0x0c, 127),
        (0x1c, 127),
        (0, 127),
        (1, 127),
        (2, 0),
        (3, 0x10),
        (4, 0),
        (5, 0),
        (7, 127),
        (0x5d, 0x10),
        (0x4c, 1),
    ] {
        dsp.write(reg, value);
    }
    (dsp, ram)
}

#[test]
fn looping_brr_has_expected_frequency_stereo_and_end_flags() {
    let (mut dsp, mut ram) = tone();
    for _ in 0..1088 {
        dsp.tick(&mut ram, true);
    }
    let left: Vec<_> = dsp.samples[128..].chunks_exact(2).map(|p| p[0]).collect();
    let crossings = left.windows(2).filter(|v| v[0] < 0 && v[1] >= 0).count();
    assert!(
        (127..=128).contains(&crossings),
        "two 8-sample waves per BRR block at 32 kHz: {crossings}"
    );
    assert!(left.iter().any(|&v| v > 20000));
    assert!(left.iter().any(|&v| v < -20000));
    // Independent oracle: snes_spc 0.9.0 S-DSP in bsnes, Gaussian mode,
    // 32 clocks/sample, identical BRR/GAIN/volume registers. Compare the
    // settled waveform after aligning its cyclic phase, not KON timing.
    // Reference revision: 78474e5d39f58872dc21aca18cf9eb583b147fe7.
    let golden = [-28020, -28020, -17791, 17898, 28016, 28016, 17787, -17902];
    let phase = (0..8)
        .find(|&phase| {
            left[..8]
                .iter()
                .enumerate()
                .all(|(i, &v)| v == golden[(i + phase) % 8])
        })
        .expect("steady BRR waveform must match the independent DSP oracle");
    assert!(
        left.iter()
            .enumerate()
            .all(|(i, &v)| v == golden[(i + phase) % 8])
    );
    assert!(dsp.samples.chunks_exact(2).all(|p| p[0] == p[1]));
    assert_ne!(dsp.read(0x7c) & 1, 0);
    dsp.write(0x7c, 255);
    assert_eq!(dsp.read(0x7c), 0);
    dsp.write(1, 0x81);
    // VOLR is read at T1; the sample already past it keeps the old one.
    dsp.tick(&mut ram, true);
    dsp.samples.clear();
    for _ in 0..32 {
        dsp.tick(&mut ram, true);
    }
    assert!(
        dsp.samples
            .chunks_exact(2)
            .all(|p| (i32::from(p[0]) + i32::from(p[1])).abs() <= 2)
    );
}

#[test]
fn brr_filters_ranges_and_signed_overflow_match_hardware_formulas() {
    // The ring's last two samples (at pos-1 and pos-2) feed the filters.
    let with = |header: u8, data: u16, old: i32, older: i32| {
        let mut voice = Voice { header, data, ..Voice::default() };
        (voice.buf[11], voice.buf[10]) = (old, older);
        voice.decode();
        voice
    };
    for (filter, expected) in [(0, 3), (1, 940), (2, 1440), (3, 1392)] {
        assert_eq!(with(filter << 2, 0x7000, 1000, 500).buf[0], expected, "filter {filter}");
    }
    for range in 13..=15 {
        let voice = with(range << 4, 0x8700, 0, 0);
        assert_eq!(voice.buf[..2], [-2048, 0]);
        assert_eq!(voice.pos, 4, "four samples a group");
    }
    assert!((-16384..=16383).contains(&with(0xcc, 0x7000, 16000, 0).buf[0]));
}

#[test]
fn envelope_attack_release_and_gain_have_distinct_rates() {
    let mut voice = Voice {
        stage: ATTACK,
        ..Voice::default()
    };
    voice.envelope(0x8f, 0, 0, 0);
    assert_eq!(voice.env, 1024);
    voice.envelope(0x8f, 0, 0, 0);
    assert_eq!(voice.env, 2047);
    assert_eq!(voice.stage, DECAY);
    voice.stage = RELEASE;
    for _ in 0..255 {
        voice.envelope(0x8f, 0, 0, 0);
    }
    assert_eq!(voice.env, 7);
    voice.envelope(0x8f, 0, 0, 0);
    assert_eq!(voice.env, 0);
    voice.stage = ATTACK;
    voice.envelope(0, 0, 0x7f, 0);
    assert_eq!(voice.env, 2032);
    voice.envelope(0, 0, 0xff, 0);
    assert_eq!(voice.env, 2040, "bent gain above 0x600 adds eight");
    voice.envelope(0, 0, 0x80, 0);
    assert_eq!(voice.env, 2040, "rate zero freezes gain");
}

#[test]
fn echo_reads_when_writes_are_disabled_and_feedback_uses_sound_ram() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 65536];
    ram[..4].copy_from_slice(&[0x40, 0x1f, 0x60, 0xf0]); // L=8000, R=-4000
    for (r, v) in [(0x6c, 0x20), (0x7f, 64), (0x2c, 64), (0x3c, 64)] {
        dsp.write(r, v);
    }
    let original = ram[..4].to_vec();
    dsp.tick(&mut ram, true);
    assert_eq!(dsp.samples, [2000, -1000]);
    assert_eq!(ram[..4], original);
    dsp.write(0x6c, 0);
    dsp.write(0x0d, 64);
    dsp.tick(&mut ram, true);
    assert_eq!(ram_word((&ram[..]).try_into().unwrap(), 0) as i16, 2000);
    assert_eq!(ram_word((&ram[..]).try_into().unwrap(), 2) as i16, -1000);
    let previous = ram.clone();
    dsp.tick(&mut ram, false);
    assert_eq!(ram, previous, "TEST disables DSP RAM writes");
    dsp.write(0x6c, 0x40);
    dsp.tick(&mut ram, true);
    assert_eq!(&dsp.samples[dsp.samples.len() - 2..], &[0, 0]);
}

#[test]
fn keyoff_releases_and_soft_reset_silences_voices_without_stopping_clock() {
    let (mut dsp, mut ram) = tone();
    for _ in 0..64 {
        dsp.tick(&mut ram, true);
    }
    dsp.write(0x5c, 1);
    for _ in 0..260 {
        dsp.tick(&mut ram, true);
    }
    assert_eq!(dsp.voices[0].env, 0);
    assert_eq!(&dsp.samples[dsp.samples.len() - 2..], &[0, 0]);
    dsp.write(0x5c, 0);
    dsp.write(0x4c, 1);
    for _ in 0..64 {
        dsp.tick(&mut ram, true);
    }
    assert!(dsp.voices[0].env > 0);
    // Soft reset silences the voice from its next step on: what it computed
    // at T31 is mixed at T0-T1 and leaves the mixer at T27-28 after that.
    dsp.write(0x6c, 0xa0);
    for _ in 0..3 {
        dsp.tick(&mut ram, true);
    }
    assert_eq!(&dsp.samples[dsp.samples.len() - 2..], &[0, 0]);
    assert!(dsp.valid_state());
}

#[test]
fn noise_is_shared_by_voices_and_pitch_modulation_ignores_voice_zero() {
    let (mut noise, mut ram) = tone();
    for (reg, value) in [
        (0x6c, 0x3f),
        (0x3d, 3),
        (1, 0),
        (0x10, 0),
        (0x11, 127),
        (0x13, 0x10),
        (0x17, 127),
        (0x4c, 3),
    ] {
        noise.write(reg, value);
    }
    for _ in 0..200 {
        noise.tick(&mut ram, true);
    }
    assert!(noise.samples.chunks_exact(2).all(|v| v[0] == v[1]));
    assert!(noise.samples.iter().any(|s| s.unsigned_abs() > 10000));
    let (mut plain, mut a) = tone();
    let mut modulated = plain.clone();
    let mut b = a.clone();
    modulated.write(0x2d, 1);
    for _ in 0..200 {
        plain.tick(&mut a, true);
        modulated.tick(&mut b, true);
    }
    assert_eq!(
        plain.samples, modulated.samples,
        "PMON bit zero has no effect"
    );
    let (mut plain, mut a) = tone();
    for (r, v) in [
        (0, 0),
        (1, 0),
        (0x10, 127),
        (0x11, 127),
        (0x13, 0x10),
        (0x17, 127),
        (0x4c, 3),
    ] {
        plain.write(r, v);
    }
    let mut modulated = plain.clone();
    let mut b = a.clone();
    modulated.write(0x2d, 2);
    for _ in 0..200 {
        plain.tick(&mut a, true);
        modulated.tick(&mut b, true);
    }
    assert_ne!(
        plain.samples, modulated.samples,
        "silent voice zero still modulates voice one"
    );
}

/// KON and KOFF are taken on every other sample, the second one after a
/// reset as in snes_spc (every_other_sample starts set and flips first):
/// with it, Super Mario All-Stars' music against snes_spc went from 12–23%
/// residual to under 1%.
#[test]
fn key_on_is_taken_on_the_second_sample_after_a_reset() {
    let mut ram = vec![0u8; 0x10000];
    for start in [false, true] {
        let mut dsp = Dsp::new();
        if start {
            dsp.tick(&mut ram, true);
        }
        dsp.write(0x4c, 1);
        dsp.tick(&mut ram, true);
        let taken_first = dsp.voices[0].kon_delay != 0;
        dsp.tick(&mut ram, true);
        assert_eq!(taken_first, start, "a KON written after {} samples", u8::from(start));
        assert!(dsp.voices[0].kon_delay != 0 || dsp.voices[0].stage == ATTACK);
    }
}

/// A 64-sample sine in four BRR blocks (range 11, filter 0), looping.
const SINE: [u8; 36] = [
    0xb0, 0x01, 0x12, 0x33, 0x44, 0x55, 0x66, 0x67, 0x77, 0xb0, 0x77, 0x77, 0x66, 0x65, 0x54, 0x43, 0x32, 0x11, 0xb0,
    0x0f, 0xfe, 0xdd, 0xcc, 0xbb, 0xaa, 0xa9, 0x99, 0xb3, 0x99, 0x99, 0xaa, 0xab, 0xbc, 0xcd, 0xde, 0xff,
];

/// The DSP as an SPC file with these registers loads (apu::Apu::from_spc):
/// source 0 is SINE at 2000h through a directory at 1000h.
fn loaded(set: &[(usize, u8)]) -> (Dsp, Vec<u8>) {
    let mut ram = vec![0; 65536];
    ram[0x1000..0x1004].copy_from_slice(&[0, 0x20, 0, 0x20]);
    ram[0x2000..0x2000 + SINE.len()].copy_from_slice(&SINE);
    let mut regs = [0u8; 128];
    for &(r, v) in set {
        regs[r] = v;
    }
    if regs[0x6c] & 0x20 == 0 {
        let start = usize::from(regs[0x6d]) * 0x100;
        let end = (start + 0x800 * usize::from(regs[0x7d] & 15)).min(0x10000);
        ram[start..end].fill(0xff);
    }
    let mut dsp = Dsp::new();
    dsp.load_registers(&regs, 1);
    (dsp, ram)
}

/// The independent reference for the tests below: bsnes' copy of snes_spc
/// 0.9.0's SPC_DSP (bsnes 78474e5d39f58872dc21aca18cf9eb583b147fe7), run on the
/// same registers and RAM from its own load, outside this repository. Values
/// are stored here; the library is not a dependency.
fn left(dsp: &Dsp) -> Vec<i16> {
    dsp.samples.chunks_exact(2).map(|p| p[0]).collect()
}

#[test]
fn key_on_delay_and_adsr_attack_match_snes_spc_sample_for_sample() {
    let (mut dsp, mut ram) = loaded(&[
        (0x00, 0x7f), (0x01, 0x50), (0x03, 0x10), (0x05, 0x8a), (0x06, 0x6c), (0x07, 0x7f),
        (0x0c, 0x7f), (0x1c, 0x60), (0x4c, 0x01), (0x5d, 0x10), (0x6c, 0x20),
    ]);
    for _ in 0..64 {
        dsp.tick(&mut ram, true);
    }
    let reference = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 182, 188, 192, 214, 220, 220, 220, 220, 220, 214, 192, 188,
        182, 160, 150, 128, 120, 98, 88, 60, 72, 50, -2, -54, -76, -128, -180, -202, -244, -264, -306, -328, -370,
        -381, -390, -432, -444, -444, -444, -444, -664, -646, -586, -570, -552, -492, -458,
    ];
    assert_eq!(left(&dsp), reference);
}

#[test]
fn noise_pitch_modulation_and_echo_feedback_match_snes_spc_for_a_second() {
    // Voice 0 an ADSR sine, voice 1 noise, voice 2 a sine modulated by voice
    // 1; echo from voices 0 and 2 with feedback, an eight-tap FIR and a
    // negative right echo volume, the buffer starting as FFh.
    let (mut dsp, mut ram) = loaded(&[
        (0x00, 0x7f), (0x01, 0x50), (0x03, 0x0e), (0x05, 0x8c), (0x06, 0x2f), (0x07, 0x7f), (0x0c, 0x7f),
        (0x0d, 0x40), (0x0f, 0x30), (0x10, 0x60), (0x11, 0x30), (0x13, 0x10), (0x17, 0x50), (0x1c, 0x60),
        (0x1f, 0x20), (0x20, 0x60), (0x21, 0x30), (0x23, 0x0a), (0x27, 0x7f), (0x2c, 0x40), (0x2d, 0x04),
        (0x2f, 0x10), (0x3c, 0xc0), (0x3d, 0x02), (0x3f, 0x08), (0x4c, 0x07), (0x4d, 0x05), (0x4f, 0x04),
        (0x5d, 0x10), (0x5f, 0x02), (0x6c, 0x10), (0x6d, 0x60), (0x6f, 0x01), (0x7d, 0x02), (0x7f, 0x10),
    ]);
    for _ in 0..32_000 {
        dsp.tick(&mut ram, true);
    }
    assert_eq!(dsp.samples[200..208], [1101, 681, 449, 434, -350, 121, -653, -15]);
    let hash = dsp.samples.iter().flat_map(|s| s.to_le_bytes()).fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    assert_eq!(hash, 0x033c_d5b1_e8e9_f505);
}

/// Runs the DSP up to (not including) T31 of a sample on which KON and KOFF
/// are polled.
fn to_poll(dsp: &mut Dsp, ram: &mut [u8]) {
    while !(dsp.step == 31 && dsp.every_other) {
        dsp.run(ram, true);
    }
}

#[test]
fn kon_is_polled_at_t31_and_a_later_write_waits_two_samples() {
    // Written before T31 of a polling sample: keyed in that sample.
    let (mut dsp, mut ram) = loaded(&[(0x5d, 0x10), (0x6c, 0x20)]);
    to_poll(&mut dsp, &mut ram);
    dsp.write(0x4c, 1);
    dsp.run(&mut ram, true);
    assert_eq!(dsp.voices[0].kon_delay, 5);
    // Written just after it: the next poll, two samples on.
    let (mut dsp, mut ram) = loaded(&[(0x5d, 0x10), (0x6c, 0x20)]);
    to_poll(&mut dsp, &mut ram);
    dsp.run(&mut ram, true);
    dsp.write(0x4c, 1);
    for _ in 0..33 {
        dsp.run(&mut ram, true);
    }
    assert_eq!(dsp.voices[0].kon_delay, 0, "not on the sample between");
    for _ in 0..32 {
        dsp.run(&mut ram, true);
    }
    assert_eq!(dsp.voices[0].kon_delay, 5);
}

#[test]
fn a_volume_is_read_in_its_voices_step() {
    // Voice 6 alone, playing: VOLR is read at T19.
    let (mut dsp, mut ram) = loaded(&[
        (0x60, 0x7f), (0x61, 0x7f), (0x63, 0x10), (0x67, 0x7f), (0x0c, 0x7f), (0x1c, 0x7f), (0x4c, 0x40),
        (0x5d, 0x10), (0x6c, 0x20),
    ]);
    for _ in 0..40 {
        dsp.tick(&mut ram, true);
    }
    let run_with_write_at = |at: u8| {
        let (mut dsp, mut ram) = (dsp.clone(), ram.clone());
        while dsp.step != at {
            dsp.run(&mut ram, true);
        }
        dsp.samples.clear();
        dsp.write(0x61, 0);
        while dsp.samples.is_empty() {
            dsp.run(&mut ram, true);
        }
        dsp.samples[1]
    };
    assert_eq!(run_with_write_at(19), 0, "written before T19: this sample");
    assert_ne!(run_with_write_at(20), 0, "written after: the next");
}


#[test]
fn the_rate_check_by_multiplication_equals_the_remainder() {
    for rate in 1..32u8 {
        for counter in 0..30720u16 {
            let n = u32::from(counter) + u32::from(OFFSETS[usize::from(rate)]);
            assert_eq!(rate_fires(counter, rate), n % u32::from(RATES[usize::from(rate)]) == 0, "{rate} {counter}");
        }
    }
    assert!(!rate_fires(0, 0));
}
