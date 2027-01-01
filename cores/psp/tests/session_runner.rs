#[path = "common/module_image.rs"]
mod module_image;
#[path = "../examples/support/session.rs"]
mod session;
use module_image::{half, image, word};
use psp::{Psp, StopReason};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Temporary(PathBuf);
impl Temporary {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "sol-psp-session-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const ENTRY: u32 = 0x0880_4000;
const STUB: u32 = ENTRY + 0x180;
fn machine() -> Psp {
    let mut bytes = image(ENTRY, false, "capture", None, 0xd632_acdb);
    word(&mut bytes, 0x16c, ENTRY + 0x100);
    word(&mut bytes, 0x170, ENTRY + 0x128);
    for (at, name, count, nids, stub) in [
        (0x200, ENTRY + 0x130, 3, ENTRY + 0x158, STUB),
        (0x214, ENTRY + 0x140, 1, ENTRY + 0x164, STUB + 24),
    ] {
        word(&mut bytes, at, name);
        bytes[at + 8] = 5;
        half(&mut bytes, at + 10, count);
        word(&mut bytes, at + 12, nids);
        word(&mut bytes, at + 16, stub);
    }
    bytes[0x230..0x239].copy_from_slice(b"sceAudio\0");
    bytes[0x240..0x251].copy_from_slice(b"ThreadManForUser\0");
    for (i, nid) in [0xa2be_aa6c, 0x5ec8_1c55, 0x136c_af51, 0xcead_eb47]
        .into_iter()
        .enumerate()
    {
        word(&mut bytes, 0x258 + i * 4, nid);
    }
    Psp::boot_elf(&bytes).unwrap()
}
fn li(code: &mut Vec<u32>, register: u32, value: u32) {
    code.push(0x3c00_0000 | register << 16 | value >> 16);
    code.push(0x3400_0000 | register << 21 | register << 16 | value & 0xffff);
}
fn call(code: &mut Vec<u32>, index: u32, args: &[u32]) {
    for (i, value) in args.iter().enumerate() {
        li(code, 4 + i as u32, *value);
    }
    code.push(0x0c00_0000 | ((STUB + index * 8) >> 2 & 0x03ff_ffff));
    code.push(0);
}

#[test]
fn script_parser_rejects_ambiguous_times_values_and_malformed_events() {
    let events = session::parse_input("# test\n0 START+CROSS 0 255\n100 -\n100 0x8000\n").unwrap();
    assert_eq!(
        (
            events[0].time_us,
            events[0].buttons,
            events[0].lx,
            events[0].ly
        ),
        (0, 0x4008, 0, 255)
    );
    assert_eq!(
        (events[1].time_us, events[1].buttons, events[1].lx),
        (100_000, 0, 128)
    );
    for source in [
        "2 START\n1 CROSS",
        "1 START 5",
        "1 CROSS 256 0",
        "1 typo",
        "18446744073709551615 CROSS",
        "1 0x400000",
    ] {
        assert!(session::parse_input(source).is_err(), "{source}");
    }
}

#[test]
fn guest_audio_lcd_and_input_script_are_captured_with_real_pcm_and_valid_headers() {
    let tmp = Temporary::new();
    let mut psp = machine();
    let script = tmp.0.join("input.txt");
    fs::write(&script, "0 CROSS\n1 -\n").unwrap();
    session::load_input(&mut psp, &script).unwrap();
    let pcm = ENTRY + 0x10000;
    let bytes: Vec<_> = [[123i16, -321]; 64]
        .iter()
        .flat_map(|s| s.iter().flat_map(|v| v.to_le_bytes()))
        .collect();
    psp.memory_mut().load(pcm, &bytes).unwrap();
    psp.memory_mut()
        .write_u32(0x0400_0000, 0xff00_00ff)
        .unwrap();
    let mut code = Vec::new();
    call(&mut code, 0, &[48000]);
    call(&mut code, 1, &[0, 64, 0]);
    call(&mut code, 2, &[0, 0x8000, pcm]);
    call(&mut code, 3, &[2000]);
    code.push(0xd);
    let code_at = ENTRY + 0x2000;
    let bytes: Vec<_> = code.into_iter().flat_map(u32::to_le_bytes).collect();
    psp.memory_mut().load(code_at, &bytes).unwrap();
    psp.cpu_mut().jump(code_at);
    let audio = tmp.0.join("audio.wav");
    let frames = tmp.0.join("frames");
    let result = session::run(
        &mut psp,
        100_000,
        session::CaptureOptions {
            frames: Some(frames.clone()),
            audio: Some(audio.clone()),
            interval_us: 1000,
            max_frames: 600,
        },
    )
    .unwrap();
    assert_eq!(result.reason, StopReason::Break { code: 0 });
    assert_eq!(result.instructions, psp.instructions());
    let wav = fs::read(&audio).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize + 8,
        wav.len()
    );
    assert_eq!(&wav[8..16], b"WAVEfmt ");
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 48000);
    assert_eq!(
        u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize + 44,
        wav.len()
    );
    let samples: Vec<[i16; 2]> = wav[44..]
        .chunks_exact(4)
        .map(|b| {
            [
                i16::from_le_bytes([b[0], b[1]]),
                i16::from_le_bytes([b[2], b[3]]),
            ]
        })
        .collect();
    assert_eq!(samples.iter().filter(|s| **s == [123, -321]).count(), 64);
    assert!(samples.iter().all(|s| *s == [0, 0] || *s == [123, -321]));
    let index = fs::read_to_string(frames.join("frames.tsv")).unwrap();
    let name = index.lines().nth(1).unwrap().split('\t').nth(3).unwrap();
    let ppm = fs::read(frames.join(name)).unwrap();
    assert!(ppm.starts_with(b"P6\n480 272\n255\n\xff\0\0"));
    // Existing capture artifacts are never silently replaced.
    assert!(session::Wav::create(&audio).is_err());
}

#[test]
fn cpu_error_finalizes_an_existing_wav_capture() {
    let tmp = Temporary::new();
    let mut psp = machine();
    psp.memory_mut().write_u32(ENTRY, 0x4620_0000).unwrap(); // Allegrex has no ADD.D.
    let audio = tmp.0.join("fault.wav");
    assert!(
        session::run(
            &mut psp,
            20_000,
            session::CaptureOptions {
                audio: Some(audio.clone()),
                ..Default::default()
            }
        )
        .is_err()
    );
    let bytes = fs::read(audio).unwrap();
    assert_eq!(
        u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize + 8,
        bytes.len()
    );
}

#[test]
fn snapshot_limit_bounds_files_without_changing_guest_execution() {
    let tmp = Temporary::new();
    let mut psp = machine();
    psp.memory_mut()
        .write_u32(ENTRY, 0x0800_0000 | (ENTRY >> 2))
        .unwrap();
    psp.memory_mut().write_u32(ENTRY + 4, 0).unwrap();
    let directory = tmp.0.join("bounded");
    let result = session::run(
        &mut psp,
        100_000,
        session::CaptureOptions {
            frames: Some(directory.clone()),
            interval_us: 1,
            max_frames: 2,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(result.reason, StopReason::BudgetExhausted);
    assert_eq!(result.instructions, 100_000);
    assert_eq!(
        fs::read_dir(&directory)
            .unwrap()
            .filter(|p| p
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|e| e == "ppm"))
            .count(),
        2
    );
    let index = fs::read_to_string(directory.join("frames.tsv")).unwrap();
    assert_eq!(
        index
            .lines()
            .filter(|line| line.split('\t').nth(3) == Some("limit"))
            .count(),
        3
    );
}
