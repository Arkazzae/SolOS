//! The disc side: IP.BIN and the ISO 9660 volume, on a small made-up image and on the real Crazy Taxi discs.

mod support;

use dreamcast::disc::{Disc, IpBin, SECTOR, Track};
use dreamcast::iso9660::Volume;

/// A tiny disc: IP.BIN, a volume descriptor, a root directory with one file in a sub-directory.
struct Made(Vec<u8>);

const START: u32 = 100;

/// A directory record at `dir`, which moves past it.
fn record(d: &mut [u8], dir: &mut usize, name: &[u8], lba: u32, size: u32, flags: u8) {
    let at = *dir;
    let len = (33 + name.len() + 1) & !1;
    d[at] = len as u8;
    d[at + 2..at + 6].copy_from_slice(&lba.to_le_bytes());
    d[at + 10..at + 14].copy_from_slice(&size.to_le_bytes());
    d[at + 25] = flags;
    d[at + 32] = name.len() as u8;
    d[at + 33..at + 33 + name.len()].copy_from_slice(name);
    *dir += len;
}

impl Made {
    fn new() -> Made {
        let mut d = vec![0u8; 40 * SECTOR];
        let at = |lba: u32| (lba - START) as usize * SECTOR;
        // IP.BIN
        let ip = at(START);
        d[ip..ip + 16].copy_from_slice(b"SEGA SEGAKATANA ");
        d[ip + 0x30..ip + 0x33].copy_from_slice(b"JUE");
        d[ip + 0x60..ip + 0x6C].copy_from_slice(b"1ST_READ.BIN");
        d[ip + 0x80..ip + 0x88].copy_from_slice(b"MADE UP ");
        // The volume descriptor at sector 16: root directory at START + 20, 2048 bytes.
        let pvd = at(START + 16);
        d[pvd] = 1;
        d[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
        d[pvd + 40..pvd + 44].copy_from_slice(b"MADE");
        let root = pvd + 156;
        d[root] = 34;
        d[root + 2..root + 6].copy_from_slice(&(START + 20).to_le_bytes());
        d[root + 10..root + 14].copy_from_slice(&2048u32.to_le_bytes());
        d[root + 25] = 2;
        let end = at(START + 17);
        d[end] = 255;
        d[end + 1..end + 6].copy_from_slice(b"CD001");
        // Root: "." ".." "SUB" (a directory at +21) and "1ST_READ.BIN;1" (a file of 5 bytes at +22).
        let mut dir = at(START + 20);
        record(&mut d, &mut dir, &[0], START + 20, 2048, 2);
        record(&mut d, &mut dir, &[1], START + 20, 2048, 2);
        record(&mut d, &mut dir, b"SUB", START + 21, 2048, 2);
        record(&mut d, &mut dir, b"1ST_READ.BIN;1", START + 22, 5, 0);
        // SUB holds "DEEP.TXT;1" at +23.
        let mut dir = at(START + 21);
        record(&mut d, &mut dir, &[0], START + 21, 2048, 2);
        record(&mut d, &mut dir, &[1], START + 20, 2048, 2);
        record(&mut d, &mut dir, b"DEEP.TXT;1", START + 23, 3, 0);
        let file = at(START + 22);
        d[file..file + 5].copy_from_slice(b"hello");
        let file = at(START + 23);
        d[file..file + 3].copy_from_slice(b"abc");
        Made(d)
    }
}

impl Disc for Made {
    fn read_data(&mut self, lba: u32, out: &mut [u8; SECTOR]) -> bool {
        let Some(at) = lba.checked_sub(START).map(|n| n as usize * SECTOR) else { return false };
        match self.0.get(at..at + SECTOR) {
            Some(s) => {
                out.copy_from_slice(s);
                true
            }
            None => false,
        }
    }

    fn boot_lba(&self) -> u32 {
        START
    }

    fn tracks(&self) -> Vec<Track> {
        vec![Track { start: START, audio: false }]
    }

    fn end(&self) -> u32 {
        START + 40
    }
}

#[test]
fn ip_bin_names_the_disc_and_its_boot_file() {
    let mut disc = Made::new();
    let mut sector = [0u8; SECTOR];
    assert!(disc.read_data(START, &mut sector));
    let ip = IpBin::parse(&sector).unwrap();
    assert_eq!((ip.areas.as_str(), ip.boot_file.as_str(), ip.title.as_str()), ("JUE", "1ST_READ.BIN", "MADE UP"));
    sector[0] = b'X';
    assert_eq!(IpBin::parse(&sector), None);
}

#[test]
fn a_volume_lists_and_reads_files_by_path() {
    let mut disc = Made::new();
    let volume = Volume::open(&mut disc, START).unwrap();
    assert_eq!(volume.label, "MADE");
    let names: Vec<_> = volume.list(&mut disc, volume.root()).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["SUB", "1ST_READ.BIN"]);
    let boot = volume.find(&mut disc, "1st_read.bin").unwrap();
    assert_eq!(volume.read(&mut disc, boot).unwrap(), b"hello");
    let deep = volume.find(&mut disc, "/sub/deep.txt").unwrap();
    assert_eq!(volume.read(&mut disc, deep).unwrap(), b"abc");
    assert_eq!(volume.find(&mut disc, "SUB/NOPE"), None);
    assert_eq!(volume.find(&mut disc, "1ST_READ.BIN/X"), None);
}

#[test]
fn no_volume_without_a_descriptor() {
    let mut disc = Made::new();
    let pvd = 16 * SECTOR;
    disc.0[pvd + 1] = b'X';
    assert!(Volume::open(&mut disc, START).is_none());
}

#[test]
fn the_crazy_taxi_discs_boot_a_file_of_sh4_code() {
    for (name, title, product) in [("crazy-taxi.chd", "CRAZY TAXI", "MK-51035"), ("crazy-taxi-2.chd", "CRAZY TAXI 2", "MK-51136")] {
        let Some(mut disc) = support::disc(name) else {
            eprintln!("{name} not found (SOL_DC_DISCS): skipped");
            continue;
        };
        let start = disc.boot_lba();
        assert_eq!(start, 45000);
        let mut sector = [0u8; SECTOR];
        assert!(disc.read_data(start, &mut sector));
        let ip = IpBin::parse(&sector).unwrap();
        assert_eq!((ip.title.as_str(), ip.product.as_str(), ip.boot_file.as_str()), (title, product, "1ST_READ.BIN"));
        let volume = Volume::open(&mut disc, start).unwrap();
        assert_eq!(volume.root().lba, 45020);
        let boot = volume.find(&mut disc, &ip.boot_file).unwrap();
        let code = volume.read(&mut disc, boot).unwrap();
        assert_eq!(code.len() as u32, boot.size);
        // Retail boot files are not scrambled: the first halfwords are SH-4 instructions (little-endian),
        // and the file is far from noise.
        let first = u16::from_le_bytes([code[0], code[1]]);
        assert!(first == 0x0009 || first >> 12 == 0xD, "first instruction {first:#06x}");
    }
}
