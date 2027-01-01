//! Sega Saturn: a native Rust core with no host I/O, like the other emulators here. A host supplies the
//! disc and the pads and takes frames, sound and saves; the BIOS is Rust code in the core.
//!
//! The processors are [`sh2`], the Hitachi SH-2 interpreter, with [`sh7604`], the modules on its chip, and
//! [`machine`], the bus that joins both processors to the memories and the SCU, VDP1, VDP2, SCSP, SMPC and CD block.
pub mod bios;
pub mod bup;
pub mod cdblock;
pub mod disc;
pub mod machine;
pub mod scu;
pub mod scudsp;
pub mod scsp;
pub mod scspdsp;
pub mod sh2;
pub mod sound;
pub mod sh7604;
pub mod smpc;
pub mod vdp1;
pub mod vdp1_draw;
pub mod vdp2;
pub mod vdp2_render;

pub use machine::Saturn;
pub use sh2::{Bus, Sh2};
