//! Exercise the library's real launch command, with a tiny self-contained GameCube disc.
use std::fs;
use std::process::Command;

fn disc(crash: bool) -> Vec<u8> {
    let mut image = vec![0; 0x2600];
    image[..6].copy_from_slice(b"GTEE01");
    let mut put = |at: usize, code: &[u32]| {
        for (i, word) in code.iter().enumerate() {
            image[at + i * 4..at + i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
    };
    put(0x1c, &[0xc233_9f3d]);
    put(0x2450, &[0x8120_0000, 0x180, 0]);
    // The apploader returns pointers to init, main and close. Its payload is already in RAM.
    put(
        0x2460,
        &[
            0x3cc0_8120,
            0x60c7_0040,
            0x90e3_0000,
            0x60c7_0044,
            0x90e4_0000,
            0x60c7_004c,
            0x90e5_0000,
            0x4e80_0020,
        ],
    );
    put(
        0x24a0,
        &[
            0x4e80_0020,
            0x3860_0000,
            0x4e80_0020,
            0x3c60_8120,
            0x6063_0080,
            0x4e80_0020,
        ],
    );
    if !crash {
        put(
            0x24e0,
            &[
                0x3c60_cc00, // lis r3,0xcc00
                0x3880_0010,
                0xb083_2000, // VI one active line
                0x3880_4000,
                0x9083_201c, // XFB at 0x4000
                0x3880_0101,
                0xb083_2048, // VI width 16, stride 32
                0x3c80_1080,
                0x6084_eb80,
                0x9080_4000, // black and white YUYV pair
                0x3880_0080,
                0x9083_6800, // select memory card A
                0x3c80_f200,
                0x6084_5000,
                0x9083_6810, // program at 0xa000
                0x3880_0035,
                0x9083_680c, // send four command bytes
                0x3c80_005a,
                0x9083_6810, // final address byte, data 0x5a
                0x3880_0015,
                0x9083_680c, // send two bytes
                0x3880_0000,
                0x9083_6800, // release the card
                0x8000_0500,
                0x2c00_0000,
                0x4182_fff8, // wait for a flag
            ],
        );
    } else {
        put(0x24e0, &[0x3c60_cc00, 0x8083_7ffc]); // unmapped MMIO
    }
    image
}

#[test]
fn gamecube_disc_boot_card_resume_and_fault_recovery() {
    let root = std::env::temp_dir().join(format!("solhost-gc-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let game = root.join("GC.gcm");
    let saves = root.join("saves/gamecube");
    let run = |start: &str| {
        Command::new(env!("CARGO_BIN_EXE_solhost"))
            .arg("gamecube")
            .arg(&game)
            .env("SOL_DISPLAY", "offscreen")
            .env("SOLUI_DEVICE", "tsp")
            .env("SOLHOST_SOUND", "0")
            .env("SOLHOST_GX", "software")
            .env("SOLHOST_SAVES", root.join("saves"))
            .env("SOL_PLAYING", root.join("playing"))
            .env("SOLHOST_FRAMES", "2")
            .env("SOLHOST_START", start)
            .output()
            .unwrap()
    };
    fs::write(&game, disc(false)).unwrap();
    let boot = run("fresh");
    assert!(boot.status.success(), "{}", String::from_utf8_lossy(&boot.stderr));
    let frame = fs::read(saves.join("GC/qr.ppm")).unwrap();
    assert!(frame.windows(10).any(|s| s == b"\n16 1\n255\n"));
    assert_eq!(&frame[frame.len() - 48..][..6], &[0, 0, 0, 255, 255, 255]);
    let card = saves.join("card-a.raw");
    let mut bytes = fs::read(&card).unwrap();
    assert_eq!(bytes.len(), 2 << 20);
    assert_eq!(bytes[0xa000], 0x5a);

    // A cold boot now faults. Resume must instead return to the wait loop and leave
    // a newer card untouched, including a save another game made after the snapshot.
    fs::write(&game, disc(true)).unwrap();
    bytes[0xa000] = 0x42;
    fs::write(&card, &bytes).unwrap();
    let resumed = run("resume");
    assert!(resumed.status.success(), "{}", String::from_utf8_lossy(&resumed.stderr));
    assert_eq!(fs::read(&card).unwrap(), bytes);
    let qr = saves.join("GC/qr");
    let state = fs::read(&qr).unwrap();
    assert!(state.starts_with(b"SOL-GC\0\0"));
    let fault = run("fresh");
    assert!(!fault.status.success());
    assert!(String::from_utf8_lossy(&fault.stderr).contains("GameCube stopped"));
    assert_eq!(fs::read(qr).unwrap(), state);
    assert!(!root.join("playing").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn gamecube_disc_changes_are_checked_and_saved() {
    use std::io::Write;
    use std::process::Stdio;

    let root = std::env::temp_dir().join(format!("solhost-gc-pair-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let first = root.join("Game (Disc 1).iso");
    let second = root.join("Game (Disc 2).iso");
    fs::write(&first, disc(false)).unwrap();
    let mut image = disc(false);
    image[6] = 1;
    fs::write(&second, &image).unwrap();
    let menu = |start: &str, actions: &[u8], current: usize| {
        let mut host = Command::new(env!("CARGO_BIN_EXE_solhost"))
            .arg("gamecube").arg(&first)
            .env("SOL_DISPLAY", "offscreen").env("SOLUI_DEVICE", "tsp")
            .env("SOLHOST_SOUND", "0").env("SOLHOST_GX", "software")
            .env("SOLHOST_SAVES", root.join("saves")).env("SOL_PLAYING", root.join("playing"))
            .env("SOLHOST_MENU", "1").env("SOLHOST_MENU_AT", "1")
            .env("SOLHOST_START", start).env("SOLHOST_FRAMES", "3")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().unwrap();
        host.stdin.take().unwrap().write_all(actions).unwrap();
        let output = host.wait_with_output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let (menu, replies) = stdout.split_once('\n').unwrap();
        assert!(menu.ends_with(&format!("\t{current}\t2")), "{menu:?}");
        replies.to_owned()
    };
    let replies = menu("fresh", b"save\ndisc\t2\nsave\nquit\n", 1);
    assert!(replies.starts_with("saved\t1\ndisc\t2\nsaved\t2\n"), "{replies:?}");
    menu("resume", b"disc\t1\nquit\n", 2);
    menu("state-2", b"load\t1\n", 2);
    menu("resume", b"quit\n", 1);
    image[1] = b'Z';
    fs::write(second, image).unwrap();
    assert!(menu("resume", b"disc\t2\nquit\n", 1).starts_with("disc-failed\n"));
    fs::remove_dir_all(root).unwrap();
}
