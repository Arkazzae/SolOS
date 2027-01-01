//! Boot a homebrew cartridge in the actual game host, with an offscreen display.

use std::fs;
use std::process::Command;

/// ARM9 enables both graphics engines with only their backdrops showing,
/// then sets palette A's entry zero to red and B's to blue. Both CPUs halt.
fn cartridge() -> Vec<u8> {
    let arm9 = [
        0xe3a0_0301, // mov r0, #0x04000000
        0xe3a0_1801, // mov r1, #0x10000
        0xe580_1000, // str r1, [r0]
        0xe280_0a01, // add r0, r0, #0x1000
        0xe580_1000, // str r1, [r0]
        0xe3a0_0405, // mov r0, #0x05000000
        0xe3a0_101f, // mov r1, #31
        0xe580_1000, // str r1, [r0]
        0xe3a0_1b1f, // mov r1, #0x7c00
        0xe580_1400, // str r1, [r0, #0x400]
        0xef06_0000, // swi Halt
        0xeaff_fffe, // b .
    ];
    let arm7 = [0xef06_0000, 0xeaff_fffe];
    let mut rom = vec![0; 0x408];
    rom[..16].copy_from_slice(b"SOL NDS TESTTSTE");
    for (header, offset, base, code) in [
        (0x20, 0x200, 0x0200_0000, &arm9[..]),
        (0x30, 0x400, 0x0380_0000, &arm7[..]),
    ] {
        let fields = [offset as u32, base, base, (code.len() * 4) as u32];
        for (start, words) in [(header, &fields[..]), (offset, code)] {
            for (dest, word) in rom[start..].chunks_exact_mut(4).zip(words) {
                dest.copy_from_slice(&word.to_le_bytes());
            }
        }
    }
    rom
}

#[test]
fn nds_displays_both_screens_resumes_and_preserves_the_last_good_state_on_fault() {
    let root = std::env::temp_dir().join(format!("solhost-nds-{}", std::process::id()));
    let saves = root.join("saves/nds/Pair");
    fs::create_dir_all(&saves).unwrap();
    let path = root.join("Pair.nds");
    let mut rom = cartridge();
    fs::write(&path, &rom).unwrap();
    let eeprom = vec![0x5a; 8192];
    fs::write(saves.join("sram"), &eeprom).unwrap();
    let capture = root.join("display.ppm");
    let run = |start: &str| {
        Command::new(env!("CARGO_BIN_EXE_solhost"))
            .arg("nds").arg(&path)
            .env("SOL_PLAYING", root.join("playing"))
            .env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
            .env("SOLHOST_DATA", &root).env("SOLHOST_SAVES", root.join("saves"))
            .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "4")
            .env("SOLHOST_START", start).env("SOLHOST_QR", "1")
            .env("SOLHOST_SHOT", &capture).env("SOLHOST_SHOT_FRAME", "4")
            .output().unwrap()
    };
    let mut machine = nds::Nds::new(&rom).unwrap();
    for (start, frames) in [("fresh", 4), ("resume", 8)] {
        let output = run(start);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        machine.load_state(&fs::read(saves.join("qr")).unwrap()).unwrap();
        assert_eq!(machine.cycles(), nds::FRAME_CYCLES * frames);
        assert_eq!(machine.save_data(), eeprom);
        let frame = fs::read(&capture).unwrap();
        let pixels = frame.strip_prefix(b"P6\n1280 720\n255\n").unwrap();
        for (row, channel) in [(180, 0), (540, 2)] {
            let i = (row * 1280 + 640) * 3;
            let rgb = &pixels[i..i + 3];
            assert!(rgb[channel] > 100 && rgb[1] < 50 && rgb[2 - channel] < 50, "row {row}: {rgb:?}");
        }
    }

    // Replace the ARM9 entry with an unsupported BIOS call and exercise
    // the large cartridge mapping path with a sparse file.
    let good = fs::read(saves.join("qr")).unwrap();
    rom[0x200..0x204].copy_from_slice(&0xefff_0000u32.to_le_bytes());
    fs::write(&path, rom).unwrap();
    fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(256 << 20).unwrap();
    let output = run("fresh");
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && log.contains("UnsupportedBios"), "{log}");
    assert!(fs::read(saves.join("qr")).unwrap() == good);
    assert_eq!(fs::read(saves.join("sram")).unwrap(), eeprom);
    fs::remove_dir_all(root).unwrap();
}
