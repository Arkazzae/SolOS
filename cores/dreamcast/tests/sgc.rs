//! The AICA's voices through its registers: PCM and ADPCM playback, loops, pitch, the envelope's release, the
//! send level and the pan, and the master volume.

use dreamcast::aica::Aica;

const KYONEX: u32 = 1 << 15;
const KYONB: u32 = 1 << 14;
const LPCTL: u32 = 1 << 9;

fn put(ram: &mut [u8], at: usize, samples: &[i16]) {
    for (i, s) in samples.iter().enumerate() {
        ram[at + 2 * i..at + 2 * i + 2].copy_from_slice(&s.to_le_bytes());
    }
}

/// Channel 0, instant attack, no decay, full send, centre, no attenuation, at `sa` with `len` samples.
fn channel(aica: &mut Aica, ctl: u32, sa: u32, len: u32) {
    aica.write(0x2800, 2, 15); // master volume
    aica.write(0x04, 2, sa & 0xFFFF);
    aica.write(0x08, 2, 0); // loop start
    aica.write(0x0C, 2, len); // loop end
    aica.write(0x10, 2, 31); // attack 31, decays 0 (never)
    aica.write(0x14, 2, 31); // release 31, sustain level 0
    aica.write(0x18, 2, 0); // FNS 0, OCT 0
    aica.write(0x24, 2, 15 << 8); // direct send 15, centre
    aica.write(0x28, 2, 0); // total level 0
    aica.write(0x00, 2, ctl | (sa >> 16));
}

fn run(aica: &mut Aica, ram: &mut [u8], samples: usize) -> Vec<i16> {
    aica.s.audio.clear();
    for _ in 0..samples {
        aica.sample(ram);
    }
    aica.s.audio.clone()
}

fn left(out: &[i16]) -> Vec<i16> {
    out.chunks(2).map(|c| c[0]).collect()
}

#[test]
fn a_looped_pcm16_voice_plays_its_samples_at_unity_gain_in_the_middle() {
    let mut aica = Aica::new();
    let mut ram = vec![0u8; 0x20_0000];
    put(&mut ram, 0x1000, &[10000, 10000, -10000, -10000]);
    channel(&mut aica, KYONEX | KYONB | LPCTL, 0x1000, 4);
    let out = run(&mut aica, &mut ram, 10);
    assert_eq!(left(&out), [10000, 10000, -10000, -10000, 10000, 10000, -10000, -10000, 10000, 10000]);
    assert_eq!(out[0], out[1], "the same in both ears at the centre");
    assert_eq!(aica.s.sgc.playing(), 1);
}

#[test]
fn an_octave_up_plays_every_other_sample_and_a_voice_without_a_loop_stops() {
    let mut aica = Aica::new();
    let mut ram = vec![0u8; 0x20_0000];
    put(&mut ram, 0x1000, &[1, 2, 3, 4, 5, 6, 7, 8]);
    channel(&mut aica, KYONEX | KYONB, 0x1000, 8);
    aica.write(0x18, 2, 1 << 11); // OCT = 1
    aica.write(0x00, 2, KYONEX | KYONB); // key on again with the new pitch... the voice is already on
    let out = left(&run(&mut aica, &mut ram, 6));
    // The sample values are tiny, so the gain of 1 leaves them as they are: 1, 3, 5, 7, then the end.
    assert_eq!(&out[..4], &[1, 3, 5, 7]);
    assert_eq!(&out[4..], &[0, 0], "past the end without a loop, silence");
    assert_eq!(aica.s.sgc.playing(), 0);
}

#[test]
fn key_off_releases_the_voice_and_a_zero_send_level_mutes_it() {
    let mut aica = Aica::new();
    let mut ram = vec![0u8; 0x20_0000];
    put(&mut ram, 0x1000, &[8000; 16]);
    channel(&mut aica, KYONEX | KYONB | LPCTL, 0x1000, 16);
    assert_eq!(left(&run(&mut aica, &mut ram, 3)), [8000, 8000, 8000]);
    aica.write(0x00, 2, KYONEX | LPCTL); // key off
    let out = left(&run(&mut aica, &mut ram, 3));
    assert_eq!(out[1..], [0, 0], "release rate 31 is instant: silent from the next sample");
    // Direct send level 0 is mute.
    let mut aica = Aica::new();
    channel(&mut aica, KYONEX | KYONB | LPCTL, 0x1000, 16);
    aica.write(0x24, 2, 0);
    assert!(run(&mut aica, &mut ram, 4).iter().all(|&s| s == 0));
}

#[test]
fn total_level_pan_and_master_volume_attenuate_in_decibels() {
    let mut aica = Aica::new();
    let mut ram = vec![0u8; 0x20_0000];
    put(&mut ram, 0x1000, &[16000; 8]);
    channel(&mut aica, KYONEX | KYONB | LPCTL, 0x1000, 8);
    aica.write(0x28, 2, 16 << 8); // total level 16: 6 dB down
    let out = run(&mut aica, &mut ram, 2);
    assert!((out[0] as i32 - 8000).abs() < 40, "6 dB halves it: {}", out[0]);
    // Pan toward the right with 4 steps (12 dB) takes the left down by a quarter... of the amplitude by 4.
    aica.write(0x24, 2, 15 << 8 | 0x10 | 4);
    let out = run(&mut aica, &mut ram, 2);
    assert!(out[1] > 7900 && out[1] < 8100, "the right is as it was: {}", out[1]);
    assert!((out[0] as i32 - 2000).abs() < 40, "the left is 12 dB down: {}", out[0]);
    // The master volume goes down 3 dB a step.
    aica.write(0x2800, 2, 12);
    let out = run(&mut aica, &mut ram, 2);
    assert!((out[1] as i32 - 2844).abs() < 60, "9 dB down from 8000: {}", out[1]);
}

#[test]
fn adpcm_decodes_a_nibble_stream_in_steps() {
    let mut aica = Aica::new();
    let mut ram = vec![0u8; 0x20_0000];
    // Every code 7: the steps 238, 568, 1357 and the quantiser growing by 0x99/64 each time.
    for b in &mut ram[0x1000..0x1010] {
        *b = 0x77;
    }
    channel(&mut aica, KYONEX | KYONB | LPCTL | 2 << 7, 0x1000, 16);
    let out = left(&run(&mut aica, &mut ram, 3));
    assert_eq!(out[0], 238);
    assert_eq!(out[1], 238 + 568);
    assert_eq!(out[2], 238 + 568 + 1357);
}

#[test]
fn an_attack_rate_makes_the_voice_fade_in() {
    let mut aica = Aica::new();
    let mut ram = vec![0u8; 0x20_0000];
    put(&mut ram, 0x1000, &[20000; 64]);
    channel(&mut aica, KYONEX | KYONB | LPCTL, 0x1000, 64);
    aica.write(0x10, 2, 12); // a slow attack
    let out = left(&run(&mut aica, &mut ram, 2000));
    assert!(out[0].abs() < 50, "starts nearly silent: {}", out[0]);
    assert!(out[1999] > out[10], "and rises");
}
