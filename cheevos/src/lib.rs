//! RetroAchievements for Sol OS (docs/cheevos.md), in Rust after rcheevos
//! (github.com/RetroAchievements/rcheevos, MIT, at 0aea57b), which RetroAchievements' emulators use:
//!
//! - `hash`: a game's hash as RetroAchievements knows its dump; `disc`, a PlayStation disc's, through
//!   its ISO 9660 file system;
//! - `runtime`: a set's achievements, judged over the emulated memory after each frame;
//! - `consoles`: each console's memory as RetroAchievements addresses it;
//! - `api`: the Connect API's requests and answers, which the network side sends and keeps;
//! - `queue`: the unlocks waiting to be sent, which the game host adds to and the account's owner sends.

pub mod api;
pub mod consoles;
pub mod disc;
pub mod hash;
pub mod json;
pub mod md5;
pub mod queue;
pub mod runtime;
