#[path = "../examples/support/demo.rs"]
mod demo;

use gamecube::{GameCube, RAM_SIZE};

fn disc_header() -> Vec<u8> {
    let mut header = vec![0; 0x2440];
    header[..6].copy_from_slice(b"GTEE01");
    header[0x1c..0x20].copy_from_slice(&0xc233_9f3du32.to_be_bytes());
    header[0x428..0x42c].copy_from_slice(&12u32.to_be_bytes());
    header[0x42c..0x430].copy_from_slice(&32u32.to_be_bytes());
    header[0x440..].fill(0x5a);
    header
}

#[test]
fn disc_boot_preserves_identity_and_loads_fst_bi2_and_clock_values() {
    let fst = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    let mut gc = GameCube::from_disc_parts(&demo::dol(), &disc_header(), &fst).unwrap();
    assert_eq!(gc.cpu().pc, demo::ENTRY);
    assert_eq!(gc.cpu().msr, 0x2032);
    assert_eq!(gc.memory().read_bytes(0, 6).unwrap(), b"GTEE01");
    assert_eq!(gc.memory().read_u32(0x28).unwrap(), RAM_SIZE as u32);
    assert_eq!(gc.memory().read_u32(0xf8).unwrap(), 162_000_000);
    assert_eq!(gc.memory().read_u32(0xfc).unwrap(), 486_000_000);
    // The FST is at 0x38 with its maximum size at 0x3c, and the arena ends
    // where it starts.
    let address = gc.memory().read_u32(0x38).unwrap();
    assert_eq!(gc.memory().read_bytes(address, fst.len()).unwrap(), &fst);
    assert_eq!(gc.memory().read_u32(0x3c).unwrap(), 32);
    assert_eq!(gc.memory().read_u32(0x34).unwrap(), address);
    let bi2 = gc.memory().read_u32(0xf4).unwrap();
    assert_eq!(
        gc.memory().read_bytes(bi2, 0x2000).unwrap(),
        &[0x5a; 0x2000]
    );
    assert_eq!(gc.run(demo::STEPS).executed, 42);
    assert_eq!(gc.memory().read_u32(demo::RESULT).unwrap(), 55);
}

#[test]
fn invalid_disc_boot_inputs_are_rejected() {
    let mut header = disc_header();
    assert!(GameCube::from_disc_parts(&demo::dol(), &header, &[0; 11]).is_err());
    header[0x1c] = 0;
    assert!(GameCube::from_disc_parts(&demo::dol(), &header, &[0; 12]).is_err());
}

#[test]
fn disc_boot_runs_the_apploader_it_carries() {
    // A disc with an apploader whose entry hands out init (0x40), main (0x80)
    // and close (0x48); main asks for one read of 8 bytes from disc 0x3000 to
    // 0x80004000 and then for none, and close returns the entry 0x80003100.
    let mut disc = disc_header();
    disc.resize(0x4000, 0);
    let words = |disc: &mut Vec<u8>, at: usize, words: &[u32]| {
        for (i, word) in words.iter().enumerate() {
            disc[at + i * 4..at + i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
    };
    words(&mut disc, 0x2450, &[0x8120_0000, 0x100, 0]);
    let code = 0x2460;
    words(&mut disc, code, &[
        0x3cc0_8120, // lis r6,0x8120
        0x60c7_0040, // ori r7,r6,0x40
        0x90e3_0000, // stw r7,0(r3)
        0x60c7_0080, // ori r7,r6,0x80
        0x90e4_0000, // stw r7,0(r4)
        0x60c7_0048, // ori r7,r6,0x48
        0x90e5_0000, // stw r7,0(r5)
        0x4e80_0020, // blr
    ]);
    words(&mut disc, code + 0x40, &[0x4e80_0020]); // init: blr
    words(&mut disc, code + 0x48, &[0x3c60_8000, 0x6063_3100, 0x4e80_0020]); // close
    words(&mut disc, code + 0x80, &[
        0x8106_00f0, // lwz r8,0xf0(r6): a counter in the apploader's memory
        0x2c08_0000, // cmpwi r8,0
        0x4082_0030, // bne 0xb8
        0x3900_0001, // li r8,1
        0x9106_00f0, // stw r8,0xf0(r6)
        0x3d00_8000, // lis r8,0x8000
        0x6108_4000, // ori r8,r8,0x4000
        0x9103_0000, // stw r8,0(r3): address
        0x3900_0008, // li r8,8
        0x9104_0000, // stw r8,0(r4): length
        0x3900_3000, // li r8,0x3000
        0x9105_0000, // stw r8,0(r5): disc offset
        0x3860_0001, // li r3,1
        0x4e80_0020, // blr
        0x3860_0000, // 0xb8: li r3,0
        0x4e80_0020, // blr
    ]);
    disc[0x3000..0x3008].copy_from_slice(b"loadedok");
    let gc = GameCube::boot_disc(&mut |offset, out| {
        let start = offset as usize;
        out.copy_from_slice(disc.get(start..start + out.len()).ok_or(())?);
        Ok(())
    })
    .unwrap();
    assert_eq!(gc.cpu().pc, 0x8000_3100);
    assert_eq!(gc.memory().read_bytes(0x8000_4000, 8).unwrap(), b"loadedok");
    assert_eq!(gc.memory().read_bytes(0, 6).unwrap(), b"GTEE01");
    assert_eq!(gc.memory().read_u32(0x8000_0020).unwrap(), 0x0d15_ea5e);
}
