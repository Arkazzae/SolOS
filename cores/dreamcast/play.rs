//! Shared setup for the console host and the desktop player.
use dreamcast::{Dreamcast, maple::Vmu};
use std::path::Path;

#[path = "chd.rs"]
mod chd;

pub fn open(path: &Path) -> Result<Dreamcast, String> {
    let image = disc::ChdDisc::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut dc = machine();
    dc.boot(Box::new(chd::Chd(Box::new(image))))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(dc)
}

pub fn machine() -> Dreamcast {
    let mut dc = Dreamcast::new();
    dc.m.pads[0].connected = true;
    dc.m.vmus[0] = Some(Vmu::formatted());
    dc.m.trace_io = false;
    dc.m.pvr.threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(6));
    dc.jit.enabled = cfg!(target_arch = "aarch64");
    dc.slice = 512;
    dc
}
