#[allow(dead_code)]
mod common;
#[path = "../msu_files.rs"]
mod msu_files;

use snes::{Error, Snes};
use std::fs;

#[test]
fn msu_files_stream_to_dma_and_mix_audio_across_resume() {
    let dir = std::env::temp_dir().join(format!("sol-snes-msu-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let game = dir.join("Test.Name.zip");
    let file = dir.join("Test.Name.msu");
    let track = dir.join("Test.Name-4660.pcm");
    assert!(msu_files::open(&game).unwrap().is_none());
    fs::write(&file, []).unwrap();
    assert!(msu_files::open(&game).unwrap().is_some());
    let bytes = (0..16500).map(|i| (i * 13 + 19) as u8).collect::<Vec<_>>();
    fs::write(&file, &bytes).unwrap();

    let mut p = common::Program::new();
    p.write(0x2000, 2);
    p.write(0x2003, 0);
    p.write(0x2004, 0x34);
    p.write(0x2005, 0x12);
    p.write(0x2006, 255);
    p.write(0x2007, 3);
    for reg in 0x2181..=0x2183 {
        p.write(reg, 0);
    }
    p.dma(8, 0x80, 0x2001, 16388);
    p.0.push(0xdb);
    let rom = common::rom(&p.0);
    let machine = || {
        let mut snes = Snes::new(&rom).unwrap();
        snes.set_ppu_threads(0);
        snes.set_msu1(msu_files::open(&game).unwrap());
        snes
    };
    let mut m = machine();
    let id = (0x802002..=0x802007).map(|a| m.peek(a)).collect::<Vec<_>>();
    assert_eq!(id, b"S-MSU1");
    assert_eq!(m.peek(0xbf2001), bytes[0]);
    assert_eq!(m.peek(0x2001), bytes[0]);

    // The host opens the PCM file only on selection. A short ramp of test
    // values gives a different result if the audio cursor loses one sample.
    let mut pcm = b"MSU1".to_vec();
    pcm.extend(47u32.to_le_bytes());
    for i in 1..=4225i16 {
        pcm.extend(i.to_le_bytes());
        pcm.extend((-i).to_le_bytes());
    }
    fs::write(&track, pcm).unwrap();

    for _ in 0..4000 {
        m.step();
    }
    assert_eq!(m.peek(0x2000), 0x32);
    let mut copy = machine();
    copy.load_state(&m.save_state()).unwrap();
    for _ in 0..8 {
        m.run_frame([0; 2]);
        copy.run_frame([0; 2]);
        assert_eq!(m.audio(), copy.audio());
        assert!(m.audio().chunks_exact(2).any(|p| p[0] > 0 && p[1] == -p[0]));
        assert!(m.save_state() == copy.save_state());
        copy = machine();
        copy.load_state(&m.save_state()).unwrap();
    }
    assert!(m.stopped());
    assert_eq!(m.peek(0x3f2001), bytes[16390]);
    let wram = (0..16388).map(|i| m.peek(0x7e0000 + i)).collect::<Vec<_>>();
    assert_eq!(wram, &bytes[2..16390]);

    fs::remove_file(&track).unwrap();
    let mut fresh = machine();
    let before = fresh.save_state();
    assert_eq!(fresh.load_state(&m.save_state()), Err(Error::BadState));
    assert!(fresh.save_state() == before);
    fresh.set_msu1(None);
    assert_eq!(fresh.load_state(&m.save_state()), Err(Error::BadState));
    m.load_state(&fresh.save_state()).unwrap();
    assert_eq!(m.peek(0x2000), 2);
    assert_eq!(m.peek(0x2001), bytes[0]);
    fs::remove_dir_all(dir).unwrap();
}
