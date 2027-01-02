//! Synchronous software GS and per-path streaming GIF decoder. Includes texture
//! sampling, palettes, Gouraud shading, blending, framebuffer/depth tests and
//! swizzled VRAM transfers. Scanout reads a progressive image or the current
//! interlaced field without deinterlacing. Mipmapping and AA
//! return explicit errors when used.
//!
//! Register/layout facts checked against ps2tek, ps2sdk's libgs definitions,
//! and PCSX2's GSRegs/GSTables. The bit permutations and rasterizer below are
//! independently implemented; no third-party emulator code is included.
//! <https://psi-rockin.github.io/ps2tek/>
//! <https://github.com/ps2dev/ps2sdk/blob/master/ee/libgs/include/libgs.h>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/GS/GSTables.cpp>
//! Scanout follows GS User's Manual 5.2.2 and the CSR/DISPFB/DISPLAY/SMODE2
//! descriptions (pages 87, 146-150 and 157).

use std::fmt;

pub const VRAM_SIZE: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GsError {
    InvalidRegister(u32),
    UnsupportedFormat(u8),
    Unsupported(&'static str),
    Invalid(&'static str),
}

impl fmt::Display for GsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRegister(index) => write!(f, "invalid GS register {index:#x}"),
            Self::UnsupportedFormat(psm) => write!(f, "unsupported GS pixel format {psm:#04x}"),
            Self::Unsupported(reason) => write!(f, "unsupported GS operation: {reason}"),
            Self::Invalid(reason) => write!(f, "invalid GS operation: {reason}"),
        }
    }
}

impl std::error::Error for GsError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldParity {
    Even,
    Odd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterlaceMode {
    /// FFMD=0: alternating source lines, selected relative to DISPFB.DBY.
    Field,
    /// FFMD=1: consecutive source lines; fields use the same source rectangle.
    Frame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scanout {
    Progressive,
    Interlaced {
        field: FieldParity,
        read_mode: InterlaceMode,
        /// Source rectangle's unmagnified line span, before field selection.
        /// FIELD uses the full span; FRAME stores half-height source data.
        source_height: u32,
        /// Unmagnified DISPLAY height over both fields. Frame.height is the
        /// number of samples returned for the current field alone.
        display_height: u32,
    },
}

/// Cropped, unmagnified view of a single read circuit. Interlaced output holds
/// only the current field, with no weaving, line duplication or field history.
/// Pixels are RGBA8888 in little-endian byte order, with opaque host alpha.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
    pub scanout: Scanout,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct Vertex {
    x: i32,
    y: i32,
    z: u32,
    colour: u32,
    texture: [f64; 3],
    /// The fog coefficient F (0 is all fog colour, 255 none), from FOG at the moment of the vertex.
    fog: u32,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct Surface {
    base: u32,
    width: u32,
    psm: u8,
}

/// CT32 and Z32/Z24 share the same page layout before the depth XOR.
/// These fields are constant across all pixels of a clipped primitive.
#[derive(Clone, Copy)]
struct DirectTarget {
    frame: Surface,
    mask: u32,
    depth: Surface,
    ztest: u32,
    write_z: bool,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct Transfer {
    source: Surface,
    destination: Surface,
    sx: u32,
    sy: u32,
    dx: u32,
    dy: u32,
    width: u32,
    height: u32,
    cursor: u32,
    direction: u8,
    order: u8,
    bits: u128,
    bit_count: u32,
}

impl Transfer {
    fn total(self) -> u32 {
        self.width * self.height
    }
    fn coordinate(self, source: bool, position: u32) -> (u32, u32) {
        let mut x = position % self.width;
        let mut y = position / self.width;
        if self.direction == 2 {
            if self.order & 2 != 0 {
                x = self.width - 1 - x;
            }
            if self.order & 1 != 0 {
                y = self.height - 1 - y;
            }
        }
        let (left, top) = if source {
            (self.sx, self.sy)
        } else {
            (self.dx, self.dy)
        };
        ((left + x) & 2047, (top + y) & 2047)
    }
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct GifState {
    format: u8,
    registers: u64,
    nreg: u32,
    position: u32,
    remaining: u32,
    q: u32,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Gs {
    #[serde(with = "savestate::snapshot::bytes")]
    vram: Box<[u8]>,
    #[serde(with = "serde_big_array::BigArray")]
    registers: [u64; 128],
    #[serde(with = "serde_big_array::BigArray")]
    hardware: [u64; 272],
    vertices: [Vertex; 3],
    vertex_count: usize,
    transfer: Transfer,
    gif: [GifState; 3],
    #[serde(with = "serde_big_array::BigArray")]
    clut: [u16; 512],
    cbp: [u32; 2],
    draws: u64,
    pub interrupt: bool,
}

impl Default for Gs {
    fn default() -> Self {
        Self::new()
    }
}

fn field(value: u64, shift: u32, bits: u32) -> u32 {
    ((value >> shift) & ((1u64 << bits) - 1)) as u32
}

fn format_bits(psm: u8) -> Result<u32, GsError> {
    match psm {
        0 | 0x30 => Ok(32),
        1 | 0x31 => Ok(24),
        2 | 0xa | 0x32 | 0x3a => Ok(16),
        0x13 | 0x1b => Ok(8),
        0x14 | 0x24 | 0x2c => Ok(4),
        _ => Err(GsError::UnsupportedFormat(psm)),
    }
}

// A GS page occupies 8192 bytes. Its byte offset is the XOR of two permutations
// of the low X and Y bits. Only indexed textures use overlapping bit positions.
// Generate the small one-dimensional tables once, outside the pixel loops.
const fn offsets<const N: usize>(positions: &[u8], indexed_y: bool) -> [u16; N] {
    let mut table = [0; N];
    let mut i = 0;
    while i < N {
        let mut bit = 0;
        while bit < positions.len() {
            table[i] |= (((i >> bit) & 1) as u16) << positions[bit];
            bit += 1;
        }
        if indexed_y {
            table[i] ^= ((((i >> 1) ^ (i >> 2)) & 1) << 5) as u16;
        }
        i += 1;
    }
    table
}

static X32: [u16; 64] = offsets(&[2, 4, 5, 8, 10, 12], false);
static Y32: [u16; 32] = offsets(&[3, 6, 7, 9, 11], false);
static X16: [u16; 64] = offsets(&[2, 4, 5, 1, 9, 11], false);
static Y16: [u16; 64] = offsets(&[3, 6, 7, 8, 10, 12], false);
static X16S: [u16; 64] = offsets(&[2, 4, 5, 1, 9, 12], false);
static Y16S: [u16; 64] = offsets(&[3, 6, 7, 8, 11, 10], false);
static X8: [u16; 128] = offsets(&[2, 4, 5, 1, 8, 10, 12], false);
static Y8: [u16; 64] = offsets(&[3, 0, 6, 7, 9, 11], true);
static X4: [u16; 128] = offsets(&[2, 4, 5, 0, 1, 9, 11], false);
// For PSMT4, Y bit 1 selects the nibble. Put it outside the 13-bit byte
// offset and strip it below.
static Y4: [u16; 128] = offsets(&[3, 13, 6, 7, 8, 10, 12], true);

impl Surface {
    /// Byte address on a validated direct-colour or depth surface.
    #[inline]
    fn address(self, x: u32, y: u32) -> usize {
        let (x, y) = (x & 2047, y & 2047);
        let ix = (x & 63) as usize;
        let (row, offset) = match self.psm & 15 {
            2 => (y / 64, X16[ix] | Y16[(y & 63) as usize]),
            10 => (y / 64, X16S[ix] | Y16S[(y & 63) as usize]),
            _ => (y / 32, X32[ix] | Y32[(y & 31) as usize]),
        };
        let page = row * (self.width / 64) + x / 64;
        // Z formats xor the final block address, including a sub-page base.
        let z = if self.psm & 0x30 == 0x30 { 24 * 256 } else { 0 };
        ((self.base.wrapping_add(page * 8192 + u32::from(offset)) ^ z) as usize) & (VRAM_SIZE - 1)
    }

    #[inline]
    fn index8(self, x: u32, y: u32) -> usize {
        let offset = X8[(x & 127) as usize] ^ Y8[(y & 63) as usize];
        let page = (y / 64) * (self.width / 128) + x / 128;
        self.base.wrapping_add(page * 8192 + u32::from(offset)) as usize & (VRAM_SIZE - 1)
    }

    #[inline]
    fn index4(self, x: u32, y: u32) -> (usize, u32) {
        let ry = Y4[(y & 127) as usize];
        let offset = X4[(x & 127) as usize] ^ (ry & 8191);
        let page = (y / 128) * (self.width / 128) + x / 128;
        let at = self.base.wrapping_add(page * 8192 + u32::from(offset)) as usize;
        (at & (VRAM_SIZE - 1), u32::from(ry >> 13) * 4)
    }

    /// Direct-colour and Z buffers are validated before the first fragment.
    /// Keep the address of the read for the write back to the same pixel.
    #[inline]
    fn read(self, vram: &[u8], at: usize) -> u32 {
        match self.psm & 15 {
            2 | 10 => u32::from(u16::from_le_bytes(vram[at..at + 2].try_into().unwrap())),
            1 => u32::from_le_bytes(vram[at..at + 4].try_into().unwrap()) & 0x00ff_ffff,
            _ => u32::from_le_bytes(vram[at..at + 4].try_into().unwrap()),
        }
    }

    #[inline]
    fn write(self, vram: &mut [u8], at: usize, value: u32) {
        match self.psm & 15 {
            2 | 10 => vram[at..at + 2].copy_from_slice(&(value as u16).to_le_bytes()),
            1 => vram[at..at + 3].copy_from_slice(&value.to_le_bytes()[..3]),
            _ => vram[at..at + 4].copy_from_slice(&value.to_le_bytes()),
        }
    }

    /// Read a display circuit in groups of eight. In every display format
    /// the low three X bits map to byte bits 2, 4 and 5, so an aligned
    /// group stays within one 256-byte block even at the VRAM boundary.
    /// Only the cropped ends need a separate address for each pixel.
    fn scanline(self, vram: &[u8], mut x: u32, y: u32, out: &mut [u32], opaque: bool) {
        let alpha = if opaque { 0xff00_0000 } else { 0 };
        let single = |x| {
            let at = self.address(x, y);
            unpack_colour(self.read(vram, at), self.psm) | alpha
        };
        let prefix = (x.wrapping_neg() & 7) as usize;
        let (head, rest) = out.split_at_mut(prefix.min(out.len()));
        for dst in head {
            *dst = single(x);
            x += 1;
        }
        let (groups, tail) = rest.as_chunks_mut::<8>();
        if self.psm <= 1 {
            // CT24 leaves the high byte in VRAM untouched. It reads as
            // zero when PMODE uses the first circuit's per-pixel alpha.
            let mask = if self.psm == 1 { 0x00ff_ffff } else { u32::MAX };
            let surface = Surface { psm: 0, ..self };
            for dst in groups {
                let at = surface.address(x, y);
                let words = vram[at..at + 56].as_chunks::<4>().0;
                *dst = [0, 1, 4, 5, 8, 9, 12, 13]
                    .map(|i| (u32::from_le_bytes(words[i]) & mask) | alpha);
                x += 8;
            }
        } else {
            for dst in groups {
                let at = self.address(x, y);
                let words = vram[at..at + 54].as_chunks::<2>().0;
                *dst = [0, 2, 8, 10, 16, 18, 24, 26].map(|i| {
                    let raw = u32::from(u16::from_le_bytes(words[i]));
                    unpack_colour(raw, 2) | alpha
                });
                x += 8;
            }
        }
        for dst in tail {
            *dst = single(x);
            x += 1;
        }
    }

    /// CT32, Z32 and Z24 use 8x8 blocks with the same pixel order. Even
    /// overlapping FRAME and ZBUF see writes in the original order at each
    /// location, as aliasing pixels have the same low three X and Y bits.
    fn fill_block(self, vram: &mut [u8], x: u32, y: u32, value: u32) {
        let at = self.address(x, y);
        let pixels = vram[at..at + 256].as_chunks_mut::<4>().0;
        let bytes = value.to_le_bytes();
        if self.psm == 0x31 {
            for p in pixels {
                p[..3].copy_from_slice(&bytes[..3]);
            }
        } else {
            pixels.fill(bytes);
        }
    }
}

/// Byte address in 4 MiB VRAM. Base is measured in bytes and buffer width in
/// pixels. Pixels wrap in the GS's 2048x2048 coordinate domain; VRAM wraps too.
pub fn pixel_address(base: u32, width: u32, psm: u8, x: u32, y: u32) -> Result<usize, GsError> {
    pixel_location(base, width, psm, x, y).map(|(address, _)| address)
}

/// The sub-byte shift is significant for PSMT4/4HL/4HH.
fn pixel_location(base: u32, width: u32, psm: u8, x: u32, y: u32) -> Result<(usize, u32), GsError> {
    let bits = format_bits(psm)?;
    if base & 255 != 0 {
        return Err(GsError::Invalid(
            "VRAM base must be aligned to a 256-byte block",
        ));
    }
    // A width of 0 (BW = 0) is a real register value: rows do not move on by
    // pages, so the page is the column's alone, as the GS computes it.
    if width > 4032 || width & 63 != 0 {
        return Err(GsError::Invalid(
            "buffer width must be a multiple of 64 up to 4032",
        ));
    }
    if bits > 8 || matches!(psm, 0x1b | 0x24 | 0x2c) {
        let at = Surface { base, width, psm }.address(x, y);
        return Ok(if bits > 8 {
            (at, 0)
        } else {
            (at + 3, if psm == 0x2c { 4 } else { 0 })
        });
    }
    let (x, y) = (x & 2047, y & 2047);
    if bits == 8 {
        return Ok((Surface { base, width, psm }.index8(x, y), 0));
    }
    Ok(Surface { base, width, psm }.index4(x, y))
}

fn unpack_colour(raw: u32, psm: u8) -> u32 {
    if psm & 0xf == 2 || psm & 0xf == 0xa {
        ((raw & 31) << 3)
            | (((raw >> 5) & 31) << 11)
            | (((raw >> 10) & 31) << 19)
            | (((raw >> 15) & 1) << 31)
    } else {
        raw
    }
}

fn pack_colour(rgba: u32, psm: u8) -> u32 {
    if psm & 0xf == 2 || psm & 0xf == 0xa {
        ((rgba >> 3) & 31)
            | (((rgba >> 11) & 31) << 5)
            | (((rgba >> 19) & 31) << 10)
            | (((rgba >> 31) & 1) << 15)
    } else {
        rgba
    }
}

fn ceil_fixed(value: i32) -> i32 {
    (value + 15).div_euclid(16)
}

fn edge(a: Vertex, b: Vertex, x: i32, y: i32) -> i64 {
    i64::from(b.x - a.x) * i64::from(y - a.y) - i64::from(b.y - a.y) * i64::from(x - a.x)
}

// A covered sample's barycentric weights are nonnegative and sum to the
// triangle's area. Even with different XYOFFSETs at every vertex, its
// coordinates fit 17 bits and the weighted sum of bytes fits i64.
fn interpolate_colour(colours: [u32; 3], weights: [i64; 3], denominator: i64) -> u32 {
    [0, 8, 16, 24].into_iter().fold(0, |out, shift| {
        let sum = colours
            .into_iter()
            .zip(weights)
            .map(|(c, w)| i64::from((c >> shift) & 255) * w)
            .sum::<i64>();
        out | ((sum / denominator) as u32) << shift
    })
}

/// The high and low pairs of channels are independent when both weights
/// are nonnegative and sum to <= 256. Apply the rounding shift once per
/// pair, including between horizontal and vertical bilinear filters.
#[inline]
fn mix_channels(a: u32, b: u32, weight: u32, shift: u32) -> u32 {
    let pair = |x: u32, y: u32| {
        const MASK: u32 = 0xff00ff;
        (((x & MASK) * ((1 << shift) - weight) + (y & MASK) * weight) >> shift) & MASK
    };
    pair(a, b) | (pair(a >> 8, b >> 8) << 8)
}

#[inline]
fn bilinear(c: [u32; 4], fu: u32, fv: u32) -> u32 {
    let h0 = mix_channels(c[0], c[1], fu, 4);
    let h1 = mix_channels(c[2], c[3], fu, 4);
    mix_channels(h0, h1, fv, 4)
}

/// One or four taps. Keep the format-specific reader inlined so its
/// address calculation can share column and row terms across taps.
#[inline]
fn sample(
    (x, y): (u32, u32),
    neighbours: Option<(u32, u32, u32, u32)>,
    read: impl Fn(u32, u32) -> Result<u32, GsError>,
) -> Result<u32, GsError> {
    let first = read(x, y)?;
    let Some((x1, y1, fu, fv)) = neighbours else {
        return Ok(first);
    };
    Ok(bilinear(
        [first, read(x1, y)?, read(x, y1)?, read(x1, y1)?],
        fu,
        fv,
    ))
}

impl Gs {
    pub fn new() -> Self {
        let mut gs = Self {
            vram: vec![0; VRAM_SIZE].into_boxed_slice(),
            registers: [0; 128],
            hardware: [0; 272],
            vertices: [Vertex::default(); 3],
            vertex_count: 0,
            transfer: Transfer {
                direction: 3,
                ..Transfer::default()
            },
            gif: [GifState::default(); 3],
            clut: [0; 512],
            cbp: [0; 2],
            draws: 0,
            interrupt: false,
        };
        gs.registers[0x1a] = 1;
        gs.registers[1] = 0x3f80_0000_0000_0000;
        gs.registers[0x44] = 0x6273_0415_7362_1504;
        gs.hardware[0x1010 / 16] = 0x7f00;
        gs
    }

    pub fn vram(&self) -> &[u8] {
        &self.vram
    }
    pub fn draws(&self) -> u64 {
        self.draws
    }
    pub fn register(&self, index: u8) -> Option<u64> {
        self.registers.get(usize::from(index)).copied()
    }

    pub fn read_pixel(
        &self,
        base: u32,
        width: u32,
        psm: u8,
        x: u32,
        y: u32,
    ) -> Result<u32, GsError> {
        let (at, shift) = pixel_location(base, width, psm, x, y)?;
        let bits = format_bits(psm)?;
        if bits <= 8 {
            Ok((u32::from(self.vram[at]) >> shift) & ((1 << bits) - 1))
        } else {
            Ok(Surface { base, width, psm }.read(&self.vram, at))
        }
    }

    pub fn write_pixel(
        &mut self,
        base: u32,
        width: u32,
        psm: u8,
        x: u32,
        y: u32,
        value: u32,
    ) -> Result<(), GsError> {
        let (at, shift) = pixel_location(base, width, psm, x, y)?;
        let bits = format_bits(psm)?;
        if bits <= 8 {
            let mask = (((1u32 << bits) - 1) << shift) as u8;
            self.vram[at] = (self.vram[at] & !mask) | (((value << shift) as u8) & mask);
        } else {
            Surface { base, width, psm }.write(&mut self.vram, at, value);
        }
        Ok(())
    }

    fn read_surface(&self, surface: Surface, x: u32, y: u32) -> Result<u32, GsError> {
        self.read_pixel(surface.base, surface.width, surface.psm, x, y)
    }

    fn write_surface(
        &mut self,
        surface: Surface,
        x: u32,
        y: u32,
        value: u32,
    ) -> Result<(), GsError> {
        self.write_pixel(surface.base, surface.width, surface.psm, x, y, value)
    }

    /// Internal GS register writes retain state even if a later drawing kick
    /// requires an unsupported rendering feature.
    pub fn write_register(&mut self, index: u8, value: u64) -> Result<(), GsError> {
        let Some(register) = self.registers.get_mut(usize::from(index)) else {
            return Err(GsError::InvalidRegister(u32::from(index)));
        };
        *register = value;
        match index {
            0 => self.vertex_count = 0,
            4 | 5 | 0xc | 0xd => {
                self.vertex(value, index == 4 || index == 0xc, index == 4 || index == 5)?
            }
            0x53 => self.start_transfer(value as u8 & 3)?,
            0x54 => self.write_hwreg(value)?,
            6 | 7 => {
                let context = usize::from(index - 6);
                if self.registers[0x14 + context] & (1 << 9) != 0 {
                    self.generate_mip_bases(context, value);
                }
                self.load_clut(value)?;
            }
            0x16 | 0x17 => {
                let target = usize::from(index - 0x10);
                let mask = (0x3fu64 << 20) | (!0u64 << 37);
                self.registers[target] = (self.registers[target] & !mask) | (value & mask);
                self.load_clut(self.registers[target])?;
            }
            0x60 | 0x62 => {
                let shift = if index == 0x60 { 0 } else { 32 };
                let old = (self.hardware[0x1080 / 16] >> shift) as u32;
                let mask = (value >> 32) as u32;
                let updated = (old & !mask) | (value as u32 & mask);
                self.hardware[0x1080 / 16] = (self.hardware[0x1080 / 16]
                    & !(u64::from(u32::MAX) << shift))
                    | (u64::from(updated) << shift);
                if index == 0x60 {
                    self.hardware[0x1000 / 16] |= 1;
                    if !(self.hardware[0x1010 / 16] >> 8) & 1 != 0 {
                        self.interrupt = true;
                    }
                }
            }
            0x61 => {
                self.hardware[0x1000 / 16] |= 2;
                if !(self.hardware[0x1010 / 16] >> 8) & 2 != 0 {
                    self.interrupt = true;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// One complete 128-bit GIF FIFO unit. PACKED, REGLIST and IMAGE packets
    /// may span arbitrary host calls; REGLIST's final unused half is discarded.
    pub fn push_gif(&mut self, data: u128) -> Result<(), GsError> {
        self.push_gif_path(3, data)
    }
    pub fn gif_busy(&self, path: usize) -> bool {
        (1..=3).contains(&path) && self.gif[path - 1].remaining != 0
    }
    pub fn gif_image(&self, path: usize) -> bool {
        self.gif_busy(path) && self.gif[path - 1].format >= 2
    }
    /// Paths retain independent packet decoders and PACKED Q latches. Priority
    /// and EOP arbitration belong to the host GIF bus scheduler.
    pub fn push_gif_path(&mut self, path: usize, data: u128) -> Result<(), GsError> {
        if !(1..=3).contains(&path) {
            return Err(GsError::Invalid("GIF path must be 1, 2 or 3"));
        }
        let path = path - 1;
        if self.gif[path].remaining == 0 {
            let loops = (data & 0x7fff) as u32;
            self.gif[path].q = 0x3f80_0000;
            if loops == 0 {
                return Ok(());
            }
            let format = ((data >> 58) & 3) as u8;
            let nreg = match ((data >> 60) & 15) as u32 {
                0 => 16,
                n => n,
            };
            if format == 0 && data & (1 << 46) != 0 {
                self.write_register(0, ((data >> 47) & 0x7ff) as u64)?;
            }
            self.gif[path] = GifState {
                format,
                registers: (data >> 64) as u64,
                nreg,
                position: 0,
                remaining: if format >= 2 { loops } else { loops * nreg },
                q: 0x3f80_0000,
            };
            return Ok(());
        }
        if self.gif[path].format >= 2 {
            self.gif[path].remaining -= 1;
            self.write_hwreg(data as u64)?;
            return self.write_hwreg((data >> 64) as u64);
        }
        let halves = if self.gif[path].format == 1 { 2 } else { 1 };
        for half in 0..halves {
            if self.gif[path].remaining == 0 {
                break;
            }
            let descriptor =
                ((self.gif[path].registers >> (4 * self.gif[path].position)) & 15) as u8;
            self.gif[path].position = (self.gif[path].position + 1) % self.gif[path].nreg;
            self.gif[path].remaining -= 1;
            if self.gif[path].format == 0 {
                self.packed(path, descriptor, data)?;
            } else if descriptor == 14 {
                return Err(GsError::Invalid(
                    "A+D cannot be encoded as a REGLIST doubleword",
                ));
            } else if descriptor != 15 {
                self.write_register(descriptor, (data >> (half * 64)) as u64)?;
            }
        }
        Ok(())
    }

    fn packed(&mut self, path: usize, index: u8, data: u128) -> Result<(), GsError> {
        match index {
            1 => {
                let rgba = (data & 255)
                    | (((data >> 32) & 255) << 8)
                    | (((data >> 64) & 255) << 16)
                    | (((data >> 96) & 255) << 24);
                self.write_register(1, rgba as u64 | (u64::from(self.gif[path].q) << 32))
            }
            2 => {
                self.gif[path].q = (data >> 64) as u32;
                self.write_register(2, data as u64)
            }
            3 => self.write_register(
                3,
                (data & 0x3fff) as u64 | ((((data >> 32) & 0x3fff) as u64) << 16),
            ),
            4 | 5 | 0xc | 0xd => {
                let fogged = index == 4 || index == 0xc;
                let no_draw = index >= 0xc || data & (1u128 << 111) != 0;
                let z = if fogged {
                    ((data >> 68) & 0xff_ffff) as u64
                } else {
                    (data >> 64) as u32 as u64
                };
                let value = (data & 0xffff) as u64
                    | ((((data >> 32) & 0xffff) as u64) << 16)
                    | (z << 32)
                    | if fogged {
                        (((data >> 100) & 255) as u64) << 56
                    } else {
                        0
                    };
                self.write_register(
                    if fogged {
                        if no_draw { 0xc } else { 4 }
                    } else if no_draw {
                        0xd
                    } else {
                        5
                    },
                    value,
                )
            }
            0xa => self.write_register(0xa, (((data >> 100) & 255) as u64) << 56),
            14 => self.write_register(((data >> 64) & 255) as u8, data as u64),
            15 => Ok(()),
            _ => self.write_register(index, data as u64),
        }
    }

    fn load_clut(&mut self, tex: u64) -> Result<(), GsError> {
        let psm = field(tex, 20, 6) as u8;
        if !matches!(psm, 0x13 | 0x14 | 0x1b | 0x24 | 0x2c) {
            return Ok(());
        }
        let cld = field(tex, 61, 3);
        let cbp = field(tex, 37, 14);
        if cld == 0 || cld >= 6 {
            return Ok(());
        }
        let bank = if cld == 3 || cld == 5 { 1 } else { 0 };
        if cld >= 4 && self.cbp[bank] == cbp {
            return Ok(());
        }
        let cpsm = field(tex, 51, 4) as u8;
        if !matches!(cpsm, 0 | 1 | 2 | 0xa) {
            return Err(GsError::UnsupportedFormat(cpsm));
        }
        let short = cpsm == 2 || cpsm == 0xa;
        let offset = field(tex, 56, if short { 5 } else { 4 }) as usize * 16;
        let count = if matches!(psm, 0x14 | 0x24 | 0x2c) {
            16
        } else {
            256
        };
        let csm2 = tex & (1 << 55) != 0;
        if csm2 && offset != 0 {
            return Err(GsError::Unsupported("CSM2 with a nonzero CSA"));
        }
        if short && offset + count > 512 {
            return Err(GsError::Unsupported("16-bit CLUT bank crossing"));
        }
        let clut = self.registers[0x1c];
        let width = if csm2 { field(clut, 0, 6) * 64 } else { 64 };
        let palette = Surface {
            base: cbp * 256,
            width,
            psm: cpsm,
        };
        let mut cache = self.clut;
        let start = if !short && count == 256 && !csm2 {
            offset
        } else {
            0
        };
        for i in start..count {
            let (x, y) = if csm2 {
                (field(clut, 6, 6) * 16 + i as u32, field(clut, 12, 10))
            } else {
                let j = (i & !0x18) | ((i & 8) << 1) | ((i & 16) >> 1);
                ((j & 15) as u32, (j >> 4) as u32)
            };
            let colour = palette.read(&self.vram, palette.address(x, y));
            let slot = if !short && count == 256 && !csm2 {
                i
            } else {
                offset + i
            };
            cache[slot] = colour as u16;
            if !short {
                cache[slot + 256] = (colour >> 16) as u16;
            }
        }
        self.clut = cache;
        if cld >= 2 {
            self.cbp[bank] = cbp;
        }
        Ok(())
    }

    /// MTBA updates MIPTBP1 on a TEX0 write. TEX2 and later changes to TEX1
    /// leave the table alone. As in PCSX2's GIFRegHandlerTEX0, TW determines
    /// both dimensions of the allocation, independently of TH, TBW and MXL.
    fn generate_mip_bases(&mut self, context: usize, tex0: u64) {
        let bits = match field(tex0, 20, 6) {
            // CT24 and high-byte indices still occupy a 32-bit slot.
            0 | 1 | 0x1b | 0x24 | 0x2c => 32,
            2 | 0xa => 16,
            0x13 => 8,
            0x14 => 4,
            _ => return, // Depth and reserved formats do not trigger MTBA.
        };
        let tw = field(tex0, 26, 4);
        if !(5..=10).contains(&tw) || (bits == 32 && tw == 10) {
            return;
        }
        let mut width = 1u32 << tw;
        let mut base = field(tex0, 0, 14);
        let mut table = self.registers[0x34 + context] & (0xf << 60);
        for shift in [0, 20, 40] {
            // Each level starts at least one 256-byte block after its parent.
            let blocks = (width * width * bits / (256 * 8)).max(1);
            base = (base + blocks) & 0x3fff;
            width /= 2;
            let stride = (width / 64).max(1);
            table |= u64::from(base | (stride << 14)) << shift;
        }
        self.registers[0x34 + context] = table;
    }

    fn texture_surface(&self, context: usize) -> Surface {
        self.texture_level_surface(context, 0)
    }
    /// Level 0 is TEX0's; levels 1-3 come from MIPTBP1 and 4-6 from MIPTBP2, each a base pointer
    /// (bits 0-13, 20-33, 40-53, in 256-byte units) and a buffer width (bits 14-19, 34-39, 54-59,
    /// in 64-pixel units). The format is the texture's own.
    fn texture_level_surface(&self, context: usize, level: u32) -> Surface {
        let t = self.registers[6 + context];
        let psm = field(t, 20, 6) as u8;
        if level == 0 {
            return Surface {
                base: field(t, 0, 14) * 256,
                width: field(t, 14, 6) * 64,
                psm,
            };
        }
        let table = self.registers[0x34 + context + 2 * usize::from(level > 3)];
        let shift = ((level - 1) % 3) * 20;
        Surface {
            base: field(table, shift, 14) * 256,
            width: field(table, shift + 14, 6) * 64,
            psm,
        }
    }
    fn texture_alpha(&self, raw: u32, psm: u8) -> u32 {
        let a = self.registers[0x3b];
        match psm {
            1 | 0x31 => {
                (raw & 0xff_ffff)
                    | ((if raw & 0xff_ffff == 0 && a & (1 << 15) != 0 {
                        0
                    } else {
                        a as u32 & 255
                    }) << 24)
            }
            2 | 0xa | 0x32 | 0x3a => {
                (unpack_colour(raw, psm) & 0xff_ffff)
                    | ((if raw & 0x8000 != 0 {
                        field(a, 32, 8)
                    } else if raw == 0 && a & (1 << 15) != 0 {
                        0
                    } else {
                        a as u32 & 255
                    }) << 24)
            }
            _ => raw,
        }
    }
    fn indexed_texel(&self, tex: u64, surface: Surface, x: u32, y: u32) -> Result<u32, GsError> {
        let raw = self.read_surface(surface, x, y)?;
        let cpsm = field(tex, 51, 4) as u8;
        if !matches!(cpsm, 0 | 1 | 2 | 0xa) {
            return Err(GsError::UnsupportedFormat(cpsm));
        }
        let short = cpsm == 2 || cpsm == 0xa;
        let offset = field(tex, 56, if short { 5 } else { 4 }) as usize * 16;
        let index = raw as usize;
        let slot = if !short && format_bits(surface.psm)? == 8 {
            ((index & !15) + offset).min(240) | (index & 15)
        } else {
            offset + index
        };
        if slot >= 512 || (!short && slot >= 256) {
            return Err(GsError::Unsupported("CLUT bank crossing"));
        }
        let raw = u32::from(self.clut[slot])
            | if short {
                0
            } else {
                u32::from(self.clut[slot + 256]) << 16
            };
        Ok(self.texture_alpha(raw, cpsm))
    }
    fn sample_texture(&self, context: usize, coordinates: [f64; 3]) -> Result<u32, GsError> {
        let tex = self.registers[6 + context];
        let tex1 = self.registers[0x14 + context];
        let fixed = self.mode() & (1 << 8) != 0;
        let (u, v, q) = if fixed {
            (coordinates[0], coordinates[1], 1.0)
        } else {
            (
                coordinates[0] / coordinates[2] * f64::from(1u32 << field(tex, 26, 4).min(10)),
                coordinates[1] / coordinates[2] * f64::from(1u32 << field(tex, 30, 4).min(10)),
                coordinates[2],
            )
        };
        if !u.is_finite() || !v.is_finite() {
            return Err(GsError::Unsupported("non-finite texture coordinates"));
        }
        let mxl = field(tex1, 2, 3).min(6);
        // MMIN 6 and 7 are reserved. A game that leaves one in TEX1 (Maximo does) gets the filter
        // of its low bit, without mipmaps: nearest for 6, bilinear for 7.
        let min = match field(tex1, 6, 3) {
            reserved @ 6..=7 => reserved & 1,
            min => min,
        };
        let mag_linear = tex1 & (1 << 5) != 0;
        let min_linear = min == 1 || min & 4 != 0;
        let single = min < 2 || mxl == 0;
        if single && min_linear == mag_linear {
            return self.sample_level::<true>(context, 0, u, v, mag_linear);
        }
        let k = (((tex1 >> 32) as i32) << 20 >> 20) as f64 / 16.0;
        let lod = if fixed || tex1 & 1 != 0 {
            k
        } else {
            -q.abs().log2() * f64::from(1u32 << field(tex1, 19, 2)) + k
        };
        if lod <= 0.0 {
            return self.sample_level::<true>(context, 0, u, v, mag_linear);
        }
        if single {
            return self.sample_level::<true>(context, 0, u, v, min_linear);
        }
        // Mipmapped minification (MMIN 2-5): the level follows the LOD, clamped to MXL. The nearest
        // modes (2, 4) take the level nearest the LOD, the linear modes (3, 5) blend the two levels
        // around it; 4 and 5 filter the texels bilinearly, 2 and 3 take the nearest. (PCSX2's
        // software renderer works the same way.)
        let linear = min & 4 != 0;
        let lod = lod.min(f64::from(mxl));
        if min & 1 == 0 {
            let level = (lod + 0.5).floor() as u32;
            return self.sample_level::<false>(context, level.min(mxl), u, v, linear);
        }
        let level = lod.floor() as u32;
        let near = self.sample_level::<false>(context, level, u, v, linear)?;
        if level >= mxl {
            return Ok(near);
        }
        let far = self.sample_level::<false>(context, level + 1, u, v, linear)?;
        let blend = ((lod - f64::from(level)) * 256.0) as u32;
        Ok(mix_channels(near, far, blend, 8))
    }

    /// One texel (nearest) or the four around the point (bilinear, 4-bit weights) at `level`, for
    /// the level-0 texel coordinates `u`, `v`.
    // Keep the base-level path separate so scale, size shifts, clamp
    // ranges and the texture descriptor need no mip-level arithmetic.
    fn sample_level<const BASE: bool>(
        &self,
        context: usize,
        level: u32,
        u: f64,
        v: f64,
        linear: bool,
    ) -> Result<u32, GsError> {
        let level = if BASE { 0 } else { level };
        let tex = self.registers[6 + context];
        let clamp = self.registers[8 + context];
        // Each mip level halves the size (never below one texel) and the clamp region with it.
        let width = (1i64 << field(tex, 26, 4).min(10)) >> level;
        let height = (1i64 << field(tex, 30, 4).min(10)) >> level;
        let (width, height) = (width.max(1), height.max(1));
        let address = |v: i64, mode: u32, size: i64, min: u32, max: u32| -> u32 {
            let (min, max) = (min >> level, max >> level);
            match mode {
                0 => (v & (size - 1)) as u32,
                1 => v.max(0).min(size - 1) as u32,
                2 => v.max(i64::from(min)).min(i64::from(max)) as u32,
                _ => ((v & i64::from(min)) | i64::from(max)) as u32,
            }
        };
        let scale = f64::from(1u32 << level);
        let bias = if linear { 0.5 } else { 0.0 };
        let (u, v) = (u / scale - bias, v / scale - bias);
        let (x, y) = (u.floor() as i64, v.floor() as i64);
        let ax = |x| {
            address(
                x,
                field(clamp, 0, 2),
                width,
                field(clamp, 4, 10),
                field(clamp, 14, 10),
            )
        };
        let ay = |y| {
            address(
                y,
                field(clamp, 2, 2),
                height,
                field(clamp, 24, 10),
                field(clamp, 34, 10),
            )
        };
        let (x0, y0) = (ax(x), ay(y));
        let surface = self.texture_level_surface(context, level);
        // All four taps use the same validated surface and CLUT. Clamp each
        // coordinate once, including at the edge where wrapping is visible.
        let neighbours = linear.then(|| {
            let (x1, y1) = (ax(x.wrapping_add(1)), ay(y.wrapping_add(1)));
            let fu = ((u - u.floor()) * 16.0) as u32;
            let fv = ((v - v.floor()) * 16.0) as u32;
            (x1, y1, fu, fv)
        });
        match surface.psm {
            0x14 if matches!(field(tex, 51, 4), 2 | 10) => {
                let bank = field(tex, 56, 5) as usize * 16;
                sample((x0, y0), neighbours, |x, y| {
                    let (at, shift) = surface.index4(x, y);
                    let index = (self.vram[at] >> shift) & 15;
                    let raw = self.clut[bank + usize::from(index)];
                    Ok(self.texture_alpha(u32::from(raw), 2))
                })
            }
            1 => sample((x0, y0), neighbours, |x, y| {
                let value = surface.read(&self.vram, surface.address(x, y));
                Ok(self.texture_alpha(value, 1))
            }),
            0x13 if field(tex, 51, 4) == 0 && field(tex, 56, 4) == 0 => {
                sample((x0, y0), neighbours, |x, y| {
                    let at = surface.index8(x, y);
                    let slot = usize::from(self.vram[at]);
                    Ok(u32::from(self.clut[slot]) | (u32::from(self.clut[slot + 256]) << 16))
                })
            }
            0 | 2 | 10 | 0x30 | 0x31 | 0x32 | 0x3a => sample((x0, y0), neighbours, |x, y| {
                let value = surface.read(&self.vram, surface.address(x, y));
                Ok(self.texture_alpha(value, surface.psm))
            }),
            _ => sample((x0, y0), neighbours, |x, y| {
                self.indexed_texel(tex, surface, x, y)
            }),
        }
    }
    fn shade(&self, context: usize, colour: u32, coordinates: [f64; 3]) -> Result<u32, GsError> {
        if self.mode() & (1 << 4) == 0 {
            return Ok(colour);
        }
        let texel = self.sample_texture(context, coordinates)?;
        let tex = self.registers[6 + context];
        let function = field(tex, 35, 2);
        let tcc = tex & (1 << 34) != 0;
        if function == 1 || (function == 0 && colour == 0x8080_8080) {
            return Ok(if tcc {
                texel
            } else {
                (texel & 0x00ff_ffff) | (colour & 0xff00_0000)
            });
        }
        let alpha = colour >> 24;
        let mut out = 0;
        for shift in [0, 8, 16] {
            let c = (colour >> shift) & 255;
            let t = (texel >> shift) & 255;
            let value = match function {
                0 => (c * t) >> 7,
                _ => ((c * t) >> 7) + alpha,
            };
            out |= value.min(255) << shift;
        }
        let a = if !tcc {
            alpha
        } else {
            match function {
                0 => (alpha * (texel >> 24)) >> 7,
                3 => texel >> 24,
                _ => alpha + (texel >> 24),
            }
        };
        Ok(out | (a.min(255) << 24))
    }
    fn blend(&self, context: usize, source: u32, destination: u32, psm: u8) -> u32 {
        if self.mode() & (1 << 6) == 0 || self.registers[0x49] & 1 != 0 && source & (1 << 31) == 0 {
            return source;
        }
        let reg = self.registers[0x42 + context];
        let s = source >> 24;
        let d = if psm == 1 { 128 } else { destination >> 24 };
        let alpha = match field(reg, 4, 2) {
            0 => s,
            1 => d,
            _ => field(reg, 32, 8),
        } as i32;
        if reg & 255 == 0x44 && alpha <= 128 {
            // (Cs - Cd) * As / 128 + Cd. Each channel stays in range.
            return (source & 0xff00_0000)
                | (mix_channels(destination, source, alpha as u32, 7) & 0x00ff_ffff);
        }
        if reg & 255 == 0x81 && alpha == 128 && self.registers[0x46] & 1 != 0 {
            // (Cd - Cs) * 128 / 128, clamped independently in each channel.
            let [r, g, b, _] = destination.to_le_bytes();
            let [sr, sg, sb, a] = source.to_le_bytes();
            return u32::from_le_bytes([
                r.saturating_sub(sr),
                g.saturating_sub(sg),
                b.saturating_sub(sb),
                a,
            ]);
        }
        let mut colour = source & 0xff00_0000;
        for shift in [0, 8, 16] {
            let s = ((source >> shift) & 255) as i32;
            let d = ((destination >> shift) & 255) as i32;
            let choose = |index: u32| match index {
                0 => s,
                1 => d,
                _ => 0,
            };
            let value = (((choose(field(reg, 0, 2)) - choose(field(reg, 2, 2))) * alpha) >> 7)
                + choose(field(reg, 6, 2));
            let value = if self.registers[0x46] & 1 != 0 {
                value.clamp(0, 255)
            } else {
                value & 255
            };
            colour |= (value as u32) << shift;
        }
        colour
    }

    fn mode(&self) -> u64 {
        (self.registers[0] & 7)
            | (if self.registers[0x1a] & 1 != 0 {
                self.registers[0]
            } else {
                self.registers[0x1b]
            } & 0x7f8)
    }

    fn vertex(&mut self, value: u64, fogged: bool, kick: bool) -> Result<(), GsError> {
        let mode = self.mode();
        let context = usize::from(mode & (1 << 9) != 0);
        let offset = self.registers[0x18 + context];
        let vertex = Vertex {
            x: i32::from(value as u16) - i32::from(offset as u16),
            y: i32::from((value >> 16) as u16) - i32::from((offset >> 32) as u16),
            z: if fogged {
                ((value >> 32) & 0xff_ffff) as u32
            } else {
                (value >> 32) as u32
            },
            colour: self.registers[1] as u32,
            texture: if mode & (1 << 8) != 0 {
                [
                    f64::from(field(self.registers[3], 0, 14)) / 16.0,
                    f64::from(field(self.registers[3], 16, 14)) / 16.0,
                    1.0,
                ]
            } else {
                [
                    f64::from(f32::from_bits(self.registers[2] as u32 & !255)),
                    f64::from(f32::from_bits((self.registers[2] >> 32) as u32 & !255)),
                    f64::from(f32::from_bits((self.registers[1] >> 32) as u32)),
                ]
            },
            fog: 0,
        };
        if fogged {
            self.registers[0xa] = value & 0xff00_0000_0000_0000;
        }
        let vertex = Vertex {
            fog: (self.registers[0xa] >> 56) as u32 & 255,
            ..vertex
        };
        self.vertices[self.vertex_count] = vertex;
        self.vertex_count += 1;
        let primitive = mode & 7;
        let needed = match primitive {
            0 => 1,
            1 | 2 | 6 => 2,
            3..=5 => 3,
            _ => {
                self.vertex_count = 0;
                return Err(GsError::Unsupported("reserved primitive"));
            }
        };
        if self.vertex_count < needed {
            return Ok(());
        }
        let vertices = self.vertices;
        match primitive {
            2 => {
                self.vertices[0] = vertices[1];
                self.vertex_count = 1;
            }
            4 => {
                self.vertices[0] = vertices[1];
                self.vertices[1] = vertices[2];
                self.vertex_count = 2;
            }
            5 => {
                self.vertices[1] = vertices[2];
                self.vertex_count = 2;
            }
            _ => self.vertex_count = 0,
        }
        if !kick {
            return Ok(());
        }
        if mode & 0x80 != 0 {
            return Err(GsError::Unsupported("antialiasing"));
        }
        if mode & (1 << 4) != 0 {
            self.validate_surface(self.texture_surface(context))?;
            if vertices[..needed]
                .iter()
                .any(|v| v.texture.iter().any(|c| !c.is_finite()) || v.texture[2] == 0.0)
            {
                return Err(GsError::Unsupported("non-finite STQ or zero Q"));
            }
            if vertices[..needed].iter().any(|v| {
                v.texture[2].is_sign_negative() != vertices[0].texture[2].is_sign_negative()
            }) {
                return Err(GsError::Unsupported("Q changes sign within a primitive"));
            }
        }
        if mode & (1 << 6) != 0 {
            let alpha = self.registers[0x42 + context];
            if [0, 2, 4, 6].into_iter().any(|s| field(alpha, s, 2) == 3) {
                return Err(GsError::Unsupported("reserved alpha blending selector"));
            }
        }
        if matches!(primitive, 1 | 2) && vertices[..2].iter().any(|v| (v.x | v.y) & 15 != 0) {
            return Err(GsError::Unsupported("subpixel line coverage"));
        }
        let frame = self.frame_surface(context);
        self.validate_surface(frame)?;
        if !matches!(frame.psm, 0 | 1 | 2 | 0xa | 0x30 | 0x31 | 0x32 | 0x3a) {
            return Err(GsError::Unsupported("indexed format used as a framebuffer"));
        }
        let test = self.registers[0x47 + context];
        if test & (1 << 16) != 0 {
            let depth = self.depth_surface(context, frame.width);
            self.validate_surface(depth)?;
            let bits = format_bits(depth.psm)?;
            if bits < 32 && vertices[..needed].iter().any(|v| v.z >= (1u32 << bits)) {
                return Err(GsError::Unsupported(
                    "depth clamping beyond the selected pixel width",
                ));
            }
        }
        self.draws = self.draws.wrapping_add(1);
        match primitive {
            0 => self.fragment(
                context,
                (vertex.x + 8).div_euclid(16),
                (vertex.y + 8).div_euclid(16),
                vertex.z,
                {
                    let colour = self.shade(context, vertex.colour, vertex.texture)?;
                    self.fog(colour, vertex.fog)
                },
            ),
            1 | 2 => self.line(context, vertices[0], vertices[1]),
            3..=5 => self.triangle(context, vertices[0], vertices[1], vertices[2]),
            6 => {
                let a = vertices[0];
                let b = vertices[1];
                let (x0, x1) = (ceil_fixed(a.x.min(b.x)), ceil_fixed(a.x.max(b.x)));
                let (y0, y1) = (ceil_fixed(a.y.min(b.y)), ceil_fixed(a.y.max(b.y)));
                let scissor = self.scissor(context);
                let (x0, x1) = (x0.max(scissor.0), x1.min(scissor.1 + 1));
                let (y0, y1) = (y0.max(scissor.2), y1.min(scissor.3 + 1));
                if x0 >= x1 || y0 >= y1 {
                    return Ok(());
                }
                // Untextured clears with no tests, masks or blending are constant.
                // A whole 8x8 CT32 block is contiguous despite the page swizzle.
                let depth = self.depth_surface(context, frame.width);
                let write_z =
                    test & 0x10000 != 0 && self.registers[0x4e + context] & (1 << 32) == 0;
                if frame.psm == 0
                    && (x0 | x1 | y0 | y1) & 7 == 0
                    && mode & 0x50 == 0
                    && self.registers[0x22] & 2 == 0
                    && self.registers[0x45] & 1 == 0
                    && self.registers[0x4c + context] >> 32 == 0
                    && test & 0x4001 == 0
                    && (test & 0x10000 == 0 || test & 0x60000 == 0x20000)
                    && (!write_z || matches!(depth.psm, 0x30 | 0x31))
                {
                    let fba = (self.registers[0x4a + context] as u32 & 1) << 31;
                    let pixel = self.fog(b.colour, b.fog) | fba;
                    for y in (y0 as u32..y1 as u32).step_by(8) {
                        for x in (x0 as u32..x1 as u32).step_by(8) {
                            if write_z {
                                depth.fill_block(&mut self.vram, x, y, b.z);
                            }
                            frame.fill_block(&mut self.vram, x, y, pixel);
                        }
                    }
                    return Ok(());
                }
                let target = self.direct_target(context);
                let tex = self.registers[6 + context];
                let tex1 = self.registers[0x14 + context];
                // A fixed UV sprite with nearest filtering and repeat needs
                // only one direct texel read. Compute the column addresses
                // once, but keep the reads in raster order for self-copies.
                if let Some(target) = target
                    && mode & 0x130 == 0x110
                    && b.colour == 0x8080_8080
                    && field(tex, 34, 3) == 1
                    && field(tex, 20, 6) == 1
                    && tex1 & 0x1e0 == 0
                    && self.registers[8 + context] & 15 == 0
                    && y1 - y0 >= 4
                {
                    let surface = self.texture_surface(context);
                    let umask = (1 << field(tex, 26, 4).min(10)) - 1;
                    let vmask = (1 << field(tex, 30, 4).min(10)) - 1;
                    let mut columns = [0u32; 2048];
                    let columns = &mut columns[x0 as usize..x1 as usize];
                    for (x, column) in (x0..x1).zip(columns.iter_mut()) {
                        let tx = f64::from(x * 16 - a.x) / f64::from(b.x - a.x);
                        let u = a.texture[0] + (b.texture[0] - a.texture[0]) * tx;
                        let u = u.floor() as i32 as u32 & umask;
                        *column = (u / 64) * 8192 + u32::from(X32[(u & 63) as usize]);
                    }
                    for y in y0..y1 {
                        let ty = f64::from(y * 16 - a.y) / f64::from(b.y - a.y);
                        let v = a.texture[1] + (b.texture[1] - a.texture[1]) * ty;
                        let v = v.floor() as i32 as u32 & vmask;
                        let row = surface.base
                            + (v / 32) * (surface.width / 64) * 8192
                            + u32::from(Y32[(v & 31) as usize]);
                        for (x, &column) in (x0..x1).zip(columns.iter()) {
                            let at = (row + column) as usize & (VRAM_SIZE - 1);
                            let texel =
                                u32::from_le_bytes(self.vram[at..at + 4].try_into().unwrap());
                            let colour = self.texture_alpha(texel, 1);
                            self.direct_fragment(context, target, x, y, b.z, colour);
                        }
                    }
                    return Ok(());
                }
                for y in y0..y1 {
                    let ty = f64::from(y * 16 - a.y) / f64::from(b.y - a.y);
                    let v = a.texture[1] + (b.texture[1] - a.texture[1]) * ty;
                    for x in x0..x1 {
                        let tx = f64::from(x * 16 - a.x) / f64::from(b.x - a.x);
                        let coordinates = [
                            a.texture[0] + (b.texture[0] - a.texture[0]) * tx,
                            v,
                            b.texture[2],
                        ];
                        let colour = self.shade(context, b.colour, coordinates)?;
                        let colour = self.fog(colour, b.fog);
                        if let Some(target) = target {
                            self.direct_fragment(context, target, x, y, b.z, colour);
                        } else {
                            self.fragment(context, x, y, b.z, colour)?;
                        }
                    }
                }
                Ok(())
            }
            _ => unreachable!(),
        }
    }

    fn validate_surface(&self, surface: Surface) -> Result<(), GsError> {
        pixel_address(surface.base, surface.width, surface.psm, 0, 0).map(|_| ())
    }

    fn frame_surface(&self, context: usize) -> Surface {
        let frame = self.registers[0x4c + context];
        Surface {
            base: field(frame, 0, 9) * 8192,
            width: field(frame, 16, 6) * 64,
            psm: field(frame, 24, 6) as u8,
        }
    }

    fn depth_surface(&self, context: usize, width: u32) -> Surface {
        let depth = self.registers[0x4e + context];
        // FRAME in a Z format swaps the Z buffer to colour swizzling. This
        // coupling is reported as console-tested by PCSX2's
        // GSState::GIFRegHandlerZBUF. Derive it from the current FRAME so a
        // later FRAME write also takes effect without rewriting ZBUF.
        let frame_is_z = (self.registers[0x4c + context] >> 24) & 0x30 == 0x30;
        Surface {
            base: field(depth, 0, 9) * 8192,
            width,
            psm: (if frame_is_z { 0 } else { 0x30 }) | field(depth, 24, 4) as u8,
        }
    }

    fn scissor(&self, context: usize) -> (i32, i32, i32, i32) {
        let s = self.registers[0x40 + context];
        (
            field(s, 0, 11) as i32,
            field(s, 16, 11) as i32,
            field(s, 32, 11) as i32,
            field(s, 48, 11) as i32,
        )
    }

    fn direct_target(&self, context: usize) -> Option<DirectTarget> {
        let frame = self.frame_surface(context);
        let depth = self.depth_surface(context, frame.width);
        let test = self.registers[0x47 + context];
        let z_enabled = test & 0x10000 != 0;
        if frame.psm != 0
            || self.registers[0x22] & 2 != 0
            || self.registers[0x45] & 1 != 0
            || self.registers[0x4a + context] & 1 != 0
            || test & 0x4000 != 0
            || test & 1 != 0 && test & 14 != 2
            || z_enabled && !matches!(depth.psm, 0x30 | 0x31)
        {
            return None;
        }
        Some(DirectTarget {
            frame,
            mask: (self.registers[0x4c + context] >> 32) as u32,
            depth,
            ztest: if z_enabled { field(test, 17, 2) } else { 1 },
            write_z: z_enabled && self.registers[0x4e + context] & (1 << 32) == 0,
        })
    }

    #[inline]
    fn direct_fragment(
        &mut self,
        context: usize,
        target: DirectTarget,
        x: i32,
        y: i32,
        z: u32,
        colour: u32,
    ) {
        let frame = Surface {
            psm: 0,
            ..target.frame
        };
        let at = frame.address(x as u32, y as u32);
        let depth = target.depth;
        let z_at = (at + VRAM_SIZE + depth.base as usize - frame.base as usize) & (VRAM_SIZE - 1)
            ^ (24 * 256);
        match target.ztest {
            0 => return,
            2 if z < depth.read(&self.vram, z_at) => return,
            3 if z <= depth.read(&self.vram, z_at) => return,
            _ => {}
        }
        // FRAME and ZBUF may alias. Read the previous colour before writing Z.
        let old = frame.read(&self.vram, at);
        if target.write_z {
            depth.write(&mut self.vram, z_at, z);
        }
        let value = self.blend(context, colour, old, 0);
        frame.write(
            &mut self.vram,
            at,
            (value & !target.mask) | (old & target.mask),
        );
    }

    fn fragment(
        &mut self,
        context: usize,
        x: i32,
        y: i32,
        z: u32,
        colour: u32,
    ) -> Result<(), GsError> {
        let (x0, x1, y0, y1) = self.scissor(context);
        if x < x0 || x > x1 || y < y0 || y > y1 {
            return Ok(());
        }
        let scan = self.registers[0x22] & 3;
        if (scan == 2 && y & 1 == 0) || (scan == 3 && y & 1 != 0) {
            return Ok(());
        }
        let frame = self.frame_surface(context);
        let test = self.registers[0x47 + context];
        let depth = self.depth_surface(context, frame.width);
        let frame_at = frame.address(x as u32, y as u32);
        let old = unpack_colour(frame.read(&self.vram, frame_at), frame.psm);
        if test & (1 << 14) != 0 {
            // Recent hardware-tested PCSX2 behaviour: DATE on 24-bit buffers
            // discards the draw; it does not manufacture a destination alpha.
            if frame.psm & 15 == 1 || (old >> 31) != ((test >> 15) as u32 & 1) {
                return Ok(());
            }
        }
        let mut frame_write = true;
        let mut depth_write =
            test & (1 << 16) != 0 && self.registers[0x4e + context] & (1 << 32) == 0;
        let mut frame_mask = (self.registers[0x4c + context] >> 32) as u32;
        if test & 1 != 0 {
            let (a, reference) = (colour >> 24, field(test, 4, 8));
            let pass = match (test >> 1) & 7 {
                0 => false,
                1 => true,
                2 => a < reference,
                3 => a <= reference,
                4 => a == reference,
                5 => a >= reference,
                6 => a > reference,
                _ => a != reference,
            };
            if !pass {
                match (test >> 12) & 3 {
                    0 => return Ok(()),
                    1 => depth_write = false,
                    2 => frame_write = false,
                    _ => {
                        depth_write = false;
                        frame_mask |= 0xff00_0000;
                    }
                }
            }
        }
        if test & (1 << 16) != 0 {
            let depth_at = depth.address(x as u32, y as u32);
            let pass = match (test >> 17) & 3 {
                0 => false,
                1 => true,
                2 => z >= depth.read(&self.vram, depth_at),
                _ => z > depth.read(&self.vram, depth_at),
            };
            if !pass {
                return Ok(());
            }
            if depth_write {
                depth.write(&mut self.vram, depth_at, z);
            }
        }
        if frame_write {
            let mut colour = self.blend(context, colour, old, frame.psm);
            if self.registers[0x45] & 1 != 0 {
                let idx = (((y & 3) * 4 + (x & 3)) * 4) as u32;
                let raw = ((self.registers[0x44] >> idx) & 7) as i32;
                let dither = if raw < 4 { raw } else { raw - 8 };
                let r = ((colour as u8 as i32) + dither).clamp(0, 255) as u32;
                let g = ((((colour >> 8) as u8) as i32) + dither).clamp(0, 255) as u32;
                let b = ((((colour >> 16) as u8) as i32) + dither).clamp(0, 255) as u32;
                colour = r | (g << 8) | (b << 16) | (colour & 0xff00_0000);
            }
            let colour = colour
                | if self.registers[0x4a + context] & 1 != 0 {
                    0x8000_0000
                } else {
                    0
                };
            let final_colour = (colour & !frame_mask) | (old & frame_mask);
            frame.write(
                &mut self.vram,
                frame_at,
                pack_colour(final_colour, frame.psm),
            );
        }
        Ok(())
    }

    fn line(&mut self, context: usize, a: Vertex, b: Vertex) -> Result<(), GsError> {
        // Integer non-AA path. The final endpoint is excluded, allowing
        // adjoining segments to share a vertex without writing it twice.
        let (mut x, mut y) = ((a.x + 8).div_euclid(16), (a.y + 8).div_euclid(16));
        let (end_x, end_y) = ((b.x + 8).div_euclid(16), (b.y + 8).div_euclid(16));
        let (dx, dy) = ((end_x - x).abs(), (end_y - y).abs());
        let (sx, sy) = ((end_x - x).signum(), (end_y - y).signum());
        let total = dx.max(dy);
        let mut error = dx - dy;
        for step in 0..total {
            let z = (i64::from(a.z)
                + (i64::from(b.z) - i64::from(a.z)) * i64::from(step) / i64::from(total))
                as u32;
            let colour = if self.mode() & 8 != 0 {
                interpolate_colour(
                    [a.colour, b.colour, 0],
                    [i64::from(total - step), i64::from(step), 0],
                    i64::from(total),
                )
            } else {
                b.colour
            };
            let t = f64::from(step) / f64::from(total);
            let coordinates =
                std::array::from_fn(|i| a.texture[i] + (b.texture[i] - a.texture[i]) * t);
            let colour = self.shade(context, colour, coordinates)?;
            let fog = (i64::from(a.fog) * i64::from(total - step)
                + i64::from(b.fog) * i64::from(step))
                / i64::from(total);
            let colour = self.fog(colour, fog as u32);
            self.fragment(context, x, y, z, colour)?;
            let twice = error * 2;
            if twice > -dy {
                error -= dy;
                x += sx;
            }
            if twice < dx {
                error += dx;
                y += sy;
            }
        }
        Ok(())
    }

    fn triangle(
        &mut self,
        context: usize,
        a: Vertex,
        mut b: Vertex,
        mut c: Vertex,
    ) -> Result<(), GsError> {
        let colour = c.colour;
        let mut area = edge(a, b, c.x, c.y);
        if area == 0 {
            return Ok(());
        }
        if area < 0 {
            std::mem::swap(&mut b, &mut c);
            area = -area;
        }
        let (sx0, sx1, sy0, sy1) = self.scissor(context);
        let left = ceil_fixed(a.x.min(b.x).min(c.x)).max(sx0);
        let right = ceil_fixed(a.x.max(b.x).max(c.x)).min(sx1 + 1);
        let top = ceil_fixed(a.y.min(b.y).min(c.y)).max(sy0);
        let bottom = ceil_fixed(a.y.max(b.y).max(c.y)).min(sy1 + 1);
        if left >= right || top >= bottom {
            return Ok(());
        }
        let mode = self.mode();
        let texture = mode & (1 << 4) != 0;
        let gouraud = mode & 8 != 0 && (a.colour != b.colour || a.colour != c.colour);
        let fogged = mode & (1 << 5) != 0;
        let depth = self.registers[0x47 + context] & (1 << 16) != 0;
        let target = self.direct_target(context);
        let top_left = |v0: Vertex, v1: Vertex| v1.y < v0.y || (v1.y == v0.y && v1.x > v0.x);
        let inclusive = [top_left(b, c), top_left(c, a), top_left(a, b)];
        let dx = [b.y - c.y, c.y - a.y, a.y - b.y].map(|d| 16 * i64::from(d));
        let dy = [c.x - b.x, a.x - c.x, b.x - a.x].map(|d| 16 * i64::from(d));
        let mut row = [
            edge(b, c, left * 16, top * 16),
            edge(c, a, left * 16, top * 16),
            edge(a, b, left * 16, top * 16),
        ];
        for y in top..bottom {
            // Each edge is a half-plane. Intersect the three integer ranges
            // w + dx*t >= 0 (>= 1 on an exclusive edge) once per scanline.
            let (mut start, mut end) = (0, i64::from(right - left));
            for i in 0..3 {
                let w = row[i] - i64::from(!inclusive[i]);
                if dx[i] > 0 {
                    start = start.max(-w.div_euclid(dx[i]));
                } else if dx[i] < 0 {
                    end = end.min(w.div_euclid(-dx[i]) + 1);
                } else if w < 0 {
                    end = 0;
                }
            }
            if start < end {
                let mut weights = std::array::from_fn(|i| row[i] + dx[i] * start);
                for x in left + start as i32..left + end as i32 {
                    let mut shaded = if gouraud {
                        interpolate_colour([a.colour, b.colour, c.colour], weights, area)
                    } else {
                        colour
                    };
                    if texture {
                        let coordinates = std::array::from_fn(|i| {
                            (a.texture[i] * weights[0] as f64
                                + b.texture[i] * weights[1] as f64
                                + c.texture[i] * weights[2] as f64)
                                / area as f64
                        });
                        shaded = self.shade(context, shaded, coordinates)?;
                    }
                    if fogged {
                        let fog = (weights[0] * i64::from(a.fog)
                            + weights[1] * i64::from(b.fog)
                            + weights[2] * i64::from(c.fog))
                            / area;
                        shaded = self.fog(shaded, fog as u32);
                    }
                    if let Some(target) = target
                        && !depth
                    {
                        // A flat 2D layer needs only the destination colour.
                        // Keep the address and mask local to the span loop.
                        let frame = target.frame;
                        let at = frame.address(x as u32, y as u32);
                        let old = frame.read(&self.vram, at);
                        let value = self.blend(context, shaded, old, frame.psm);
                        let masked = (value & !target.mask) | (old & target.mask);
                        frame.write(&mut self.vram, at, masked);
                    } else {
                        let z = if !depth || (a.z == b.z && a.z == c.z) {
                            a.z
                        } else {
                            ((i128::from(weights[0]) * i128::from(a.z)
                                + i128::from(weights[1]) * i128::from(b.z)
                                + i128::from(weights[2]) * i128::from(c.z))
                                / i128::from(area)) as u32
                        };
                        if let Some(target) = target {
                            self.direct_fragment(context, target, x, y, z, shaded);
                        } else {
                            self.fragment(context, x, y, z, shaded)?;
                        }
                    }
                    for i in 0..3 {
                        weights[i] += dx[i];
                    }
                }
            }
            for i in 0..3 {
                row[i] += dy[i];
            }
        }
        Ok(())
    }

    /// The fog equation after the texture function (ps2tek): F of the colour and 255 - F of
    /// FOGCOL (register 0x3d, R in the low byte), each shifted down by 8; alpha stays. Only when
    /// the primitive enables fog (PRIM bit 5).
    fn fog(&self, colour: u32, fog: u32) -> u32 {
        if self.mode() & (1 << 5) == 0 {
            return colour;
        }
        let fog_colour = self.registers[0x3d] as u32;
        let mut out = colour & 0xff00_0000;
        for shift in [0, 8, 16] {
            let c = (colour >> shift) & 255;
            let f = (fog_colour >> shift) & 255;
            out |= (((fog * c) >> 8) + (((255 - fog) * f) >> 8)) << shift;
        }
        out
    }

    fn start_transfer(&mut self, direction: u8) -> Result<(), GsError> {
        let buffer = self.registers[0x50];
        let position = self.registers[0x51];
        let region = self.registers[0x52];
        let transfer = Transfer {
            source: Surface {
                base: field(buffer, 0, 14) * 256,
                width: field(buffer, 16, 6) * 64,
                psm: field(buffer, 24, 6) as u8,
            },
            destination: Surface {
                base: field(buffer, 32, 14) * 256,
                width: field(buffer, 48, 6) * 64,
                psm: field(buffer, 56, 6) as u8,
            },
            sx: field(position, 0, 11),
            sy: field(position, 16, 11),
            dx: field(position, 32, 11),
            dy: field(position, 48, 11),
            width: field(region, 0, 12),
            height: field(region, 32, 12),
            direction,
            order: field(position, 59, 2) as u8,
            ..Transfer::default()
        };
        if transfer.total() != 0 && direction != 3 {
            if direction != 0 {
                self.validate_surface(transfer.source)?;
            }
            if direction != 1 {
                self.validate_surface(transfer.destination)?;
            }
            if direction == 2
                && format_bits(transfer.source.psm)? != format_bits(transfer.destination.psm)?
            {
                return Err(GsError::Unsupported(
                    "local transfer between different pixel sizes",
                ));
            }
        }
        self.transfer = transfer;
        if direction == 2 {
            while self.transfer.cursor < self.transfer.total() {
                let t = self.transfer;
                let (sx, sy) = t.coordinate(true, t.cursor);
                let (dx, dy) = t.coordinate(false, t.cursor);
                let value = self.read_surface(t.source, sx, sy)?;
                self.write_surface(t.destination, dx, dy, value)?;
                self.transfer.cursor += 1;
            }
        }
        Ok(())
    }

    pub fn write_hwreg(&mut self, value: u64) -> Result<(), GsError> {
        if self.transfer.direction == 3 || self.transfer.cursor >= self.transfer.total() {
            return Ok(());
        }
        if self.transfer.direction != 0 || self.hardware[0x1040 / 16] & 1 != 0 {
            return Err(GsError::Invalid(
                "HWREG write requires an active host-to-local transfer and BUSDIR=0",
            ));
        }
        let bits = format_bits(self.transfer.destination.psm)?;
        self.transfer.bits |= u128::from(value) << self.transfer.bit_count;
        self.transfer.bit_count += 64;
        while self.transfer.bit_count >= bits && self.transfer.cursor < self.transfer.total() {
            let t = self.transfer;
            let (x, y) = t.coordinate(false, t.cursor);
            self.write_surface(t.destination, x, y, t.bits as u32)?;
            self.transfer.bits >>= bits;
            self.transfer.bit_count -= bits;
            self.transfer.cursor += 1;
        }
        if self.transfer.cursor == self.transfer.total() {
            self.transfer.bits = 0;
            self.transfer.bit_count = 0;
        }
        Ok(())
    }

    pub fn read_hwreg(&mut self) -> Result<u64, GsError> {
        if self.transfer.direction != 1 || self.hardware[0x1040 / 16] & 1 == 0 {
            return Err(GsError::Invalid(
                "local-to-host read requires TRXDIR=1 and BUSDIR=1",
            ));
        }
        let bits = format_bits(self.transfer.source.psm)?;
        while self.transfer.bit_count < 64 && self.transfer.cursor < self.transfer.total() {
            let t = self.transfer;
            let (x, y) = t.coordinate(true, t.cursor);
            let value = self.read_surface(t.source, x, y)?;
            self.transfer.bits |= u128::from(value) << self.transfer.bit_count;
            self.transfer.bit_count += bits;
            self.transfer.cursor += 1;
        }
        let output = self.transfer.bits as u64;
        self.transfer.bits >>= 64;
        self.transfer.bit_count = self.transfer.bit_count.saturating_sub(64);
        Ok(output)
    }

    fn hardware_index(offset: u32) -> Result<usize, GsError> {
        if offset & 15 != 0 || !matches!(offset, 0..=0xe0 | 0x1000 | 0x1010 | 0x1040 | 0x1080) {
            return Err(GsError::InvalidRegister(offset));
        }
        Ok((offset / 16) as usize)
    }

    pub fn read_hw(&self, offset: u32) -> Result<u64, GsError> {
        let index = Self::hardware_index(offset)?;
        Ok(self.hardware[index] | if offset == 0x1000 { 0x4000 } else { 0 })
    }

    pub fn write_hw(&mut self, offset: u32, value: u64) -> Result<(), GsError> {
        let index = Self::hardware_index(offset)?;
        if offset == 0x1000 {
            if value & (1 << 9) != 0 {
                // Reset drawing state without inventing a BIOS-style VRAM clear.
                self.registers = [0; 128];
                self.registers[0x1a] = 1;
                self.registers[1] = 0x3f80_0000_0000_0000;
                self.vertex_count = 0;
                self.gif = [GifState::default(); 3];
                self.clut = [0; 512];
                self.cbp = [0; 2];
                self.transfer = Transfer {
                    direction: 3,
                    ..Transfer::default()
                };
                self.hardware[index] = 0;
            }
            self.hardware[index] &= !(value & 0x1f);
        } else if offset != 0x1080 {
            self.hardware[index] = if offset == 0x1010 {
                (value & 0x1f00) | 0x6000
            } else {
                value
            };
            if offset == 0x1010 && self.interrupt_pending() {
                self.interrupt = true;
            }
        }
        Ok(())
    }

    pub fn interrupt_pending(&self) -> bool {
        self.hardware[0x1000 / 16] & !(self.hardware[0x1010 / 16] >> 8) & 0x1f != 0
    }

    /// The host scheduler supplies actual vblank events; GIF progress does not
    /// manufacture display timing. Field alternation is visible through CSR.
    pub fn vblank(&mut self) {
        self.vblank_field(true);
    }

    /// VSINT at the timing generator's GS edge. Non-interlaced output has no
    /// alternating odd field; the INTC blank edge is scheduled separately.
    pub fn vblank_field(&mut self, interlaced: bool) {
        if interlaced {
            self.hardware[0x1000 / 16] ^= 1 << 13;
        } else {
            self.hardware[0x1000 / 16] &= !(1 << 13);
        }
        self.hardware[0x1000 / 16] |= 1 << 3;
        if !(self.hardware[0x1010 / 16] >> 8) & (1 << 3) != 0 {
            self.interrupt = true;
        }
    }

    pub fn hblank(&mut self) {
        self.hardware[0x1000 / 16] |= 1 << 2;
        if !(self.hardware[0x1010 / 16] >> 8) & (1 << 2) != 0 {
            self.interrupt = true;
        }
    }

    fn circuit_params(&self, circuit: usize) -> Result<(Surface, u32, u32, u32, u32), GsError> {
        let buffer = self.hardware[circuit];
        let display = self.hardware[circuit + 1];
        let width = (field(display, 32, 12) + 1) / (field(display, 23, 4) + 1);
        let display_height = (field(display, 44, 11) + 1) / (field(display, 27, 2) + 1);
        if width == 0 || display_height == 0 || width > 2048 || display_height > 2048 {
            return Err(GsError::Invalid(
                "display dimensions exceed supported viewport",
            ));
        }
        let surface = Surface {
            base: field(buffer, 0, 9) * 8192,
            width: field(buffer, 9, 6) * 64,
            psm: field(buffer, 15, 5) as u8,
        };
        if !matches!(surface.psm, 0 | 1 | 2 | 0xa) {
            return Err(GsError::Unsupported("scanout pixel format"));
        }
        self.validate_surface(surface)?;
        let (x0, y0) = (field(buffer, 32, 11), field(buffer, 43, 11));
        Ok((surface, width, display_height, x0, y0))
    }

    pub fn display_frame(&self) -> Result<Frame, GsError> {
        let pmode = self.hardware[0];
        let enabled = pmode & 3;
        if enabled == 0 {
            return Err(GsError::Invalid("no enabled display circuit"));
        }
        let slbg = (pmode >> 7) & 1 != 0;
        let mmod = (pmode >> 5) & 1;
        let alp = ((pmode >> 8) & 0xff) as u32;
        let bgcolor = self.hardware[0xe0 / 16] as u32 & 0x00ff_ffff;

        let primary_circuit = if enabled == 2 { 0x90 / 16 } else { 0x70 / 16 };
        let (surface1, width, display_height, x0_1, y0_1) = self.circuit_params(primary_circuit)?;

        let merge = enabled == 3 || slbg;
        let secondary = if enabled == 3 && !slbg {
            Some(self.circuit_params(0x90 / 16)?)
        } else {
            None
        };

        let (height, first_line1, stride, scanout) = if self.hardware[0x20 / 16] & 1 != 0 {
            let parity = field(self.hardware[0x1000 / 16], 13, 1);
            let read_mode = if self.hardware[0x20 / 16] & 2 != 0 {
                InterlaceMode::Frame
            } else {
                InterlaceMode::Field
            };
            let alternating = read_mode == InterlaceMode::Field;
            (
                (display_height + 1 - parity) / 2,
                y0_1 + if alternating { parity } else { 0 },
                if alternating { 2 } else { 1 },
                Scanout::Interlaced {
                    field: if parity == 0 {
                        FieldParity::Even
                    } else {
                        FieldParity::Odd
                    },
                    read_mode,
                    source_height: if alternating {
                        display_height
                    } else {
                        display_height.div_ceil(2)
                    },
                    display_height,
                },
            )
        } else {
            (display_height, y0_1, 1, Scanout::Progressive)
        };

        let (first_line2, surface2, x0_2, width2, height2) =
            if let Some((surf2, w2, dh2, x0_2, y0_2)) = secondary {
                let parity = field(self.hardware[0x1000 / 16], 13, 1);
                let alternating =
                    (self.hardware[0x20 / 16] & 1 != 0) && (self.hardware[0x20 / 16] & 2 == 0);
                let h2 = if self.hardware[0x20 / 16] & 1 != 0 {
                    (dh2 + 1 - parity) / 2
                } else {
                    dh2
                };
                (
                    y0_2 + if alternating { parity } else { 0 },
                    Some(surf2),
                    x0_2,
                    w2,
                    h2,
                )
            } else {
                (0, None, 0, 0, 0)
            };

        // A fixed opaque layer still requires valid circuit registers,
        // but the second layer cannot affect its output.
        let merge = merge && !(mmod == 1 && alp == 255);
        let mut pixels = vec![0; (width * height) as usize];
        let mut behind = if merge {
            vec![bgcolor; width as usize]
        } else {
            Vec::new()
        };
        for (y, row) in pixels.chunks_exact_mut(width as usize).enumerate() {
            let y = y as u32;
            surface1.scanline(&self.vram, x0_1, first_line1 + y * stride, row, !merge);
            if !merge {
                continue;
            }
            if let Some(surface) = surface2 {
                if y < height2 {
                    let visible = width.min(width2) as usize;
                    surface.scanline(
                        &self.vram,
                        x0_2,
                        first_line2 + y * stride,
                        &mut behind[..visible],
                        true,
                    );
                } else if y == height2 {
                    // Below the second circuit's last line only the background remains.
                    behind.fill(bgcolor);
                }
            }
            for (dst, &c2) in row.iter_mut().zip(&behind) {
                let c1 = *dst;
                let alpha = if mmod == 0 { c1 >> 24 } else { alp };
                let blend = |shift: u32| {
                    let a = (c1 >> shift) & 255;
                    let b = (c2 >> shift) & 255;
                    (a * alpha + b * (255 - alpha) + 127) / 255
                };
                *dst = blend(0) | (blend(8) << 8) | (blend(16) << 16) | 0xff00_0000;
            }
        }
        Ok(Frame {
            width,
            height,
            pixels,
            scanout,
        })
    }
}
