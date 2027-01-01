//! Lists what the core reads from a GD-ROM CHD: IP.BIN's fields, the root directory, the boot file's first bytes.
//!
//!     cargo run --release -p dreamcast --example disc-info -- game.chd

use disc::ChdDisc;
use dreamcast::disc::{Disc, IpBin, SECTOR};
use dreamcast::iso9660::Volume;

#[path = "../chd.rs"]
mod chd;
use chd::Chd;

fn boot_summary(data: &[u8]) -> String {
    if data.is_empty() {
        return "boot file 0 bytes".to_owned();
    }
    let prefix = &data[..data.len().min(64)];
    let printable = data.iter().filter(|&&b| (32..127).contains(&b)).count();
    format!(
        "boot file {} bytes; first {}: {prefix:02x?}\nprintable bytes {:.1}%",
        data.len(),
        prefix.len(),
        printable as f64 * 100.0 / data.len() as f64
    )
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: disc-info game.chd");
    let mut disc = Chd(Box::new(ChdDisc::open(path).unwrap()));
    let start = disc.boot_lba();
    let mut sector = [0u8; SECTOR];
    assert!(disc.read_data(start, &mut sector));
    println!("{:#?}", IpBin::parse(&sector));
    let volume = Volume::open(&mut disc, start).expect("no ISO 9660 volume");
    println!("volume {:?}, root {:?}", volume.label, volume.root());
    for (name, entry) in volume.list(&mut disc, volume.root()) {
        println!("  {name:20} lba {:7} size {:9}{}", entry.lba, entry.size, if entry.directory { " dir" } else { "" });
    }
    if let Some(boot) = IpBin::parse(&sector).and_then(|ip| volume.find(&mut disc, &ip.boot_file)) {
        let data = volume.read(&mut disc, boot).unwrap();
        println!("{}", boot_summary(&data));
    }
}

#[test]
fn preview_stops_at_the_end_of_the_boot_file_or_64_bytes() {
    assert_eq!(boot_summary(&[]), "boot file 0 bytes");
    assert_eq!(
        boot_summary(b"DC\x00\xff"),
        "boot file 4 bytes; first 4: [44, 43, 00, ff]\nprintable bytes 50.0%"
    );
    let mut longer = [0; 65];
    longer[64] = b'A';
    let summary = boot_summary(&longer);
    assert!(summary.starts_with("boot file 65 bytes; first 64: "));
    assert_eq!(summary.matches("00").count(), 64);
    assert!(summary.ends_with("printable bytes 1.5%"));
}
