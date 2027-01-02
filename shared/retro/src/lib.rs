//! A frame-driven machine shared between solhost and solweb. The caller
//! owns the files. A core must return from a frame even for a stalled guest.

/// Active-high buttons, in standard gamepad order. The console converts
/// from its own action bits before passing them to a machine.
pub mod pad {
    pub const SOUTH: u32 = 1 << 0;
    pub const EAST: u32 = 1 << 1;
    pub const WEST: u32 = 1 << 2;
    pub const NORTH: u32 = 1 << 3;
    pub const L1: u32 = 1 << 4;
    pub const R1: u32 = 1 << 5;
    pub const L2: u32 = 1 << 6;
    pub const R2: u32 = 1 << 7;
    pub const SELECT: u32 = 1 << 8;
    pub const START: u32 = 1 << 9;
    pub const L3: u32 = 1 << 10;
    pub const R3: u32 = 1 << 11;
    pub const UP: u32 = 1 << 12;
    pub const DOWN: u32 = 1 << 13;
    pub const LEFT: u32 = 1 << 14;
    pub const RIGHT: u32 = 1 << 15;
}

pub trait Machine {
    /// Actual dimensions of the last picture in pixels.
    fn size(&self) -> (usize, usize);
    fn pixel_aspect(&self) -> f64 { 1.0 }
    fn frame_hz(&self) -> f64 { 60.0 }
    fn run_frame(&mut self, pads: [u32; 4]);
    /// Row-major RGB565 with no padding.
    fn pixels(&self) -> &[u16];
    /// Stereo signed 16-bit interleaved audio at 48 kHz, for this frame.
    fn audio(&self) -> &[i16];
    /// The reason the guest stopped, if any.
    fn fault(&self) -> Option<String> { None }
    fn save_state(&self) -> Vec<u8>;
    /// Reject mismatched games and malformed states without replacing the machine.
    fn load_state(&mut self, data: &[u8]) -> Result<(), String>;
    fn sram(&self) -> Option<Vec<u8>> { None }
    fn load_sram(&mut self, _data: &[u8]) -> Result<(), String> {
        Err("this machine has no battery save".into())
    }
    /// Coordinates relative to the touch panel. Treat out-of-bounds points as a release.
    fn stylus(&mut self, _at: Option<(u16, u16)>) {}
}
