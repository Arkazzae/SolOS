//! Discs for the tests: the Crazy Taxi CHDs from SOL_DC_DISCS or ~/dc-roms, and the `Disc` the `disc` crate gives them.

use disc::ChdDisc;
use std::path::PathBuf;

#[path = "../../chd.rs"]
mod chd;
use chd::Chd;

pub fn disc(name: &str) -> Option<Chd> {
    let dir = match std::env::var_os("SOL_DC_DISCS") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME")?).join("dc-roms"),
    };
    let path = dir.join(name);
    path.is_file().then(|| Chd(Box::new(ChdDisc::open(path).unwrap())))
}
