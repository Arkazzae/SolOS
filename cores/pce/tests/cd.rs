//! Self-contained PC Engine CD data tracks. All guest code runs on the
//! HuC6280, including sector handshakes, interrupt handlers and pad reads.
use pce::{Error, PLAYERS, Pce, RUN, Region};

const SECTOR: usize = 2048;

fn track(sectors: usize) -> Vec<u8> {
    let mut image = vec![0; sectors * SECTOR];
    let h = &mut image[SECTOR..2 * SECTOR];
    h[..13].copy_from_slice(&[0, 0, 2, 1, 0, 0x40, 0, 0x40, 0x80, 0x81, 0xf7, 0x83, 0x84]);
    h[32..55].copy_from_slice(b"PC Engine CD-ROM SYSTEM");
    image
}

fn store(code: &mut Vec<u8>, port: u16, value: u8) {
    code.extend([0xa9, value, 0x8d, port as u8, (port >> 8) as u8]);
}

fn copy(code: &mut Vec<u8>, from: u16, to: u16) {
    code.extend([0xad, from as u8, (from >> 8) as u8, 0x8d, to as u8, (to >> 8) as u8]);
}

fn ack(code: &mut Vec<u8>) {
    store(code, 0x1802, 0x80);
    store(code, 0x1802, 0);
}

fn diagnostic() -> Vec<u8> {
    let mut image = track(4);
    let mut code = vec![];
    store(&mut code, 0x2200, 0);
    store(&mut code, 0x2201, 0x42); // IRQ2 at $4200
    copy(&mut code, 0x1000, 0x2300); // CD unit present
    store(&mut code, 0x1800, 0x81);
    for value in [8, 0, 0, 3, 1, 0] {
        store(&mut code, 0x1801, value);
        ack(&mut code);
    }
    store(&mut code, 0x1802, 0x40); // interrupt when data arrives
    code.extend([0x58, 0xad, 3, 0x23, 0xf0, 0xfb]); // CLI, wait for first IRQ
    copy(&mut code, 0x2302, 0x2301);
    copy(&mut code, 0x1808, 0x2304); // first byte read by CPU
    store(&mut code, 0x1802, 0x20); // interrupt when sector drained
    store(&mut code, 0x180b, 1); // remaining bytes to ADPCM RAM by DMA
    code.extend([0xad, 3, 0x23, 0xc9, 2, 0xd0, 0xf9]);
    copy(&mut code, 0x1801, 0x2305);
    copy(&mut code, 0x2302, 0x2306);
    ack(&mut code);
    ack(&mut code);
    store(&mut code, 0x180d, 12); // read from zero
    store(&mut code, 0x1808, 0xff);
    store(&mut code, 0x1809, 7);
    store(&mut code, 0x180d, 16); // length 2047
    store(&mut code, 0x180e, 13);
    store(&mut code, 0x180d, 0x60); // play once
    store(&mut code, 0x1802, 4); // IRQ at end of sample
    store(&mut code, 0x8000, 0x51); // ignored while locked
    store(&mut code, 0x1807, 0x80);
    code.extend([0xee, 0, 0x80]); // count cold boots
    copy(&mut code, 0x2304, 0x8002);
    let start = 0x4000 + code.len() as u16;
    store(&mut code, 0x1000, 3);
    store(&mut code, 0x1000, 0);
    store(&mut code, 0x1807, 0x80); // an IRQ handler can re-lock the RAM
    code.extend([0xad, 0, 0x10, 0x29, 8, 0x8d, 1, 0x80]); // active-low Run
    store(&mut code, 0x402, 0);
    store(&mut code, 0x403, 1);
    code.extend([0xad, 1, 0x80, 0xf0, 4, 0xa9, 7, 0x80, 2, 0xa9, 0x38]);
    code.extend([0x8d, 4, 4, 0x9c, 5, 4, 0x4c, start as u8, (start >> 8) as u8]);
    assert!(code.len() < 0x200);
    image[2 * SECTOR..2 * SECTOR + code.len()].copy_from_slice(&code);
    let handler = [
        0x48, 0xad, 3, 0x18, 0x8d, 2, 0x23, // save A, record IRQ flags
        0xee, 3, 0x23, 0x9c, 2, 0x18, // count IRQ, disable further IRQ2
        0x68, 0x40, // restore A and RTI
    ];
    image[0x1200..0x1200 + handler.len()].copy_from_slice(&handler);
    image[3 * SECTOR] = 0x42;
    for (i, sample) in image[3 * SECTOR + 1..].iter_mut().enumerate() {
        *sample = [0x12, 0x34, 0x98, 0xba, 0xe7][i % 5];
    }
    image
}

fn run(machine: &mut Pce, frames: usize, pad: u16) {
    for _ in 0..frames {
        machine.run_frame([pad; PLAYERS]);
    }
}

#[test]
fn irq_driven_transfer_plays_adpcm_and_reads_the_pad() {
    let image = diagnostic();
    let mut pce = Pce::new_cd(&image).unwrap();
    assert_eq!(pce.region(), Region::Japan);
    run(&mut pce, 6, 0);
    assert_eq!(&pce.ram()[0x300..0x307], &[0x7f, 0x41, 0x21, 2, 0x42, 0, 0x21], "{}", pce.debug());
    assert_eq!(&pce.save_data().unwrap()[..3], &[1, 8, 0x42]);
    assert_eq!(pce.dimensions(), (256, 240));
    assert!(pce.frame().iter().all(|&pixel| pixel == 0x001f));
    assert!(pce.audio().windows(2).any(|s| s[0] != s[1]));
    assert!(pce.audio().chunks_exact(2).all(|s| s[0] == s[1]));
    run(&mut pce, 2, RUN);
    assert_eq!(pce.save_data().unwrap()[1], 0);
    assert!(pce.frame().iter().all(|&pixel| pixel == 0xf800));
    run(&mut pce, 22, 0);
    assert_eq!(&pce.ram()[0x302..0x304], &[5, 3], "ADPCM end IRQ");
    assert!(pce.audio().iter().all(|&sample| sample == 0));
    let backup = pce.save_data().unwrap().to_vec();
    assert_eq!(backup.len(), 2048);
    assert_eq!(pce.load_save_data(&backup[1..]), Err(Error::SaveSize));
    pce.reset();
    assert_eq!(pce.save_data().unwrap(), backup);
    run(&mut pce, 6, 0);
    assert_eq!(pce.save_data().unwrap()[0], 2);
    let mut fresh = Pce::new_cd(&image).unwrap();
    fresh.load_save_data(&backup).unwrap();
    run(&mut fresh, 6, 0);
    assert!(fresh.save_state() == pce.save_state());
}

#[test]
fn resume_during_boot_dma_and_playback_replays_each_frame() {
    let image = diagnostic();
    let mut pce = Pce::new_cd(&image).unwrap();
    let mut resumed = Pce::new_cd(&image).unwrap();
    for frame in 0..30 {
        if matches!(frame, 0..=4 | 12 | 24) {
            let state = pce.save_state();
            assert_eq!(&state[..6], b"SOLCD\x01");
            resumed.load_state(&state).unwrap();
            assert!(resumed.save_state() == state);
        }
        let buttons = if frame % 3 == 0 { RUN } else { 0 };
        run(&mut pce, 1, buttons);
        run(&mut resumed, 1, buttons);
        assert!(pce.frame() == resumed.frame(), "picture diverged on frame {frame}");
        assert!(pce.audio() == resumed.audio(), "audio diverged on frame {frame}");
        assert!(pce.save_state() == resumed.save_state(), "state diverged on frame {frame}");
    }
}

#[test]
fn boot_in_work_ram_and_read_into_banks_and_vram() {
    let mut image = track(8);
    image[SECTOR..SECTOR + 8].copy_from_slice(&[0, 0, 1, 1, 0, 0x38, 0x80, 0x38]);
    let mut code = vec![];
    for (n, v) in [(0xf8, 0), (0xfa, 0), (0xfb, 0x23)] {
        code.extend([0xa9, v, 0x85, n]);
    }
    code.extend([0x20, 0x21, 0xe0]); // CD_DINFO into $2300
    for (mode, count, lba, lo, hi) in [(3, 5, 3, 0x68, 0), (0xff, 1, 6, 0, 0x21)] {
        for (n, v) in [(0xf8, count), (0xfa, lo), (0xfb, hi), (0xfc, 0), (0xfd, 0), (0xfe, lba), (0xff, mode)] {
            code.extend([0xa9, v, 0x85, n]);
        }
        code.extend([0x20, 9, 0xe0, 0xd0, 0xfe]); // CD_READ
    }
    code.extend([0x43, 8, 0x8d, 4, 0x23]); // restored MPR3
    code.extend([0xa9, 0x68, 0x53, 4, 0xa9, 0x69, 0x53, 8]);
    copy(&mut code, 0x4000, 0x2305);
    copy(&mut code, 0x5fff, 0x2306);
    copy(&mut code, 0x6000, 0x2307);
    copy(&mut code, 0x67ff, 0x2308);
    code.extend([0x80, 0xfe]);
    image[SECTOR + 128..SECTOR + 128 + code.len()].copy_from_slice(&code);
    for i in 3..8 {
        image[i * SECTOR..(i + 1) * SECTOR].fill(i as u8);
    }
    image[6 * SECTOR + 1] = 0x5a;
    let mut pce = Pce::new_cd(&image).unwrap();
    run(&mut pce, 10, 0);
    assert_eq!(&pce.ram()[0x300..0x309], &[1, 1, 0, 0, 0x81, 3, 6, 7, 7], "{}", pce.debug());
    assert_eq!(pce.vram()[0x2100], 0x5a06);
    assert_eq!(pce.vram()[0x24ff], 0x0606);
    assert_eq!(pce.vram()[0x2500], 0);
}

#[test]
fn reject_invalid_headers_mappings_and_foreign_snapshots() {
    let mut image = diagnostic();
    for n in [0, 1, 2047, 2048, 4096, image.len() - 1] {
        assert!(Pce::new_cd(&image[..n]).is_err());
    }
    for (offset, bad) in [(0, 1), (2, 4), (3, 0), (3, 255), (5, 0x20), (5, 0xdf), (7, 0x48), (8, 0xff), (32, 0)] {
        let mut invalid = image.clone();
        invalid[SECTOR + offset] = bad;
        assert!(Pce::new_cd(&invalid).is_err(), "accepted invalid header byte {offset}");
    }
    let mut pce = Pce::new_cd(&image).unwrap();
    run(&mut pce, 1, 0);
    let good = pce.save_state();
    image[3 * SECTOR + 10] ^= 0x55;
    assert_eq!(pce.load_state(&Pce::new_cd(&image).unwrap().save_state()), Err(Error::OtherGame));
    assert_eq!(pce.load_state(&Pce::new(&image).unwrap().save_state()), Err(Error::BadState));
    assert_eq!(pce.load_state(&good[..good.len() - 1]), Err(Error::BadState));
    assert!(pce.save_state() == good);
}
