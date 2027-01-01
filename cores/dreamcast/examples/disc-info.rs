//! Lists what the core reads from a GD-ROM CHD: IP.BIN's fields, the root directory, the boot file's first bytes.
//!
//!     cargo run --release -p dreamcast --example disc-info -- game.chd

use disc::ChdDisc;
use dreamcast::disc::{Disc, IpBin, SECTOR};
use dreamcast::iso9660::Volume;

#[path = "../chd.rs"]
mod chd;
use chd::Chd;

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
        println!("boot file {} bytes; first 64: {:02x?}", data.len(), &data[..64]);
        let printable = data.iter().filter(|&&b| (32..127).contains(&b)).count();
        println!("printable bytes {:.1}%", printable as f64 * 100.0 / data.len() as f64);
    }
}
