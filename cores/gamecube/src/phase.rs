//! Where the machine's thread is, for a sampling profiler (`run-gamecube --profile`): each
//! change is a relaxed store, which costs next to nothing. One process-wide value: with several
//! machines running it mixes them.

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, Ordering};

pub const HOST: u8 = 0;
pub const INTERPRETER: u8 = 1;
pub const NATIVE: u8 = 2;
pub const DEVICES: u8 = 3;
pub const DSP: u8 = 4;
pub const GX: u8 = 5;
pub const FILL: u8 = 6;
pub const INPUTS: u8 = 7;
pub const TEXTURE: u8 = 8;
pub const TEV: u8 = 9;
pub const PIXEL: u8 = 10;
pub const NAMES: [&str; 11] = ["host", "interpreter", "native blocks", "devices", "DSP", "GX commands", "GX fill (coverage, setup)", "inputs", "texture", "tev", "pixel"];

pub static PHASE: AtomicU8 = AtomicU8::new(HOST);

thread_local! {
    /// Set on a thread that is not the machine's (the GX thread): its work is not the machine's phase.
    static MUTED: Cell<bool> = const { Cell::new(false) };
}

/// This thread's phases are not the machine's from now on.
pub(crate) fn mute_this_thread() {
    MUTED.with(|muted| muted.set(true));
}

/// The phase until the guard goes, the one before after.
pub(crate) struct Guard(u8);

pub(crate) fn enter(phase: u8) -> Guard {
    if MUTED.with(Cell::get) {
        return Guard(u8::MAX);
    }
    let before = PHASE.load(Ordering::Relaxed);
    PHASE.store(phase, Ordering::Relaxed);
    Guard(before)
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.0 != u8::MAX {
            PHASE.store(self.0, Ordering::Relaxed);
        }
    }
}
