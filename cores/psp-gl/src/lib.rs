//! The PSP's GE drawn on a GPU through OpenGL ES (docs/psp.md, the GPU path).
//!
//! `renderer` implements the reference path for clear operations and sprites.
//! `fast` handles asynchronous triangle and sprite batches on GPU-owned 16-bit surfaces.
//! `examples/gl-probe.rs` measures what a board's GPU costs for such a renderer
//! (the version, the fill rate, the price of a draw call, texture upload and framebuffer
//! readback), and `context` opens the board's OpenGL ES context for both.

pub use sol_egl as context;
pub mod fast;
pub mod renderer;

pub use renderer::GlRenderer;
