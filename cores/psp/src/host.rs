//! The host's side of running a game, shared by `run-psp` and the console's game host: reading an ISO
//! image, the game's file system (the disc read-only and a Memory Stick directory) and the console's
//! private key file. Unlike the rest of the crate these do file I/O; the emulation reaches them only
//! through the `io::FileSystem` and `console_crypto::Host` traits. `dialogs` answers and draws the system
//! dialogs a game opens.

#[path = "host/console_crypto_host.rs"]
pub mod console_crypto_host;
#[path = "host/dialogs.rs"]
pub mod dialogs;
#[path = "host/disc_fs.rs"]
pub mod disc_fs;
#[path = "host/iso.rs"]
pub mod iso;
#[path = "host/storage_fs.rs"]
pub mod storage_fs;
#[path = "host/player.rs"]
pub mod player;

#[path = "host/memory_stick.rs"]
pub mod memory_stick;
