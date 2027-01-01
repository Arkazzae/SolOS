//! The current vertex attribute values: what the immediate-mode methods write (`SET_VERTEX3F`,
//! `SET_DIFFUSE_COLOR4UB`, `SET_VERTEX_DATA4F_M`, ...), which a vertex takes for each attribute
//! that has no array, and which an immediate-mode vertex is made of. Writing the last word of
//! attribute 0 (the position) completes a vertex.
//!
//! Attribute numbers: 0 position, 1 weight, 2 normal, 3 diffuse, 4 specular, 5 fog, 6 point size,
//! 7 and 8 back colors, 9 to 12 texture coordinates. Which words write which components, and what
//! the unwritten components become: xemu `hw/xbox/nv2a/pgraph/pgraph.c` (`SET_VERTEX3F` and the
//! methods around it); this is an independent implementation of them.

use crate::xvs::Vec4;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Current(pub [Vec4; 16]);

impl Default for Current {
    fn default() -> Self {
        let mut values = [[0.0, 0.0, 0.0, 1.0]; 16];
        // A vertex with no color is white.
        values[3] = [1.0; 4];
        values[4] = [0.0; 4];
        Self(values)
    }
}

/// How a word becomes components.
#[derive(Clone, Copy)]
enum Form {
    /// One float into component `word`; `fill` says whether the components past the written
    /// ones are set (z = 0 and w = 1 for texture coordinates, w = 1 for three-component forms).
    Float { components: usize, fill: Fill },
    /// Two signed 16-bit integers a word, as they are, into components 2 * word and 2 * word + 1.
    Shorts { fill: Fill },
    /// The same, divided by 32767 (a normal), at least -1.
    NormalShorts,
    /// Four unsigned bytes, each over 255, from the lowest byte up.
    Bytes,
}

#[derive(Clone, Copy, PartialEq)]
enum Fill {
    /// The unwritten components keep their values.
    Keep,
    /// w = 1.
    W,
    /// z = 0 and w = 1.
    ZW,
}

/// The method's attribute, the word within its vector and its form: None for any other method.
fn decode(method: u16) -> Option<(usize, usize, Form)> {
    use Fill::*;
    let f = |components, fill| Form::Float { components, fill };
    let words = |base: u16, count: u16, attribute: usize, form: Form| {
        (base..base + 4 * count)
            .contains(&method)
            .then(|| (attribute, usize::from((method - base) / 4), form))
    };
    words(0x1500, 3, 0, f(3, W))
        .or_else(|| words(0x1518, 4, 0, f(4, Keep)))
        .or_else(|| words(0x1530, 3, 2, f(3, Keep)))
        .or_else(|| words(0x1540, 2, 2, Form::NormalShorts))
        .or_else(|| words(0x1550, 4, 3, f(4, Keep)))
        .or_else(|| words(0x1560, 3, 3, f(3, W)))
        .or_else(|| words(0x156c, 1, 3, Form::Bytes))
        .or_else(|| words(0x1570, 4, 4, f(4, Keep)))
        .or_else(|| words(0x1580, 3, 4, f(3, W)))
        .or_else(|| words(0x158c, 1, 4, Form::Bytes))
        // texture coordinates: 2 floats, 2 shorts, 4 floats, 4 shorts for each of four sets
        .or_else(|| (0..4).find_map(|set| {
            let base = [0x1590u16, 0x15b8, 0x15e0, 0x1608][set];
            let attribute = 9 + set;
            words(base, 2, attribute, f(2, ZW))
                .or_else(|| words(base + 8, 1, attribute, Form::Shorts { fill: ZW }))
                .or_else(|| words(base + 0x10, 4, attribute, f(4, Keep)))
                .or_else(|| words(base + 0x20, 2, attribute, Form::Shorts { fill: Keep }))
        }))
        .or_else(|| words(0x1698, 1, 5, f(1, Keep)))
        .or_else(|| words(0x169c, 1, 1, f(1, Keep)))
        .or_else(|| words(0x16a0, 2, 1, f(2, ZW)))
        .or_else(|| words(0x16b0, 3, 1, f(3, W)))
        .or_else(|| words(0x16c0, 4, 1, f(4, Keep)))
        // the vertex-data methods, by attribute
        .or_else(|| (0x1880..0x1900).contains(&method).then(|| {
            let index = usize::from((method - 0x1880) / 4);
            (index / 2, index % 2, f(2, ZW))
        }))
        .or_else(|| (0x1900..0x1940).contains(&method).then(|| {
            (usize::from((method - 0x1900) / 4), 0, Form::Shorts { fill: ZW })
        }))
        .or_else(|| (0x1940..0x1980).contains(&method).then(|| {
            (usize::from((method - 0x1940) / 4), 0, Form::Bytes)
        }))
        .or_else(|| (0x1980..0x1a00).contains(&method).then(|| {
            let index = usize::from((method - 0x1980) / 4);
            (index / 2, index % 2, Form::Shorts { fill: Keep })
        }))
        .or_else(|| (0x1a00..0x1b00).contains(&method).then(|| {
            let index = usize::from((method - 0x1a00) / 4);
            (index / 4, index % 4, f(4, Keep))
        }))
}

impl Current {
    /// Applies an attribute method. None when `method` is not one; otherwise whether the write
    /// completed an immediate-mode vertex (the last word of attribute 0's vector).
    pub(super) fn set(&mut self, method: u16, parameter: u32) -> Option<bool> {
        let (attribute, word, form) = decode(method)?;
        let value = &mut self.0[attribute];
        let fill = |value: &mut Vec4, written: usize, fill: Fill| match fill {
            Fill::Keep => {}
            Fill::W => value[3] = 1.0,
            Fill::ZW => {
                if written <= 2 {
                    value[2] = 0.0;
                }
                value[3] = 1.0;
            }
        };
        let done = match form {
            Form::Float { components, fill: how } => {
                match method {
                    // SET_FOG_COORD repeats its value in all four components
                    0x1698 => *value = [f32::from_bits(parameter); 4],
                    // SET_WEIGHT1F
                    0x169c => *value = [f32::from_bits(parameter), 0.0, 0.0, 1.0],
                    _ => value[word] = f32::from_bits(parameter),
                }
                fill(value, components, how);
                word == components - 1
            }
            Form::Shorts { fill: how } => {
                value[2 * word] = f32::from(parameter as u16 as i16);
                value[2 * word + 1] = f32::from((parameter >> 16) as u16 as i16);
                fill(value, 2, how);
                // 2S completes at its single word, 4S_M at the second word
                word == 1 || (0x1900..0x1940).contains(&method)
            }
            Form::NormalShorts => {
                let normal = |v: u16| (f32::from(v as i16) / 32767.0).max(-1.0);
                value[2 * word] = normal(parameter as u16);
                value[2 * word + 1] = normal((parameter >> 16) as u16);
                false
            }
            Form::Bytes => {
                *value = std::array::from_fn(|i| ((parameter >> (8 * i)) & 0xff) as f32 / 255.0);
                true
            }
        };
        Some(done && attribute == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(v: f32) -> u32 {
        v.to_bits()
    }

    #[test]
    fn immediate_positions_complete_on_their_last_word() {
        let mut c = Current::default();
        assert_eq!(c.set(0x1500, bits(1.0)), Some(false));
        assert_eq!(c.set(0x1504, bits(2.0)), Some(false));
        assert_eq!(c.set(0x1508, bits(3.0)), Some(true));
        // SET_VERTEX3F makes w = 1
        assert_eq!(c.0[0], [1.0, 2.0, 3.0, 1.0]);
        for (i, method) in [0x1518u16, 0x151c, 0x1520, 0x1524].into_iter().enumerate() {
            assert_eq!(c.set(method, bits(i as f32 + 5.0)), Some(i == 3));
        }
        assert_eq!(c.0[0], [5.0, 6.0, 7.0, 8.0]);
        // vertex-data methods of attribute 0, and other attributes never complete a vertex
        assert_eq!(c.set(0x1a0c, bits(9.0)), Some(true));
        assert_eq!(c.set(0x1a1c, bits(9.0)), Some(false));
        assert_eq!(c.set(0x1884, bits(9.0)), Some(true));
        assert_eq!(c.set(0x1900, 0x0002_0001), Some(true));
        assert_eq!(c.0[0], [1.0, 2.0, 0.0, 1.0]);
        assert_eq!(c.set(0x1940, 0xff00_80ff), Some(true));
        assert_eq!(c.set(0x1500 - 4, 0), None);
    }

    #[test]
    fn colors_normals_and_texture_coordinates_land_in_their_attributes() {
        let mut c = Current::default();
        // 4UB: the lowest byte is the first component.
        assert_eq!(c.set(0x156c, 0x8040_20ff), Some(false));
        assert_eq!(c.0[3], [1.0, 32.0 / 255.0, 64.0 / 255.0, 128.0 / 255.0]);
        // three floats set w to 1; four floats leave w alone until written
        c.set(0x1560, bits(0.25));
        c.set(0x1564, bits(0.5));
        c.set(0x1568, bits(0.75));
        assert_eq!(c.0[3], [0.25, 0.5, 0.75, 1.0]);
        // texture coordinate sets: 2F fills z = 0, w = 1
        c.0[10] = [9.0; 4];
        c.set(0x15b8, bits(0.5));
        c.set(0x15bc, bits(0.25));
        assert_eq!(c.0[10], [0.5, 0.25, 0.0, 1.0]);
        // 2S: shorts as they are; 4F of set 0 writes component by component
        c.set(0x1598, 0xfffe_0003);
        assert_eq!(c.0[9], [3.0, -2.0, 0.0, 1.0]);
        c.set(0x15a0 + 12, bits(7.0));
        assert_eq!(c.0[9][3], 7.0);
        // normals: 3F component by component, 3S normalised
        c.set(0x1530, bits(1.0));
        assert_eq!(c.0[2][0], 1.0);
        c.set(0x1540, 0x8000_7fff);
        assert_eq!((c.0[2][0], c.0[2][1]), (1.0, -1.0));
        // fog repeats its value, weight 1F fills (v, 0, 0, 1)
        c.set(0x1698, bits(0.5));
        assert_eq!(c.0[5], [0.5; 4]);
        c.set(0x169c, bits(0.5));
        assert_eq!(c.0[1], [0.5, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn other_methods_are_not_attributes() {
        let mut c = Current::default();
        for method in [0x1100, 0x14fc, 0x1b00, 0x1b04, 0x17fc, 0x1800, 0x1b00, 0x1ea4] {
            assert_eq!(c.set(method, 0), None, "{method:#x}");
        }
    }
}
