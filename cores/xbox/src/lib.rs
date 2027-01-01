//! Original Xbox diagnostics. The core has no host I/O.
//!
//! XDVDFS/XBE loading, reference IA-32 execution and a partial kernel HLE.
//! Graphics, audio, devices and the ARM recompiler are still being developed.
//! Explicit diagnostics distinguish progress through startup from gameplay.

pub mod aci;
pub mod apu;
pub mod apu_dsp;
pub mod capture;
pub mod contiguous;
pub mod cpu;
pub mod disk;
pub mod dsp56300;
pub mod dispatcher;
pub mod exports;
pub mod fmath;
pub mod fpu;
pub mod image;
pub mod jit;
pub mod kernel;
pub mod kernel_image;
pub mod machine;
pub mod memory;
pub mod notifications;
pub mod nv2a;
pub mod object;
pub mod ohci;
pub mod optical;
mod output;
pub mod pgraph;
pub mod pool;
pub mod ports;
pub mod raster;
pub mod sections;
pub mod settings;
pub mod sse;
pub mod status;
mod snapshot;
pub mod sync;
pub mod timers;
pub mod transcendental;
pub mod vmm;
pub mod vertex;
pub mod xbe;
pub mod xvs;
pub mod vfs;
pub mod xiso;
