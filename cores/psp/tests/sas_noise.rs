//! API errors/ranges: PSP hardware audio/sascore/noise.expected.
//! Wave checks exercise an explicitly functional clock/LFSR model, NOT PSP PCM goldens.
use psp::{
    Cpu, Import, Memory,
    sas::{Sas, SasError},
};
const CORE: u32 = 0x08804000;
const OUT: u32 = 0x08810000;
const PCM: u32 = 0x08820000;
const INIT: u32 = 0x42778a9f;
const NOISE: u32 = 0xb7660a23;
const RENDER: u32 = 0xa3589d81;
const ON: u32 = 0x76f01aca;
const PAUSE: u32 = 0x787d04d5;
fn invoke(s: &mut Sas, m: &mut Memory, n: u32, a: &[u32]) -> Result<u32, SasError> {
    let mut c = Cpu::new(CORE);
    c.r[4..4 + a.len()].copy_from_slice(a);
    s.invoke(
        &Import {
            library: "sceSasCore".into(),
            nid: n,
            stub: CORE,
        },
        &c,
        m,
    )
}
fn call(s: &mut Sas, m: &mut Memory, n: u32, a: &[u32]) -> u32 {
    invoke(s, m, n, a).unwrap()
}
fn direct(s: &mut Sas, m: &mut Memory, voice: u32) {
    assert_eq!(call(s, m, 0x9ec3676a, &[CORE, voice, 15, 0, 5, 5, 5]), 0);
    assert_eq!(
        call(
            s,
            m,
            0x019b25eb,
            &[CORE, voice, 15, 0x40000000, 0x40000000, 0x40000000, 0]
        ),
        0
    );
}
fn setup(grain: u32, mode: u32) -> (Sas, Memory) {
    let (mut s, mut m) = (Sas::new(), Memory::new());
    assert_eq!(
        call(&mut s, &mut m, INIT, &[CORE, grain, 32, mode, 44100]),
        0
    );
    direct(&mut s, &mut m, 0);
    (s, m)
}
fn pcm(m: &Memory, count: usize) -> Vec<i16> {
    m.read_copy(OUT, count * 2)
        .unwrap()
        .chunks_exact(2)
        .map(|x| i16::from_le_bytes([x[0], x[1]]))
        .collect()
}
fn play(s: &mut Sas, m: &mut Memory, frequency: u32) {
    assert_eq!(call(s, m, NOISE, &[CORE, 0, frequency]), 0);
    assert_eq!(call(s, m, ON, &[CORE, 0]), 0);
}
#[test]
fn hardware_noise_range_and_voice_errors_are_atomic() {
    let (mut s, mut m) = setup(128, 0);
    for voice in [u32::MAX, 32, 99] {
        let before = s.clone();
        assert_eq!(call(&mut s, &mut m, NOISE, &[CORE, voice, 1]), 0x80420010);
        assert_eq!(s, before);
    }
    for frequency in 0..64 {
        assert_eq!(call(&mut s, &mut m, NOISE, &[CORE, 0, frequency]), 0);
    }
    for frequency in [u32::MAX, 64, 128, 256, 441, 44100] {
        let before = s.clone();
        let generation = m.write_generation();
        assert_eq!(
            call(&mut s, &mut m, NOISE, &[CORE, 0, frequency]),
            0x80420011
        );
        assert_eq!(s, before);
        assert_eq!(m.write_generation(), generation);
    }
    assert_eq!(call(&mut s, &mut m, NOISE, &[CORE + 1, 0, 1]), 0x80420005);
    assert_eq!(
        call(&mut s, &mut m, NOISE, &[CORE + 0x1000, 0, 1]),
        0x80420100
    );
}
#[test]
fn actual_noise_pcm_has_keyon_delay_envelope_volume_and_no_implicit_eof() {
    let (mut s, mut m) = setup(256, 0);
    play(&mut s, &mut m, 63);
    assert_eq!(
        call(&mut s, &mut m, 0x440ca7d8, &[CORE, 0, 0x1000, 0x800, 0, 0]),
        0
    );
    assert_eq!(call(&mut s, &mut m, RENDER, &[CORE, OUT]), 0);
    let first = pcm(&m, 512);
    assert!(first[..64].iter().all(|&x| x == 0));
    assert!(first[64..].iter().any(|&x| x != 0));
    assert!(first.chunks_exact(2).all(|x| x[1] == x[0] >> 1));
    assert_eq!(call(&mut s, &mut m, 0x68a46b95, &[CORE]), 0xfffffffe);
    assert_eq!(call(&mut s, &mut m, RENDER, &[CORE, OUT]), 0);
    assert_ne!(pcm(&m, 512), first);
    assert_eq!(s.stats().rendered_frames, 512);
}
#[test]
fn clock_state_continues_across_grains_and_clone_without_host_randomness() {
    let (mut a, mut ma) = setup(64, 0);
    let (mut b, mut mb) = setup(128, 0);
    play(&mut a, &mut ma, 50);
    play(&mut b, &mut mb, 50);
    call(&mut a, &mut ma, RENDER, &[CORE, OUT]);
    let mut split = pcm(&ma, 128);
    call(&mut a, &mut ma, RENDER, &[CORE, OUT]);
    split.extend(pcm(&ma, 128));
    call(&mut b, &mut mb, RENDER, &[CORE, OUT]);
    assert_eq!(split, pcm(&mb, 256));
    let mut cloned = a.clone();
    call(&mut a, &mut ma, RENDER, &[CORE, OUT]);
    call(&mut cloned, &mut mb, RENDER, &[CORE, OUT]);
    assert_eq!(pcm(&ma, 128), pcm(&mb, 128));
    assert_eq!(a, cloned);
}
#[test]
fn pause_freezes_generator_and_frequency_updates_preserve_pause_and_envelope() {
    let (mut s, mut m) = setup(128, 0);
    play(&mut s, &mut m, 50);
    call(&mut s, &mut m, RENDER, &[CORE, OUT]);
    let height = call(&mut s, &mut m, 0x74ae582a, &[CORE, 0]);
    let mut expected = s.clone();
    call(&mut s, &mut m, PAUSE, &[CORE, u32::MAX, 1]);
    call(&mut s, &mut m, NOISE, &[CORE, 0, 50]);
    assert_eq!(call(&mut s, &mut m, 0x2c8e6ab3, &[CORE]), u32::MAX);
    assert_eq!(call(&mut s, &mut m, 0x74ae582a, &[CORE, 0]), height);
    call(&mut s, &mut m, RENDER, &[CORE, OUT]);
    assert!(pcm(&m, 256).iter().all(|&x| x == 0));
    call(&mut s, &mut m, PAUSE, &[CORE, u32::MAX, 0]);
    call(&mut s, &mut m, RENDER, &[CORE, OUT]);
    let got = pcm(&m, 256);
    call(&mut expected, &mut m, RENDER, &[CORE, OUT]);
    assert_eq!(got, pcm(&m, 256));
}
#[test]
fn frequency_controls_real_sample_hold_rate_and_rekey_resets_functional_phase() {
    let (mut slow, mut ms) = setup(2048, 0);
    let (mut fast, mut mf) = setup(2048, 0);
    play(&mut slow, &mut ms, 0);
    play(&mut fast, &mut mf, 63);
    call(&mut slow, &mut ms, RENDER, &[CORE, OUT]);
    call(&mut fast, &mut mf, RENDER, &[CORE, OUT]);
    let changes = |x: Vec<i16>| {
        x.chunks_exact(2)
            .skip(32)
            .map(|x| x[0])
            .collect::<Vec<_>>()
            .windows(2)
            .filter(|x| x[0] != x[1])
            .count()
    };
    assert!(changes(pcm(&ms, 4096)) < 4);
    assert!(changes(pcm(&mf, 4096)) > 1000);
    // Functional seed/phase policy is reproducible after a real release and key-on.
    let (mut again, mut mg) = setup(2048, 0);
    play(&mut again, &mut mg, 63);
    call(&mut again, &mut mg, RENDER, &[CORE, OUT]);
    let first = pcm(&mg, 4096);
    call(&mut again, &mut mg, 0xa0cf2fa4, &[CORE, 0]);
    call(&mut again, &mut mg, RENDER, &[CORE, OUT]);
    play(&mut again, &mut mg, 63);
    call(&mut again, &mut mg, RENDER, &[CORE, OUT]);
    assert_eq!(pcm(&mg, 4096), first);
}
#[test]
fn another_voice_memory_failure_does_not_commit_noise_phase_or_guest_pcm() {
    let (mut s, mut m) = setup(128, 0);
    play(&mut s, &mut m, 63);
    direct(&mut s, &mut m, 1);
    call(
        &mut s,
        &mut m,
        0xe1cd9561,
        &[CORE, 1, 0x09ffffff, 16, u32::MAX],
    );
    call(&mut s, &mut m, ON, &[CORE, 1]);
    m.fill(OUT, 512, 0xa5).unwrap();
    let before = s.clone();
    let generation = m.write_generation();
    assert_eq!(call(&mut s, &mut m, RENDER, &[CORE, OUT]), 0x80420005);
    assert_eq!(s, before);
    assert_eq!(m.read_copy(OUT, 512).unwrap(), vec![0xa5; 512]);
    assert_eq!(m.write_generation(), generation);
}
#[test]
fn replacing_noise_with_pcm_uses_guest_bytes_instead_of_old_generator_state() {
    let (mut s, mut m) = setup(64, 0);
    play(&mut s, &mut m, 63);
    call(&mut s, &mut m, RENDER, &[CORE, OUT]);
    m.load(PCM, &1234i16.to_le_bytes()).unwrap();
    call(&mut s, &mut m, 0xe1cd9561, &[CORE, 0, PCM, 1, 0]);
    call(&mut s, &mut m, RENDER, &[CORE, OUT]);
    assert!(pcm(&m, 128).iter().all(|&v| v == 1234));
}
