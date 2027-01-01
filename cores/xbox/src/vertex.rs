//! Vertex attribute formats: how the NV2A reads one attribute of a vertex from memory.
//!
//! `SET_VERTEX_DATA_ARRAY_FORMAT` (sixteen words, one per attribute) holds the component type in
//! bits 0..3, the number of components in bits 4..7 (0 turns the array off) and the stride in
//! bytes in bits 8..31. Components the array does not have read as 0, except the fourth, which
//! reads as 1.
//!
//! Format semantics: xemu `hw/xbox/nv2a/pgraph/pgraph.c` (SET_VERTEX_DATA_ARRAY_FORMAT) and its
//! vertex shader prelude for the compressed type. This is an independent implementation of them.

use crate::xvs::Vec4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Unsigned bytes in Direct3D's color order (blue, green, red, alpha), normalised to 0..1.
    UbD3d,
    /// Signed 16-bit integers normalised to -1..1.
    S1,
    /// 32-bit floats.
    F,
    /// Unsigned bytes in memory order, normalised to 0..1.
    UbOgl,
    /// Signed 16-bit integers as they are.
    S32k,
    /// Three signed normalised components packed in 32 bits (11, 11 and 10 bits): a normal.
    Cmp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub kind: Kind,
    /// Components (1 to 4; the compressed type has 1 element of 3 components).
    pub size: u32,
    /// Bytes from one vertex's attribute to the next vertex's.
    pub stride: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    UnknownType(u32),
    /// A component count the type does not have.
    Size { kind: Kind, size: u32 },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "vertex format {self:?}")
    }
}
impl std::error::Error for Error {}

impl Format {
    /// The format a `SET_VERTEX_DATA_ARRAY_FORMAT` word describes; None when the array is off.
    pub fn from_word(word: u32) -> Result<Option<Self>, Error> {
        let size = (word >> 4) & 15;
        if size == 0 {
            return Ok(None);
        }
        let kind = match word & 15 {
            0 => Kind::UbD3d,
            1 => Kind::S1,
            2 => Kind::F,
            4 => Kind::UbOgl,
            5 => Kind::S32k,
            6 => Kind::Cmp,
            other => return Err(Error::UnknownType(other)),
        };
        let allowed = match kind {
            Kind::UbD3d => size == 4,
            Kind::Cmp => size == 1,
            _ => (1..=4).contains(&size),
        };
        if !allowed {
            return Err(Error::Size { kind, size });
        }
        Ok(Some(Self {
            kind,
            size,
            stride: word >> 8,
        }))
    }

    /// Bytes one vertex's attribute takes.
    pub fn bytes(&self) -> usize {
        let component = match self.kind {
            Kind::UbD3d | Kind::UbOgl => 1,
            Kind::S1 | Kind::S32k => 2,
            Kind::F | Kind::Cmp => 4,
        };
        if self.kind == Kind::Cmp {
            4
        } else {
            component * self.size as usize
        }
    }

    /// The attribute in `bytes` (at least `self.bytes()` of them) as four floats.
    pub fn decode(&self, bytes: &[u8]) -> Vec4 {
        let mut out = [0.0, 0.0, 0.0, 1.0];
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        match self.kind {
            Kind::F => {
                for (i, component) in out.iter_mut().enumerate().take(self.size as usize) {
                    *component = f32::from_bits(word(4 * i));
                }
            }
            Kind::UbD3d => {
                // memory order blue, green, red, alpha
                out = [
                    f32::from(bytes[2]) / 255.0,
                    f32::from(bytes[1]) / 255.0,
                    f32::from(bytes[0]) / 255.0,
                    f32::from(bytes[3]) / 255.0,
                ];
            }
            Kind::UbOgl => {
                for (i, component) in out.iter_mut().enumerate().take(self.size as usize) {
                    *component = f32::from(bytes[i]) / 255.0;
                }
            }
            Kind::S1 | Kind::S32k => {
                for (i, component) in out.iter_mut().enumerate().take(self.size as usize) {
                    let value = f32::from(i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]));
                    *component = if self.kind == Kind::S1 {
                        (value / 32767.0).max(-1.0)
                    } else {
                        value
                    };
                }
            }
            Kind::Cmp => {
                let packed = word(0) as i32;
                // Sign-extend each field: shift it to the top, then arithmetic-shift down.
                let x = (packed << 21) >> 21;
                let y = (packed << 10) >> 21;
                let z = packed >> 22;
                out = [x as f32 / 1023.0, y as f32 / 1023.0, z as f32 / 511.0, 1.0];
            }
        }
        out
    }
}
