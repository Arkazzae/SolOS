//! Run the real binary, its cores, EGL presentation and Quick Resume without a physical display.
//! The cartridge is a tiny mapper-0 program which paints the universal background red.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

#[path = "../../cores/psp/tests/common/iso_image.rs"]
mod iso_image;
#[path = "../../cores/psp/tests/common/module_image.rs"]
mod module_image;

fn cartridge(root: &Path) -> PathBuf {
    let mut rom = b"NES\x1a\x01\x01\0\0\0\0\0\0\0\0\0\0".to_vec();
    let mut prg = vec![0xea; 16384];
    let program = [
        0x78, 0xd8, 0xa2, 0xff, 0x9a, // SEI, CLD, LDX #FF, TXS
        0xa9, 0x00, 0x8d, 0x00, 0x20, 0x8d, 0x01, 0x20, // disable NMI and rendering
        0xa9, 0x3f, 0x8d, 0x06, 0x20, 0xa9, 0x00, 0x8d, 0x06, 0x20, // palette address 3F00
        0xa9, 0x16, 0x8d, 0x07, 0x20, // red universal background
        0xa9, 0x08, 0x8d, 0x01, 0x20, // enable background
        0x4c, 0x21, 0x80, // wait forever
    ];
    prg[..program.len()].copy_from_slice(&program);
    for at in [0x3ffa, 0x3ffc, 0x3ffe] { prg[at..at + 2].copy_from_slice(&[0, 0x80]); }
    rom.extend(prg);
    rom.extend([0; 8192]);
    let cartridge = root.join("red.nes");
    fs::write(&cartridge, rom).unwrap();
    cartridge
}

/// Kills the host if the test is still waiting for it after `secs`, so that a host that never says what the test
/// waits for fails the test rather than hanging it. Dropping the sender ends the watch.
fn watchdog(pid: u32, secs: u64) -> Sender<()> {
    let (done, wait) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if wait.recv_timeout(Duration::from_secs(secs)) == Err(RecvTimeoutError::Timeout) {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    });
    done
}

/// Reads the host's log until a line with `text` in it: past that point its signal handlers are in place.
fn wait_for(log: &mut impl BufRead, text: &str) {
    let mut line = String::new();
    loop {
        line.clear();
        assert!(log.read_line(&mut line).unwrap() > 0, "the host ended before saying {text:?}");
        if line.contains(text) {
            return;
        }
    }
}

#[test]
fn the_resume_check_requires_a_real_snapshot_and_uses_its_own_saves() {
    let root = std::env::temp_dir().join(format!("solhost-check-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let game = root.join("Red (Test).nes");
    fs::rename(cartridge(&root), &game).unwrap();
    let host = env!("CARGO_BIN_EXE_solhost");
    let output = Command::new("sh")
        .arg("tools/check-resume.sh").arg("nes").arg(&game)
        .env("TMPDIR", &root).env("SOLHOST", host).env("SOLHOST_SAVES", root.join("saves"))
        .output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("PASS nes Red (Test).nes"));
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    let output = Command::new(host)
        .arg("nes").arg(&game)
        .env("SOL_PLAYING", root.join("playing")).env("SOLHOST_SAVES", root.join("saves"))
        .env("SOLHOST_START", "resume").env("SOLHOST_REQUIRE_STATE", "1")
        .env("SOL_DISPLAY", "offscreen").env("SOLHOST_FRAMES", "2").env("SOLHOST_SOUND", "0")
        .output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("could not restore resume"));
    fs::remove_dir_all(root).unwrap();
}

/// A game kept in an archive runs as its cartridge does, its saves under the archive's name, and
/// one with no game in it is said to have none.
#[test]
fn a_cartridge_in_an_archive_plays() {
    let root = std::env::temp_dir().join(format!("solhost-archive-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let rom = fs::read(cartridge(&root)).unwrap();
    let host = |game: &Path, capture: &Path| {
        Command::new(env!("CARGO_BIN_EXE_solhost"))
            .arg("nes").arg(game)
            .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
            .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "12")
            .env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", root.join("saves"))
            .env("SOLHOST_SHOT", capture).env("SOLHOST_SHOT_FRAME", "12")
            .output().unwrap()
    };
    let zip = root.join("Red (World).zip");
    fs::write(&zip, archive::zip(&[("readme.txt", b"notes"), ("Red (World).nes", &rom)], true)).unwrap();
    let capture = root.join("frame.ppm");
    let output = host(&zip, &capture);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let frame = fs::read(capture).unwrap();
    let pixels = frame.strip_prefix(b"P6\n1280 720\n255\n").expect("the built-in display's dimensions");
    let at = (360 * 1280 + 640) * 3;
    let [r, g, b] = <[u8; 3]>::try_from(&pixels[at..at + 3]).unwrap();
    assert!(r > 100 && r > g.saturating_mul(2) && r > b.saturating_mul(2), "red cartridge, got {r},{g},{b}");
    assert!(root.join("saves/nes/Red (World)/time").is_file());

    let empty = root.join("Empty.zip");
    fs::write(&empty, archive::zip(&[("readme.txt", b"notes")], false)).unwrap();
    let output = host(&empty, &root.join("none.ppm"));
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no nes game"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_playlist_shares_one_card_and_restores_the_disc_with_each_state() {
    let root = std::env::temp_dir().join(format!("solhost-playlist-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    // A one-file ISO, PSX.EXE just loops. Disc two has data but cannot boot on its own.
    let mut iso = vec![0u8; 20 * 2048];
    let pvd = &mut iso[16 * 2048..];
    pvd[..7].copy_from_slice(b"\x01CD001\x01");
    pvd[40] = 1;
    pvd[158] = 17;
    pvd[166..170].copy_from_slice(&2048u32.to_le_bytes());
    let record = &mut iso[17 * 2048..];
    record[0] = 42;
    record[2] = 18;
    record[10..14].copy_from_slice(&4096u32.to_le_bytes());
    record[32] = 9;
    record[33..42].copy_from_slice(b"PSX.EXE;1");
    let exe = &mut iso[18 * 2048..];
    exe[..8].copy_from_slice(b"PS-X EXE");
    for at in [0x10, 0x18] {
        exe[at..at + 4].copy_from_slice(&0x8001_0000u32.to_le_bytes());
    }
    exe[0x1c] = 8;
    exe[2048..2052].copy_from_slice(&0x1000_ffffu32.to_le_bytes());
    fs::write(root.join("First.iso"), &iso).unwrap();
    iso[16 * 2048 + 40] = 2;
    iso[18 * 2048..].fill(0);
    fs::write(root.join("Second.iso"), &iso).unwrap();
    fs::write(root.join("Game.m3u"), "First.iso\nSecond.iso\nMissing.iso\n").unwrap();
    let menu = |start: &str, actions: &[u8], disc: usize| {
        let mut host = Command::new(env!("CARGO_BIN_EXE_solhost"))
            .arg("ps1").arg(root.join("Game.m3u"))
            .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
            .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "12")
            .env("SOLHOST_START", start).env("SOLHOST_SAVES", root.join("saves"))
            .env("SOLHOST_MENU", "1").env("SOLHOST_MENU_AT", "6").env("SOLHOST_DATA", &root)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().unwrap();
        let _watch = watchdog(host.id(), 20);
        host.stdin.take().unwrap().write_all(actions).unwrap();
        let output = host.wait_with_output().unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let (menu, replies) = stdout.split_once('\n').unwrap();
        assert!(menu.ends_with(&format!("\t{disc}\t3")), "{menu:?} {log}");
        replies.to_owned()
    };
    let saves = root.join("saves/ps1/Game");
    let replies = menu("fresh", b"save\ndisc\t3\ndisc\t2\nsave\nquit\n", 1);
    assert!(replies.starts_with("saved\t1\ndisc-failed\ndisc\t2\nsaved\t2\n"), "{replies:?}");
    assert_eq!(fs::metadata(saves.join("sram")).unwrap().len(), 128 * 1024);
    assert!(menu("resume", b"disc\t1\nquit\n", 2).starts_with("disc\t1\n"));
    menu("resume", b"quit\n", 1);
    menu("state-2", b"load\t1\n", 2);
    menu("resume", b"load\t2\n", 1);
    menu("resume", b"quit\n", 2);
    // Neither a wrong replacement image nor a missing one may disturb the running game.
    iso[16 * 2048 + 40] = 3;
    fs::write(root.join("Second.iso"), &iso).unwrap();
    menu("state-1", b"load\t2\n", 1);
    menu("resume", b"quit\n", 1);
    fs::remove_file(root.join("Second.iso")).unwrap();
    menu("state-1", b"load\t2\n", 1);
    menu("resume", b"quit\n", 1);
    assert_eq!(fs::read_dir(root.join("saves/ps1")).unwrap().count(), 1);
    fs::remove_dir_all(root).unwrap();
}

/// The frontend lists as games the very files the host can take out of an archive.
#[test]
fn the_frontend_and_the_archives_know_the_same_files() {
    for sys in ["nes", "snes", "gb", "gbc", "gba", "n64", "pico8", "sms", "sg1000", "mars", "neogeo", "a7800", "lynx", "ws", "vb", "n3ds", "wii", "sgx", "a2600"] {
        assert_eq!(solui::games::extensions(sys), archive::extensions(sys), "{sys}");
    }
    // The one that is wider on purpose: a Game Gear card is a Master System card, so its archive
    // may hold a dump tagged ".sms", while a loose ".sms" still belongs to the Master System's folder.
    assert_eq!(archive::extensions("gg"), Some(["gg", "sms"].as_slice()));
    assert_eq!(solui::games::extensions("gg"), Some(["gg"].as_slice()));
    assert_eq!(archive::extensions("ps1"), None);
    assert_eq!(solui::games::extensions("psp"), Some(["iso"].as_slice()));
    assert_eq!(archive::extensions("psp"), None);
}

/// A PSP program that appends a boot record to the Memory Stick, draws a red band across the LCD
/// for four vblanks and returns to the kernel.
fn psp_disc() -> Vec<u8> {
    use module_image::word;
    const ENTRY: u32 = 0x0880_4000;
    let mut elf = module_image::image(ENTRY, false, "Stripe", None, 0xd632_acdb);
    // Import sceDisplayWaitVblankStart, sceIoOpen, sceIoWrite and sceIoClose.
    word(&mut elf, 0x16c, ENTRY + 0x100);
    word(&mut elf, 0x170, ENTRY + 0x128);
    for (at, name, count, nids, stub) in [(0x200, 0x130, 1, 0x160, 0x180), (0x214, 0x140, 3, 0x164, 0x188)] {
        word(&mut elf, at, ENTRY + name);
        elf[at + 8] = 5;
        elf[at + 10] = count;
        word(&mut elf, at + 12, ENTRY + nids);
        word(&mut elf, at + 16, ENTRY + stub);
    }
    elf[0x230..0x23a].copy_from_slice(b"sceDisplay");
    elf[0x240..0x250].copy_from_slice(b"IoFileMgrForUser");
    for (i, nid) in [0x984c_27e7, 0x109f_50bc, 0x42ec_03ac, 0x810c_4bc3].into_iter().enumerate() {
        word(&mut elf, 0x260 + i * 4, nid);
    }
    let path = b"ms0:/PSP/SAVEDATA/BOOT.BIN\0";
    elf[0x1d0..0x1d0 + path.len()].copy_from_slice(path);
    // Place the program after the import table, leaving the ELF module info intact.
    word(&mut elf, 24, ENTRY + 0x1a0);
    word(&mut elf, 0x1c4, ENTRY + 0x1a0);
    word(&mut elf, 68, 0x300);
    let jal = |stub: u32| 0x0c00_0000 | ((ENTRY + stub) >> 2);
    let code = [
        0x03e0_8021, // move s0, ra
        0x3c04_0880, // lui a0, 0x0880
        0x3484_40d0, // ori a0, a0, 0x40d0 (path)
        0x2405_0302, // li a1, WRONLY | CREAT | APPEND
        jal(0x188),  // sceIoOpen
        0x2406_01ff, // li a2, 0777
        0x0040_8821, // move s1, v0 (file descriptor)
        0x0220_2021, // move a0, s1
        0x3c05_0880, // lui a1, 0x0880
        0x34a5_4044, // ori a1, a1, 0x4044 (module name)
        jal(0x190),  // sceIoWrite
        0x2406_0006, // li a2, 6
        jal(0x198),  // sceIoClose
        0x0220_2021, // move a0, s1
        0x2411_0004, // li s1, 4
        0x3c08_0404, // frame: lui t0, 0x0404 (row 128, 512 pixels to a row)
        0x3509_8000, // ori t1, t0, 0x8000 (row 144)
        0x240a_00ff, // li t2, 255 (red)
        0xad0a_0000, // pixel: sw t2, 0(t0)
        0x2508_0004, // addiu t0, t0, 4
        0x1509_fffd, // bne t0, t1, pixel
        0,
        jal(0x180),  // sceDisplayWaitVblankStart
        0,
        0x2631_ffff, // addiu s1, s1, -1
        0x1620_fff5, // bnez s1, frame
        0,
        0x0200_0008, // jr s0
        0x2402_0000, // li v0, 0
    ];
    for (i, instruction) in code.into_iter().enumerate() {
        word(&mut elf, 0x2a0 + i * 4, instruction);
    }
    iso_image::image(&elf, None)
}

#[test]
fn psp_saves_while_running_and_keeps_the_memory_stick_across_restarts() {
    let root = std::env::temp_dir().join(format!("solhost-psp-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let game = root.join("Stripe.iso");
    fs::write(&game, psp_disc()).unwrap();
    let mut host = Command::new(env!("CARGO_BIN_EXE_solhost"))
        .arg("psp").arg(&game)
        .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
        .env("SOLHOST_SOUND", "0").env("SOLHOST_DATA", &root).env("SOLHOST_SAVES", root.join("saves"))
        .env("SOLHOST_START", "resume").env("SOLHOST_QR", "1").env("SOLHOST_STATES", "1")
        .env("SOLHOST_MENU", "1").env("SOLHOST_MENU_AT", "1").env("SOLHOST_QUICK_SAVE_AT", "1")
        .env("SOLHOST_FRAMES", "10").env("SOLHOST_SHOT", root.join("late.ppm")).env("SOLHOST_SHOT_FRAME", "10")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    let _watch = watchdog(host.id(), 60);
    let mut stdout = BufReader::new(host.stdout.take().unwrap());
    let mut line = String::new();
    if stdout.read_line(&mut line).unwrap() == 0 {
        let output = host.wait_with_output().unwrap();
        panic!("host ended before the PSP menu: {}", String::from_utf8_lossy(&output.stderr));
    }
    let menu: Vec<_> = line.trim_end().split('\t').collect();
    assert_eq!(menu.first(), Some(&"system-menu"), "{line}");
    assert_eq!(&menu[2..4], ["480", "272"]);
    let frame = fs::read(menu[1]).unwrap();
    let pixels = &frame[frame.len() - 480 * 272 * 3..];
    let middle = (136 * 480 + 240) * 3;
    assert_eq!(&pixels[middle..middle + 3], [255, 0, 0]);
    assert_eq!(&pixels[..3], [0, 0, 0]);
    let psp = root.join("saves/psp");
    let file = psp.join("memory-stick/PSP/SAVEDATA/BOOT.BIN");
    assert_eq!(fs::read(&file).unwrap(), b"Stripe");
    host.stdin.take().unwrap().write_all(b"save\nreset\n").unwrap();
    line.clear();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "saved\t2\n");
    let output = host.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(!root.join("late.ppm").exists(), "the guest exited before the host's frame limit");
    assert_eq!(fs::read(file).unwrap(), b"StripeStripe");
    assert!(psp.join("console-key").is_file());
    assert!(psp.join("Stripe/time").is_file());
    for slot in ["state-1", "state-2"] {
        assert!(fs::metadata(psp.join("Stripe").join(slot)).unwrap().len() > 1024);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_handheld_runtime_draws_a_game_and_keeps_quick_resume() {
    let root = std::env::temp_dir().join(format!("solhost-runtime-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let cartridge = cartridge(&root);
    let capture = root.join("frame.ppm");
    let output = Command::new(env!("CARGO_BIN_EXE_solhost"))
        .arg("nes").arg(&cartridge)
        .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
        .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "12")
        .env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", root.join("saves"))
        .env("SOLHOST_SHOT", &capture).env("SOLHOST_SHOT_FRAME", "12")
        .output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let frame = fs::read(capture).unwrap();
    let pixels = frame.strip_prefix(b"P6\n1280 720\n255\n").expect("the built-in display's dimensions");
    assert_eq!(pixels.len(), 1280 * 720 * 3);
    assert_eq!(&pixels[..3], [0, 0, 0], "black bars outside the NES's picture");
    let at = (360 * 1280 + 640) * 3;
    let [r, g, b] = <[u8; 3]>::try_from(&pixels[at..at + 3]).unwrap();
    assert!(r > 100 && r > g.saturating_mul(2) && r > b.saturating_mul(2), "red cartridge, got {r},{g},{b}");
    let saves = root.join("saves/nes/red");
    assert!(fs::metadata(saves.join("qr")).unwrap().len() > 0);
    assert!(fs::metadata(saves.join("qr.ppm")).unwrap().len() > 0);
    assert!(saves.join("time").is_file());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_power_menu_gets_a_durable_save_before_the_host_waits_and_can_resume_it() {
    let root = std::env::temp_dir().join(format!("solhost-menu-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let cartridge = cartridge(&root);
    let mut host = Command::new(env!("CARGO_BIN_EXE_solhost"))
        .arg("nes").arg(&cartridge)
        .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
        .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "12")
        .env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", root.join("saves"))
        .env("SOLHOST_MENU", "1").env("SOLHOST_MENU_AT", "6").env("SOLHOST_DATA", &root)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    let mut stdout = BufReader::new(host.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let fields: Vec<_> = line.trim_end().split('\t').collect();
    assert_eq!(fields.first(), Some(&"system-menu"), "{line:?}");
    assert_eq!(&fields[2..4], ["240", "224"]);
    let shot = Path::new(fields[1]).to_owned();
    assert!(shot.is_file(), "the frontend can read the paused frame");
    let saves = root.join("saves/nes/red");
    assert_eq!(Path::new(fields[4]), saves);
    // Written right after the menu is told to open, the time played last.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !saves.join("time").is_file() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(fs::metadata(saves.join("qr")).unwrap().len() > 0, "saved before power-off can kill the waiting host");
    assert!(fs::metadata(saves.join("qr.ppm")).unwrap().len() > 0);
    assert!(saves.join("time").is_file());
    fs::write(root.join("settings"), "sound.volume=65\nvideo.brightness=80\npad.rumble=off\n").unwrap();
    let mut stdin = host.stdin.take().unwrap();
    // A failed write must answer the menu, without a false saved-N acknowledgement or a hang.
    let kept = root.join("kept-saves");
    fs::rename(&saves, &kept).unwrap();
    fs::write(&saves, b"not a directory").unwrap();
    stdin.write_all(b"save\n").unwrap();
    stdin.flush().unwrap();
    line.clear();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "save-failed\n");
    fs::remove_file(&saves).unwrap();
    fs::rename(&kept, &saves).unwrap();
    fs::write(saves.join("state-255"), b"older state").unwrap();
    stdin.write_all(b"save\n").unwrap();
    stdin.flush().unwrap();
    line.clear();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "saved\t256\n");
    assert!(saves.join("state-256").is_file());
    stdin.write_all(b"shader\tcrt\nresume\n").unwrap();
    stdin.flush().unwrap();
    let output = host.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(!shot.exists(), "temporary menu frame is released after handover");
    fs::remove_dir_all(root).unwrap();
}

/// Falling asleep says `asleep` on standard output, where solui reads it to put the TV on standby and let go of
/// the pads. Waking takes a pad's Xbox button, which a test has none of, so `awake` is not driven here: it goes
/// through the same `tell` as `asleep`.
#[test]
fn falling_asleep_tells_the_frontend_on_standard_output() {
    let root = std::env::temp_dir().join(format!("solhost-asleep-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let cartridge = cartridge(&root);
    let mut host = Command::new(env!("CARGO_BIN_EXE_solhost"))
        .arg("nes").arg(&cartridge)
        .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
        .env("SOLHOST_SOUND", "0").env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", root.join("saves"))
        .env("SOLHOST_MENU", "1").env("SOLHOST_SLEEP_AFTER", "0").env("SOLHOST_DATA", &root)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().unwrap();
    let watch = watchdog(host.id(), 60);
    let mut stdout = BufReader::new(host.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "asleep\n");
    // The host now waits for a button that will not come, until the console shuts down: it ends well, with the
    // game on the card as it left it.
    unsafe { libc::kill(host.id() as i32, libc::SIGTERM) };
    let status = host.wait().unwrap();
    drop(watch);
    assert!(status.success(), "{status:?}");
    assert!(fs::metadata(root.join("saves/nes/red/qr")).unwrap().len() > 0);
    fs::remove_dir_all(root).unwrap();
}

/// A signal that shuts the console down (SIGTERM here) while a game plays leaves the game as quitting does: Quick
/// Resume, its frame, the cartridge's save and the time are on the card, and the host ends well.
#[test]
fn a_shutdown_signal_keeps_a_playing_game_on_the_card() {
    let root = std::env::temp_dir().join(format!("solhost-signal-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    // The same cartridge with a battery, for a save of its own.
    let mut rom = fs::read(cartridge(&root)).unwrap();
    rom[6] |= 2;
    let battery = root.join("battery.nes");
    fs::write(&battery, rom).unwrap();
    let mut host = Command::new(env!("CARGO_BIN_EXE_solhost"))
        .arg("nes").arg(&battery)
        .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
        .env("SOLHOST_SOUND", "0").env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", root.join("saves"))
        .stdout(Stdio::null()).stderr(Stdio::piped())
        .spawn().unwrap();
    let watch = watchdog(host.id(), 60);
    let mut log = BufReader::new(host.stderr.take().unwrap());
    wait_for(&mut log, "solhost: players");
    // While the game runs, the cloud sync is told which folder not to touch: the host's process and the game.
    let marker = root.join("playing");
    assert_eq!(fs::read_to_string(&marker).unwrap(), format!("{}\tnes/battery\n", host.id()));
    // Some frames played, though one would do.
    std::thread::sleep(Duration::from_millis(500));
    unsafe { libc::kill(host.id() as i32, libc::SIGTERM) };
    let status = host.wait().unwrap();
    drop(watch);
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut log, &mut rest).unwrap();
    assert!(status.success(), "{status:?}: {rest}");
    assert!(!marker.exists(), "the marker is taken down when the host leaves");
    let saves = root.join("saves/nes/battery");
    for file in ["qr", "qr.ppm", "sram"] {
        assert!(fs::metadata(saves.join(file)).unwrap().len() > 0, "{file}");
    }
    assert!(saves.join("time").is_file());
    fs::remove_dir_all(root).unwrap();
}

/// Starting the game again from the menu (reset) makes a core anew, and the save it starts with is the running
/// core's, not the card's copy, which is older when the last write failed. The cartridge here has a battery and
/// counts its starts in the first byte of its save memory; the card is blocked while the menu opens, so nothing of
/// the first start's count is on it, and the second start must go on from the first's.
#[test]
fn starting_again_goes_on_from_the_save_of_the_game_that_ran() {
    let root = std::env::temp_dir().join(format!("solhost-restart-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let mut rom = b"NES\x1a\x01\x01\x02\0\0\0\0\0\0\0\0\0".to_vec();
    let mut prg = vec![0xea; 16384];
    let program = [
        0x78, 0xd8, 0xa2, 0xff, 0x9a, // SEI, CLD, LDX #FF, TXS
        0xee, 0x00, 0x60, // INC $6000: one more start
        0x4c, 0x08, 0x80, // wait forever
    ];
    prg[..program.len()].copy_from_slice(&program);
    for at in [0x3ffa, 0x3ffc, 0x3ffe] { prg[at..at + 2].copy_from_slice(&[0, 0x80]); }
    rom.extend(prg);
    rom.extend([0; 8192]);
    let game = root.join("counter.nes");
    fs::write(&game, rom).unwrap();
    let saves = root.join("saves");
    fs::write(&saves, b"not a directory").unwrap();
    let mut host = Command::new(env!("CARGO_BIN_EXE_solhost"))
        .arg("nes").arg(&game)
        .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
        .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "40")
        .env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", &saves)
        .env("SOLHOST_MENU", "1").env("SOLHOST_MENU_AT", "5").env("SOLHOST_DATA", &root)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    let watch = watchdog(host.id(), 60);
    let mut stdout = BufReader::new(host.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert!(line.starts_with("system-menu\t"), "{line:?}");
    let mut log = BufReader::new(host.stderr.take().unwrap());
    // The menu's checkpoint has failed by now; the card works again from here on.
    wait_for(&mut log, "menu: solui told");
    fs::remove_file(&saves).unwrap();
    fs::create_dir_all(&saves).unwrap();
    let mut stdin = host.stdin.take().unwrap();
    stdin.write_all(b"reset\nresume\n").unwrap();
    stdin.flush().unwrap();
    let status = host.wait().unwrap();
    drop(watch);
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut log, &mut rest).unwrap();
    assert!(status.success(), "{status:?}: {rest}");
    let sram = fs::read(saves.join("nes/counter/sram")).unwrap();
    assert_eq!(sram[0], 2, "the second start counted on from the first: {rest}");
    fs::remove_dir_all(root).unwrap();
}

/// The same shutdown while the game's menu waits for solui's command: the host does not wait for one (solui may
/// be gone with the console) but ends, its menu frame removed.
#[test]
fn a_shutdown_signal_ends_a_game_waiting_in_its_menu() {
    let root = std::env::temp_dir().join(format!("solhost-signal-menu-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let cartridge = cartridge(&root);
    let mut host = Command::new(env!("CARGO_BIN_EXE_solhost"))
        .arg("nes").arg(&cartridge)
        .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
        .env("SOLHOST_SOUND", "0").env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", root.join("saves"))
        .env("SOLHOST_MENU", "1").env("SOLHOST_MENU_AT", "3").env("SOLHOST_DATA", &root)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().unwrap();
    let watch = watchdog(host.id(), 60);
    let mut stdout = BufReader::new(host.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let fields: Vec<_> = line.trim_end().split('\t').collect();
    assert_eq!(fields.first(), Some(&"system-menu"), "{line:?}");
    let shot = Path::new(fields[1]).to_owned();
    // Standard input stays open: the host ends on the signal, not on solui's pipe closing.
    let _stdin = host.stdin.take().unwrap();
    unsafe { libc::kill(host.id() as i32, libc::SIGTERM) };
    let status = host.wait().unwrap();
    drop(watch);
    assert!(status.success(), "{status:?}");
    assert!(!shot.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_failed_quick_save_does_not_report_success() {
    let root = std::env::temp_dir().join(format!("solhost-quick-failed-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let cartridge = cartridge(&root);
    let blocked = root.join("blocked");
    fs::write(&blocked, b"not a directory").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_solhost"))
        .arg("nes").arg(&cartridge)
        .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
        .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "12")
        .env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", &blocked)
        .env("SOLHOST_QUICK_SAVE_AT", "4").env("SOLHOST_STATES", "1")
        .output().unwrap();
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{log}");
    assert!(log.contains("cannot save state"), "{log}");
    assert!(!log.contains("quick save, state"), "{log}");
    fs::remove_dir_all(root).unwrap();
}

/// The Xbox button with LB (here SOLHOST_QUICK_SAVE_AT) saves a new state with its frame, without
/// the menu, and says so in the corner; with states off (hardcore) it saves none and says nothing.
#[test]
fn a_quick_save_keeps_a_state_and_says_so_in_the_corner() {
    for states in [true, false] {
        let root = std::env::temp_dir().join(format!("solhost-quick-{}-{states}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let cartridge = cartridge(&root);
        let capture = root.join("frame.ppm");
        let output = Command::new(env!("CARGO_BIN_EXE_solhost"))
            .arg("nes").arg(&cartridge)
            .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
            .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "12")
            .env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", root.join("saves"))
            .env("SOLHOST_QUICK_SAVE_AT", "4").env("SOLHOST_STATES", if states { "1" } else { "0" })
            .env("SOLHOST_SHOT", &capture).env("SOLHOST_SHOT_FRAME", "8")
            .output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let saves = root.join("saves/nes/red");
        assert_eq!(saves.join("state-1").is_file(), states, "a state only when states may be saved");
        assert_eq!(saves.join("state-1.ppm").is_file(), states);
        // The corner, top left in the black bar beside the NES's picture: the note's pill, or black.
        let frame = fs::read(capture).unwrap();
        let pixels = frame.strip_prefix(b"P6\n1280 720\n255\n").unwrap();
        let lit = (40..80).flat_map(|y| (80..190).map(move |x| (y * 1280 + x) * 3)).any(|at| pixels[at..at + 3] != [0, 0, 0]);
        assert_eq!(lit, states, "the note in the corner");
        fs::remove_dir_all(root).unwrap();
    }
}

/// A Master System or Game Gear cartridge that paints its background red: mode 4 and the display on, then the
/// first colour in the palette. The Game Gear's colours are 12 bits, two bytes each.
fn red_sega_cartridge(game_gear: bool) -> Vec<u8> {
    let mut program = vec![
        0xf3, // DI
        0x31, 0xf0, 0xdf, // LD SP,$DFF0
        0x3e, 0x04, 0xd3, 0xbf, 0x3e, 0x80, 0xd3, 0xbf, // register 0: mode 4
        0x3e, 0x40, 0xd3, 0xbf, 0x3e, 0x81, 0xd3, 0xbf, // register 1: display on
        0x3e, 0x00, 0xd3, 0xbf, 0x3e, 0xc0, 0xd3, 0xbf, // colour RAM address 0
    ];
    let colour: &[u8] = if game_gear { &[0x0f, 0x00] } else { &[0x03] };
    for &byte in colour {
        program.extend([0x3e, byte, 0xd3, 0xbe]); // LD A,n; OUT ($BE),A
    }
    program.extend([0x18, 0xfe]); // JR $
    let mut rom = vec![0xff; 0x8000];
    rom[..program.len()].copy_from_slice(&program);
    rom
}

/// A HuCard that paints the display red: the fast clock, the VCE's first colour, and the background on over a tile map
/// of nothing but tile 0.
fn red_hucard() -> Vec<u8> {
    let mut program = vec![
        0x78, // SEI
        0xd4, // CSH
        0xa9, 0xff, 0x53, 0x01, // LDA #$FF; TAM #0: the hardware at $0000
        0xa9, 0xf8, 0x53, 0x02, // LDA #$F8; TAM #1: work RAM at $2000
        0x9c, 0x02, 0x04, 0x9c, 0x03, 0x04, // STZ $0402; STZ $0403: colour 0
        0xa9, 0x38, 0x8d, 0x04, 0x04, // LDA #$38; STA $0404: red
        0x9c, 0x05, 0x04, // STZ $0405
        0x03, 0x05, 0x13, 0x80, 0x23, 0x00, // ST0 #5; ST1 #$80; ST2 #0: the VDC's background on
    ];
    let here = 0xe000 + program.len() as u16;
    program.extend([0x4c, here as u8, (here >> 8) as u8]); // JMP to itself
    let mut rom = vec![0xff; 0x8000];
    rom[..program.len()].copy_from_slice(&program);
    rom[0x1ffe] = 0x00;
    rom[0x1fff] = 0xe0;
    rom
}

/// A card in a file or in an archive shows its picture in the middle of the screen, and keeps Quick Resume.
#[test]
fn the_pc_engine_plays() {
    let root = std::env::temp_dir().join(format!("solhost-pce-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let rom = red_hucard();
    let plain = root.join("Red (Japan).pce");
    fs::write(&plain, &rom).unwrap();
    let zipped = root.join("Zipped (USA).zip");
    fs::write(&zipped, archive::zip(&[("readme.txt", b"notes"), ("Zipped (USA).pce", &rom)], true)).unwrap();
    for game in [plain, zipped] {
        let capture = root.join("pce.ppm");
        let output = Command::new(env!("CARGO_BIN_EXE_solhost"))
            .arg("pce").arg(&game)
            .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
            .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "12")
            .env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", root.join("saves"))
            .env("SOLHOST_SHOT", &capture).env("SOLHOST_SHOT_FRAME", "12")
            .output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let frame = fs::read(capture).unwrap();
        let pixels = frame.strip_prefix(b"P6\n1280 720\n255\n").expect("the built-in display's dimensions");
        let at = (360 * 1280 + 640) * 3;
        let [r, g, b] = <[u8; 3]>::try_from(&pixels[at..at + 3]).unwrap();
        assert!(r > 100 && r > g.saturating_mul(2) && r > b.saturating_mul(2), "red card, got {r},{g},{b}");
        assert_eq!(&pixels[..3], [0, 0, 0], "black bars outside the picture");
        let saves = root.join("saves").join("pce").join(game.file_stem().unwrap());
        assert!(fs::metadata(saves.join("qr")).unwrap().len() > 0, "Quick Resume");
    }
    fs::remove_dir_all(root).unwrap();
}

/// The console's id, not the cartridge's header, says which console a game is for; a Master System game may be
/// in an archive. Each paints its picture in the middle of the screen with black beside it, and keeps Quick Resume.
#[test]
fn the_master_system_and_the_game_gear_play() {
    let root = std::env::temp_dir().join(format!("solhost-sega-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    for (sys, file, game_gear) in [("sms", "Red (World).zip", false), ("gg", "red.gg", true)] {
        let rom = red_sega_cartridge(game_gear);
        let game = root.join(file);
        if game_gear {
            fs::write(&game, &rom).unwrap();
        } else {
            fs::write(&game, archive::zip(&[("readme.txt", b"notes"), ("Red (World).sms", &rom)], true)).unwrap();
        }
        let capture = root.join(format!("{sys}.ppm"));
        let output = Command::new(env!("CARGO_BIN_EXE_solhost"))
            .arg(sys).arg(&game)
            .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
            .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "12")
            .env("SOLHOST_START", "fresh").env("SOLHOST_SAVES", root.join("saves"))
            .env("SOLHOST_SHOT", &capture).env("SOLHOST_SHOT_FRAME", "12")
            .output().unwrap();
        assert!(output.status.success(), "{sys}: {}", String::from_utf8_lossy(&output.stderr));
        let frame = fs::read(capture).unwrap();
        let pixels = frame.strip_prefix(b"P6\n1280 720\n255\n").expect("the built-in display's dimensions");
        let at = (360 * 1280 + 640) * 3;
        let [r, g, b] = <[u8; 3]>::try_from(&pixels[at..at + 3]).unwrap();
        assert!(r > 100 && r > g.saturating_mul(2) && r > b.saturating_mul(2), "{sys}: red cartridge, got {r},{g},{b}");
        assert_eq!(&pixels[..3], [0, 0, 0], "{sys}: black bars outside the picture");
        let saves = root.join("saves").join(sys).join(game.file_stem().unwrap());
        assert!(fs::metadata(saves.join("qr")).unwrap().len() > 0, "{sys}: Quick Resume");
        assert!(saves.join("time").is_file());
    }
    let empty = root.join("Empty.zip");
    fs::write(&empty, archive::zip(&[("readme.txt", b"notes")], false)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_solhost"))
        .arg("gg").arg(&empty).env("SOL_PLAYING", root.join("playing")).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no gg game"));
    fs::remove_dir_all(root).unwrap();
}

/// The host as it runs when the frontend gives it no SOLHOST_SAVES: only the console's data directory, and the
/// profile SOL_USER names when that is given. Offscreen, 60 frames a second, for `frames` of them.
fn host_without_saves(root: &Path, data: &Path, game: &Path, frames: &str, user: Option<&str>) -> Command {
    let mut host = Command::new(env!("CARGO_BIN_EXE_solhost"));
    host.arg("nes").arg(game)
        .env("SOL_PLAYING", root.join("playing")).env("SOLUI_DEVICE", "tsp").env("SOL_DISPLAY", "offscreen")
        .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", frames)
        .env("SOLHOST_START", "fresh").env("SOLHOST_DATA", data)
        .env_remove("SOLHOST_SAVES").env_remove("SOL_USER").stdout(Stdio::null()).stderr(Stdio::piped());
    if let Some(user) = user {
        host.env("SOL_USER", user);
    }
    host
}

/// With no SOLHOST_SAVES the host works for the current profile: the one /data/user names, else the first, and
/// SOL_USER in their place. Its saves and its journal go to that profile's folder (users/<id>), and nothing is
/// written where /data/saves and /data/activity used to be.
#[test]
fn without_saves_given_the_host_keeps_to_the_current_profile() {
    let root = std::env::temp_dir().join(format!("solhost-profiles-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let game = cartridge(&root);
    let mut running = Vec::new();
    for (named, user, id) in [(None, None, "1"), (Some("2\n"), None, "2"), (Some("2\n"), Some("3"), "3")] {
        let data = root.join(format!("data-{id}"));
        fs::create_dir_all(&data).unwrap();
        if let Some(text) = named {
            fs::write(data.join("user"), text).unwrap();
        }
        // A session of a whole second, or the journal has nothing to say about it.
        let host = host_without_saves(&root, &data, &game, "100", user).spawn().unwrap();
        running.push((id, data, host));
    }
    for (id, data, host) in running {
        let output = host.wait_with_output().unwrap();
        assert!(output.status.success(), "profile {id}: {}", String::from_utf8_lossy(&output.stderr));
        let profile = data.join("users").join(id);
        let saves = profile.join("saves/nes/red");
        assert!(saves.join("time").is_file() && fs::metadata(saves.join("qr")).unwrap().len() > 0, "profile {id}");
        let journal = fs::read_to_string(profile.join("activity")).unwrap();
        let fields: Vec<&str> = journal.trim_end().split('\t').collect();
        assert!(fields.len() == 4 && fields[1].parse::<u64>().unwrap() >= 1, "profile {id}: {journal:?}");
        assert_eq!(fields[2..], ["nes", "red"]);
        let profiles: Vec<_> = fs::read_dir(data.join("users")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(profiles, [id], "no other profile's folder");
        assert!(!data.join("saves").exists() && !data.join("activity").exists(), "profile {id}: the old places");
    }
    fs::remove_dir_all(root).unwrap();
}

/// A player logged in to RetroAchievements: the host reads the game's set from the console's shared folder
/// (ra/games) and the account and the unlocks already earned from the profile's (users/<id>/ra), and an unlock
/// goes to the queue there, for that account. The profile is the one /data/user names, or SOL_USER.
#[test]
fn an_unlock_is_queued_in_the_profiles_folder_from_the_shared_set() {
    let root = std::env::temp_dir().join(format!("solhost-ra-profiles-{}", std::process::id()));
    let data = root.join("data");
    fs::create_dir_all(data.join("ra/games")).unwrap();
    let game = cartridge(&root);
    let hash = cheevos::hash::bytes("nes", &fs::read(&game).unwrap()).expect("a NES hash");
    // True from the first frame, and an achievement unlocks once it has been true for 30 of them.
    let set = concat!(
        r#"{"Success":true,"GameId":42,"Title":"A Game","Sets":[{"Achievements":["#,
        r#"{"ID":11,"Title":"Eleven","MemAddr":"0xH0000=0xH0000.30.","Points":10,"Flags":3},"#,
        r#"{"ID":12,"Title":"Twelve","MemAddr":"0xH0000=0xH0000.30.","Points":5,"Flags":3}]}]}"#
    );
    fs::write(data.join("ra/games").join(format!("{hash}.json")), set).unwrap();
    // Ania (profile 1) and Bartek (profile 2) are both logged in; Bartek has Twelve already.
    for (id, account) in [("1", "Ania\tt0k\n"), ("2", "Bartek\tt1k\n")] {
        fs::create_dir_all(data.join("users").join(id).join("ra/unlocks")).unwrap();
        fs::write(data.join("users").join(id).join("ra/account"), account).unwrap();
    }
    fs::write(data.join("users/2/ra/unlocks/42"), "12\n").unwrap();
    fs::write(data.join("user"), "2\n").unwrap();
    let queued = |id: &str| {
        let own = data.join("users").join(id).join("ra");
        let held = cheevos::queue::lock(&own).unwrap();
        let (waiting, _) = cheevos::queue::read(&own, &held).unwrap();
        let mut waiting: Vec<_> = waiting.into_iter().map(|u| (u.user, u.achievement, u.hash)).collect();
        waiting.sort();
        waiting
    };
    let run = |user: Option<&str>| {
        let output = host_without_saves(&root, &data, &game, "40", user).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };

    run(None);
    assert_eq!(queued("2"), [("Bartek".to_owned(), 11, hash.clone())], "the current profile earned Eleven");
    assert!(queued("1").is_empty());
    run(Some("1"));
    assert_eq!(queued("1"), [("Ania".to_owned(), 11, hash.clone()), ("Ania".to_owned(), 12, hash.clone())]);
    assert_eq!(queued("2").len(), 1, "the other profile's queue was left as it was");
    assert!(!data.join("ra/queue").exists() && !data.join("ra/account").exists(), "nothing at the old places");
    fs::remove_dir_all(root).unwrap();
}
