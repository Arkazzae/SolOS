#[path = "../examples/support/disc.rs"]
mod disc;

use disc::Disc;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new(data: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sol-gamecube-disc-{}-{}.iso",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, data).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn word(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn disc_image() -> Vec<u8> {
    let mut data = vec![0; 0x10000];
    data[..6].copy_from_slice(b"GTEST1");
    data[7] = 2;
    word(&mut data, 0x1c, 0xc233_9f3d);
    data[0x20..0x2c].copy_from_slice(b"Test fixture");
    word(&mut data, 0x420, 0x3000);
    word(&mut data, 0x424, 0x4000);
    word(&mut data, 0x428, 0x20);
    word(&mut data, 0x42c, 0x20);
    word(&mut data, 0x3000, 0x100);
    word(&mut data, 0x3048, 0x8000_3100);
    word(&mut data, 0x3090, 8);
    word(&mut data, 0x30e0, 0x8000_3100);
    word(&mut data, 0x3100, 0x3860_002a);
    word(&mut data, 0x3104, 0x4800_0000);
    // Root + one file + "foo\0" string table.
    word(&mut data, 0x4000, 0x0100_0000);
    word(&mut data, 0x4008, 2);
    word(&mut data, 0x4010, 0x5000);
    word(&mut data, 0x4014, 4);
    data[0x4018..0x401c].copy_from_slice(b"foo\0");
    data[0x5000..0x5004].copy_from_slice(&[10, 20, 30, 40]);
    data
}

#[test]
fn reads_iso_metadata_boot_dol_and_fst() {
    let fixture = Fixture::new(&disc_image());
    let mut disc = Disc::open(&fixture.0).unwrap();
    assert_eq!(disc.info().id, "GTEST1");
    assert_eq!(disc.info().title, "Test fixture");
    assert_eq!(disc.info().revision, 2);
    assert_eq!(disc.info().size, 0x10000);
    let boot = disc.load_boot().unwrap();
    assert_eq!(boot.header.len(), disc::BOOT_HEADER_SIZE);
    assert_eq!(boot.dol.len(), 0x108);
    assert_eq!(&boot.dol[0x100..0x108], &[0x38, 0x60, 0, 42, 0x48, 0, 0, 0]);
    assert_eq!(boot.fst.len(), 0x20);
    assert_eq!(&boot.fst[0x18..0x1c], b"foo\0");
    let mut file = [0; 4];
    disc.read_at(0x5000, &mut file).unwrap();
    assert_eq!(file, [10, 20, 30, 40]);
    assert_eq!(fs::read(&fixture.0).unwrap(), disc_image());
}

#[test]
fn random_reads_check_bounds_and_overflow() {
    let fixture = Fixture::new(&disc_image());
    let mut disc = Disc::open(&fixture.0).unwrap();
    assert!(disc.read_at(0xffff, &mut [0; 2]).is_err());
    assert!(disc.read_at(u64::MAX, &mut [0; 2]).is_err());
    disc.read_at(0x10000, &mut []).unwrap();
    let mut header = [0; 6];
    disc.read_at(0, &mut header).unwrap();
    assert_eq!(&header, b"GTEST1");
}

#[test]
fn rejects_wrong_magic_truncated_disc_and_out_of_bounds_metadata() {
    let mut data = disc_image();
    word(&mut data, 0x1c, 0);
    assert!(Disc::open(&Fixture::new(&data).0).is_err());
    assert!(Disc::open(&Fixture::new(&data[..0x100]).0).is_err());
    let mut data = disc_image();
    word(&mut data, 0x424, 0xffff);
    assert!(Disc::open(&Fixture::new(&data).0).is_err());
    let mut data = disc_image();
    word(&mut data, 0x420, 0x2000);
    assert!(Disc::open(&Fixture::new(&data).0).is_err());
    let mut data = disc_image();
    word(&mut data, 0x428, 0x1000_0000);
    assert!(Disc::open(&Fixture::new(&data).0).is_err());
}

#[test]
fn rejects_dol_range_overflow_without_allocating_it() {
    let mut data = disc_image();
    word(&mut data, 0x3000, 0xffff_fffc);
    let fixture = Fixture::new(&data);
    let mut disc = Disc::open(&fixture.0).unwrap();
    assert!(
        disc.load_boot()
            .unwrap_err()
            .to_string()
            .contains("overflows")
    );
}

#[test]
fn rejects_invalid_fst_root_name_directory_and_file_range() {
    for bad in 0..4 {
        let mut data = disc_image();
        match bad {
            0 => word(&mut data, 0x4008, 0),
            1 => word(&mut data, 0x400c, 0x00ff_ffff),
            2 => {
                word(&mut data, 0x400c, 0x0100_0000);
                word(&mut data, 0x4010, 0);
                word(&mut data, 0x4014, 3);
            }
            _ => word(&mut data, 0x4010, 0xffff_fffc),
        }
        let fixture = Fixture::new(&data);
        let mut disc = Disc::open(&fixture.0).unwrap();
        assert!(disc.load_boot().is_err(), "malformation {bad}");
    }
}

#[test]
#[ignore = "requires GAMECUBE_DISC pointing to an existing read-only ISO/GCM/RVZ"]
fn inspect_real_disc() {
    let path = std::env::var_os("GAMECUBE_DISC").expect("set GAMECUBE_DISC");
    let mut disc = Disc::open(path).unwrap();
    let boot = disc.load_boot().unwrap();
    let mut machine = gamecube::GameCube::from_dol(&boot.dol).unwrap();
    println!("{:#?}", disc.info());
    println!(
        "dol_bytes={} fst_bytes={} entry={:#010x}",
        boot.dol.len(),
        boot.fst.len(),
        machine.cpu().pc
    );
    assert!(!disc.info().title.is_empty());
    let report = machine.run(1_000_000);
    println!(
        "Ran 1,000,000 instructions: executed={} stop={:?} PC={:#010x}",
        report.executed, report.stop, machine.cpu().pc
    );
}
