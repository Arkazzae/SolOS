use psp::{Psp, StopReason};

#[path = "common/module_image.rs"]
mod module_image;
use module_image::{half, image, word};

const ENTRY: u32 = 0x0880_4000;
const CODE: u32 = ENTRY + 0x1800;
const STUB: u32 = ENTRY + 0x800;
const CORE: u32 = ENTRY + 0x10000;
const SOURCE: u32 = CORE + 0x1000;
const OUTPUT: u32 = CORE + 0x2000;
const SAS: [u32; 13] = [
    0x4277_8a9f, // Init (5 arguments).
    0xe1cd_9561, // SetVoicePCM (5 arguments).
    0x9994_4089, // SetVoice VAG (5 arguments).
    0x9ec3_676a, // SetADSRmode (7 arguments).
    0x019b_25eb, // SetADSR (7 arguments).
    0x440c_a7d8, // SetVolume (6 arguments).
    0x76f0_1aca, // SetKeyOn.
    0xa0cf_2fa4, // SetKeyOff.
    0xa358_9d81, // Core.
    0x68a4_6b95, // GetEndFlag.
    0x74ae_582a, // GetEnvelopeHeight.
    0xe855_bf76, // SetOutputmode.
    0xb766_0a23, // SetNoise.
];
const FREQUENCY: usize = SAS.len();
const RESERVE: usize = FREQUENCY + 1;
const AUDIO: usize = RESERVE + 1;
const DELAY: usize = AUDIO + 1;
const LOAD: usize = DELAY + 1;
const LOAD_AV: usize = LOAD + 1;

fn machine() -> Psp {
    let mut bytes = image(ENTRY, false, "sas_hle", None, 0xd632_acdb);
    bytes.resize(0x1100, 0);
    word(&mut bytes, 68, 0x1000); // PT_LOAD file size.
    word(&mut bytes, 72, 0x1000); // PT_LOAD memory size.
    word(&mut bytes, 0x16c, ENTRY + 0x200);
    word(&mut bytes, 0x170, ENTRY + 0x250);
    let libraries: [(&[u8], &[u32]); 4] = [
        (b"sceSasCore\0", &SAS),
        (b"sceAudio\0", &[0xa2be_aa6c, 0x5ec8_1c55, 0x136c_af51]),
        (b"ThreadManForUser\0", &[0xcead_eb47]),
        (b"sceUtility\0", &[0x2a2b_3de0, 0xc629_af26]),
    ];
    let mut index = 0;
    for (table, (name, nids)) in libraries.into_iter().enumerate() {
        let at = 0x300 + table * 20;
        let name_at = 0x500 + table * 32;
        word(&mut bytes, at, ENTRY + name_at as u32 - 0x100);
        bytes[at + 8] = 5;
        half(&mut bytes, at + 10, nids.len() as u16);
        word(&mut bytes, at + 12, ENTRY + 0x600 + index * 4);
        word(&mut bytes, at + 16, STUB + index * 8);
        bytes[name_at..name_at + name.len()].copy_from_slice(name);
        for &nid in nids {
            word(&mut bytes, 0x700 + index as usize * 4, nid);
            index += 1;
        }
    }
    Psp::boot_elf(&bytes).unwrap()
}

fn li(code: &mut Vec<u32>, register: u32, value: u32) {
    code.push(0x3c00_0000 | register << 16 | value >> 16); // LUI.
    code.push(0x3400_0000 | register << 21 | register << 16 | value & 0xffff); // ORI.
}

/// Arguments are set by guest MIPS, never by direct Kernel/Sas invocation.
/// Poison the o32 stack argument slots: EABI arguments 5..8 use r8..r11.
fn guest_call(psp: &mut Psp, index: usize, args: &[u32]) -> u32 {
    assert!(args.len() <= 8);
    let sp = psp.cpu().r[29];
    let gp = psp.cpu().r[28];
    let saved = psp.cpu().r[16];
    let mut code = Vec::new();
    for argument in 0..8 {
        li(
            &mut code,
            4 + argument,
            args.get(argument as usize).copied().unwrap_or(0),
        );
    }
    li(&mut code, 12, 0xdead_beef);
    for offset in [16, 20, 24, 28] {
        code.push(0xac00_0000 | 29 << 21 | 12 << 16 | offset); // SW t4, offset(sp).
    }
    code.push(0x0c00_0000 | ((STUB + index as u32 * 8) >> 2 & 0x03ff_ffff));
    code.push(0); // JAL delay slot.
    code.push(0x0000_000d); // BREAK after the import returns.
    let bytes: Vec<_> = code.into_iter().flat_map(u32::to_le_bytes).collect();
    psp.memory_mut().load(CODE, &bytes).unwrap();
    psp.cpu_mut().jump(CODE);
    let result = psp.run(128).unwrap();
    assert_eq!(result.reason, StopReason::Break { code: 0 });
    assert_eq!(
        (psp.cpu().r[28], psp.cpu().r[29], psp.cpu().r[16]),
        (gp, sp, saved)
    );
    for offset in [16, 20, 24, 28] {
        assert_eq!(psp.memory().read_u32(sp + offset).unwrap(), 0xdead_beef);
    }
    psp.cpu().r[2]
}

fn sas(psp: &mut Psp, nid: u32, args: &[u32]) -> u32 {
    guest_call(
        psp,
        SAS.iter().position(|&candidate| candidate == nid).unwrap(),
        args,
    )
}

fn direct(psp: &mut Psp, voice: u32) {
    // The seventh mode is linear release, and its nonzero rate must reach r10.
    assert_eq!(sas(psp, 0x9ec3_676a, &[CORE, voice, 15, 0, 5, 5, 1]), 0);
    assert_eq!(
        sas(
            psp,
            0x019b_25eb,
            &[
                CORE,
                voice,
                15,
                0x4000_0000,
                0x4000_0000,
                0x4000_0000,
                0x0100_0000
            ]
        ),
        0
    );
}

fn samples(psp: &Psp, count: usize) -> Vec<i16> {
    psp.memory()
        .read_copy(OUTPUT, count * 2)
        .unwrap()
        .chunks_exact(2)
        .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
        .collect()
}

fn prepare_audio(psp: &mut Psp, grain: u32) {
    assert_eq!(guest_call(psp, FREQUENCY, &[44100]), 0);
    assert_eq!(guest_call(psp, RESERVE, &[0, grain, 0]), 0);
    // Ignore silence accrued while the guest initialized its mixer.
    psp.drain_audio(48000);
}

fn assert_host_output(psp: &mut Psp, guest_frames: &[[i16; 2]]) {
    let grain = guest_frames.len();
    assert_eq!(guest_call(psp, AUDIO, &[0, 0x8000, OUTPUT]), grain as u32);
    // The current audio foundation snapshots a submitted buffer once. The next
    // guest render may reuse its memory without changing that accepted buffer.
    psp.memory_mut()
        .load(OUTPUT, &vec![0x7f; grain * 4])
        .unwrap();
    assert_eq!(guest_call(psp, DELAY, &[20000]), 0);
    let host = psp.drain_audio(48000);
    let converted = (grain * 48000).div_ceil(44100);
    let expected: Vec<_> = (0..converted)
        .map(|frame| guest_frames[frame * 44100 / 48000])
        .collect();
    let first_expected = expected.iter().position(|frame| *frame != [0, 0]).unwrap();
    let first_host = host.iter().position(|frame| *frame != [0, 0]).unwrap();
    let start = first_host.checked_sub(first_expected).unwrap();
    // A few instructions between draining prior silence and queue acceptance
    // may cross a host sample boundary; they cannot insert another audio block.
    assert!(start <= 2, "unexpected leading frames: {start}");
    assert_eq!(&host[start..start + converted], &expected);
    assert!(host[..start].iter().all(|frame| *frame == [0, 0]));
    assert!(
        host[start + converted..]
            .iter()
            .all(|frame| *frame == [0, 0])
    );
    assert_eq!(
        psp.kernel().unwrap().audio.stats().submitted_frames,
        grain as u64
    );
    assert_eq!(psp.kernel().unwrap().audio.stats().dropped_host_frames, 0);
    assert!(psp.drain_audio(48000).is_empty());
}

#[test]
fn guest_pcm_sas_calls_use_eabi_registers_and_feed_real_audio_to_host() {
    let mut psp = machine();
    let modules = psp
        .kernel()
        .unwrap()
        .modules
        .as_ref()
        .unwrap()
        .modules()
        .count();
    assert!(
        !psp.kernel()
            .unwrap()
            .utility_modules
            .library_loaded("sceSasCore")
    );
    assert_eq!(guest_call(&mut psp, LOAD, &[0x301]), 0);
    assert!(
        psp.kernel()
            .unwrap()
            .utility_modules
            .library_loaded("sceSasCore")
    );
    assert_eq!(
        psp.kernel()
            .unwrap()
            .modules
            .as_ref()
            .unwrap()
            .modules()
            .count(),
        modules
    );
    assert_eq!(sas(&mut psp, 0x4277_8a9f, &[CORE, 256, 32, 0, 44100]), 0);
    direct(&mut psp, 0);
    assert_eq!(
        sas(
            &mut psp,
            0x440c_a7d8,
            &[CORE, 0, 0x1000, 0x800, 0x400, 0x200]
        ),
        0
    );
    let pcm: Vec<_> = (1i16..=64)
        .flat_map(|sample| (sample * 16).to_le_bytes())
        .collect();
    psp.memory_mut().load(SOURCE, &pcm).unwrap();
    assert_eq!(sas(&mut psp, 0xe1cd_9561, &[CORE, 0, SOURCE, 64, 16]), 0);
    assert_eq!(sas(&mut psp, 0x76f0_1aca, &[CORE, 0]), 0);
    assert_eq!(sas(&mut psp, 0xa358_9d81, &[CORE, OUTPUT]), 0);
    let expected: Vec<[i16; 2]> = (0..256)
        .map(|frame| {
            if frame <= 32 {
                return [0, 0];
            }
            let sample = frame - 32;
            let cursor = if sample < 64 {
                sample
            } else {
                16 + (sample - 64) % 48
            };
            let value = (cursor as i16 + 1) * 16;
            [value, value / 2]
        })
        .collect();
    assert_eq!(
        samples(&psp, 512),
        expected.iter().flatten().copied().collect::<Vec<_>>()
    );
    assert_eq!(sas(&mut psp, 0x68a4_6b95, &[CORE]), !1);
    prepare_audio(&mut psp, 256);
    assert_host_output(&mut psp, &expected);
    // The nonzero seventh ADSR argument makes linear release finish in 64
    // source frames; dropping it would leave this looping voice playing.
    assert_eq!(sas(&mut psp, 0xa0cf_2fa4, &[CORE, 0]), 0);
    assert_eq!(sas(&mut psp, 0xa358_9d81, &[CORE, OUTPUT]), 0);
    assert_eq!(sas(&mut psp, 0x74ae_582a, &[CORE, 0]), 0);
    assert_eq!(sas(&mut psp, 0x68a4_6b95, &[CORE]), u32::MAX);
    assert_eq!(psp.kernel().unwrap().sas.stats().rendered_frames, 512);
}

fn vag_sample(position: usize) -> i16 {
    match position % 56 {
        index @ 0..=27 => {
            if index & 1 == 0 {
                8192
            } else {
                4096
            }
        }
        index => {
            if index & 1 == 0 {
                16384
            } else {
                12288
            }
        }
    }
}

#[test]
fn guest_vag_loop_mixes_clips_and_preserves_send_arguments_before_host_output() {
    let mut psp = machine();
    assert_eq!(guest_call(&mut psp, LOAD_AV, &[1]), 0);
    assert!(psp.kernel().unwrap().utility_modules.is_loaded(0x301));
    assert_eq!(guest_call(&mut psp, LOAD, &[0x301]), 0x8011_1102);
    assert_eq!(sas(&mut psp, 0x4277_8a9f, &[CORE, 512, 32, 1, 44100]), 0);
    let mut vag = [0x12; 32];
    vag[0] = 0;
    vag[1] = 4; // Predictor zero, loop start.
    vag[16..].fill(0x34);
    vag[16] = 0;
    vag[17] = 3; // End and repeat.
    psp.memory_mut().load(SOURCE, &vag).unwrap();
    for voice in 0..2 {
        direct(&mut psp, voice);
        assert_eq!(sas(&mut psp, 0x9994_4089, &[CORE, voice, SOURCE, 32, 1]), 0);
        let volumes = if voice == 0 {
            [0x1000, 0x800, 0x400, 0x200]
        } else {
            [0x1000, 0, 0, 0]
        };
        assert_eq!(
            sas(
                &mut psp,
                0x440c_a7d8,
                &[CORE, voice, volumes[0], volumes[1], volumes[2], volumes[3]]
            ),
            0
        );
        assert_eq!(sas(&mut psp, 0x76f0_1aca, &[CORE, voice]), 0);
    }
    assert_eq!(sas(&mut psp, 0xa358_9d81, &[CORE, OUTPUT]), 0);
    let planes = samples(&psp, 512 * 4);
    for frame in 0..512 {
        let value = if frame <= 32 {
            0
        } else {
            vag_sample(frame - 33)
        };
        let expected = [
            (i32::from(value) * 2).min(32767) as i16,
            value / 2,
            value / 4,
            value / 8,
        ];
        for channel in 0..4 {
            assert_eq!(planes[channel * 512 + frame], expected[channel]);
        }
    }
    assert!(psp.kernel().unwrap().sas.stats().clipped_samples > 0);
    assert_eq!(sas(&mut psp, 0xe855_bf76, &[CORE, 0]), 0);
    assert_eq!(sas(&mut psp, 0xa358_9d81, &[CORE, OUTPUT]), 0);
    let expected: Vec<_> = (0..512)
        .map(|frame| {
            let value = vag_sample(512 - 33 + frame);
            [(i32::from(value) * 2).min(32767) as i16, value / 2]
        })
        .collect();
    assert_eq!(
        samples(&psp, 1024),
        expected.iter().flatten().copied().collect::<Vec<_>>()
    );
    assert_eq!(sas(&mut psp, 0x68a4_6b95, &[CORE]), !3);
    prepare_audio(&mut psp, 512);
    assert_host_output(&mut psp, &expected);
    assert_eq!(psp.kernel().unwrap().sas.stats().render_calls, 2);
}

#[test]
fn guest_noise_sas_import_generates_real_pcm_for_the_existing_host_audio_path() {
    let mut psp = machine();
    assert_eq!(guest_call(&mut psp, LOAD, &[0x301]), 0);
    assert_eq!(sas(&mut psp, 0x4277_8a9f, &[CORE, 256, 32, 0, 44100]), 0);
    direct(&mut psp, 0);
    assert_eq!(sas(&mut psp, 0xb766_0a23, &[CORE, 0, 63]), 0);
    assert_eq!(sas(&mut psp, 0x76f0_1aca, &[CORE, 0]), 0);
    prepare_audio(&mut psp, 256);
    assert_eq!(sas(&mut psp, 0xa358_9d81, &[CORE, OUTPUT]), 0);
    let interleaved = samples(&psp, 512);
    assert!(interleaved[..64].iter().all(|&v| v == 0));
    assert!(interleaved.iter().any(|&v| v != 0));
    let stereo: Vec<_> = interleaved.chunks_exact(2).map(|x| [x[0], x[1]]).collect();
    assert_host_output(&mut psp, &stereo);
}
