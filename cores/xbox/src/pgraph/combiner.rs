//! The register combiners: how Kelvin turns a fragment's interpolated colors and its texture
//! samples into the color it writes.
//!
//! Up to eight general stages each combine four inputs A, B, C, D from the registers into
//! AB = A * B (or their dot product), CD = C * D and AB + CD (or one of AB and CD picked by the
//! low bit or the top bit of r0's alpha), scale or bias the results and write them to registers.
//! The RGB and the alpha halves of a stage have their own words. A final combiner then makes
//! `D + A * B + (1 - A) * C` from seven inputs (A to D, E, F, G) and takes the alpha from G.
//!
//! The words are: per stage, the RGB inputs (0x0ac0 + 4 * stage), the alpha inputs (0x0260 + ...),
//! the RGB outputs (0x1e40 + ...) and the alpha outputs (0x0aa0 + ...), the two constants of the
//! stage (0x0a60 and 0x0a80 + ...); the control word at 0x1e60 (stage count in the low byte, mux
//! and per-stage-constant flags above), the final combiner's words at 0x0288 and 0x028c, and its
//! constants at 0x1e20 and 0x1e24.
//!
//! Semantics: xemu `hw/xbox/nv2a/pgraph/glsl/psh.c` and `psh_regs.h`, and NV_register_combiners.
//! This is an independent implementation of them.

use crate::xvs::Vec4;
use std::collections::BTreeMap;

/// The register numbers an input or output byte names.
mod register {
    pub const ZERO: usize = 0;
    pub const C0: usize = 1;
    pub const C1: usize = 2;
    pub const FOG: usize = 3;
    pub const V0: usize = 4;
    pub const V1: usize = 5;
    pub const T0: usize = 8;
    pub const R0: usize = 12;
    pub const V1R0_SUM: usize = 14;
    pub const EF_PRODUCT: usize = 15;
}

/// What a fragment brings to the combiners.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Inputs {
    pub diffuse: Vec4,
    pub specular: Vec4,
    /// The fog color with the fragment's fog factor as alpha.
    pub fog: Vec4,
    /// The four texture stages' samples (zeros for a stage that is off).
    pub textures: [Vec4; 4],
    /// Whether texture stage 0 is on: r0's alpha starts as its alpha, or as 1.
    pub texture0: bool,
}

/// An ARGB word as red, green, blue, alpha in 0..1.
fn argb(word: u32) -> Vec4 {
    [
        ((word >> 16) & 0xff) as f32 / 255.0,
        ((word >> 8) & 0xff) as f32 / 255.0,
        (word & 0xff) as f32 / 255.0,
        (word >> 24) as f32 / 255.0,
    ]
}

#[derive(Clone, Debug)]
pub(super) struct Combiner {
    simple: Option<SingleStage>,
    stages: usize,
    flags: u32,
    rgb_inputs: [u32; 8],
    alpha_inputs: [u32; 8],
    rgb_outputs: [u32; 8],
    alpha_outputs: [u32; 8],
    c0: [Vec4; 9],
    c1: [Vec4; 9],
    final_0: u32,
    final_1: u32,
}

/// One texture modulated by diffuse color, with optional pass-through
/// of either texture RGB or diffuse alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SingleStage {
    Modulate,
    TextureRgb,
    DiffuseAlpha,
}

impl Combiner {
    /// Texture RGB and alpha when the interpolated diffuse alpha is one.
    pub(super) fn texture_rgb(&self) -> bool {
        self.simple == Some(SingleStage::TextureRgb)
    }

    pub(super) fn modulates_texture(&self) -> bool {
        self.simple == Some(SingleStage::Modulate)
    }

    pub(super) fn new(latch: &BTreeMap<u16, u32>) -> Self {
        let reg = |method: u16| latch.get(&method).copied().unwrap_or(0);
        let control = reg(0x1e60);
        let stages = ((control & 0xff) as usize).min(8);
        let word = |base: u16| std::array::from_fn(|i| reg(base + 4 * i as u16));
        let mut c0: [Vec4; 9] = [[0.0; 4]; 9];
        let mut c1: [Vec4; 9] = [[0.0; 4]; 9];
        for i in 0..8 {
            c0[i] = argb(reg(0x0a60 + 4 * i as u16));
            c1[i] = argb(reg(0x0a80 + 4 * i as u16));
        }
        // The final combiner has its own pair.
        c0[8] = argb(reg(0x1e20));
        c1[8] = argb(reg(0x1e24));
        let mut combiner = Self {
            simple: None,
            stages,
            flags: control >> 8,
            rgb_inputs: word(0x0ac0),
            alpha_inputs: word(0x0260),
            rgb_outputs: word(0x1e40),
            alpha_outputs: word(0x0aa0),
            c0,
            c1,
            final_0: reg(0x0288),
            final_1: reg(0x028c),
        };
        // Both halves write AB + CD to r0 with no dot, mux or scaling,
        // and the final combiner passes r0 through as D and G.
        if stages == 1
            && combiner.rgb_outputs[0] == 0xc00
            && combiner.alpha_outputs[0] == 0xc00
            && combiner.final_0 == 0x0c
            && combiner.final_1 == 0x1c80
        {
            combiner.simple = match (combiner.rgb_inputs[0], combiner.alpha_inputs[0]) {
                (0x0804_0000, 0x1814_0000) => Some(SingleStage::Modulate),
                (0x0000_2008, 0x1814_0000) => Some(SingleStage::TextureRgb),
                (0x0804_0000, 0x0000_2014) => Some(SingleStage::DiffuseAlpha),
                _ => None,
            };
        }
        combiner
    }

    /// The color of a fragment: the stages, then the final combiner.
    pub(super) fn run(&self, inputs: &Inputs) -> Vec4 {
        if let Some(simple) = self.simple {
            return std::array::from_fn(|i| {
                let t = if i == 3 && simple == SingleStage::DiffuseAlpha {
                    1.0
                } else {
                    inputs.textures[0][i].max(0.0)
                };
                let d = if i != 3 && simple == SingleStage::TextureRgb {
                    1.0
                } else {
                    inputs.diffuse[i].max(0.0)
                };
                // Preserve both the stage clamp and the final unsigned
                // mapping, including non-finite vertex inputs.
                (t * d).clamp(-1.0, 1.0).max(0.0)
            });
        }
        self.run_general(inputs)
    }

    fn run_general(&self, inputs: &Inputs) -> Vec4 {
        let mut r = [[0.0f32; 4]; 16];
        r[register::FOG] = inputs.fog;
        r[register::V0] = inputs.diffuse;
        r[register::V1] = inputs.specular;
        r[register::T0..register::T0 + 4].copy_from_slice(&inputs.textures);
        r[register::R0][3] = if inputs.texture0 { inputs.textures[0][3] } else { 1.0 };
        for stage in 0..self.stages {
            // c0 and c1 are the same in every stage unless the flags say they are unique.
            r[register::C0] = self.c0[if self.flags & 0x10 != 0 { stage } else { 0 }];
            r[register::C1] = self.c1[if self.flags & 0x100 != 0 { stage } else { 0 }];
            self.stage(&mut r, stage);
        }
        if self.final_0 == 0 && self.final_1 == 0 {
            return r[register::R0];
        }
        r[register::C0] = self.c0[8];
        r[register::C1] = self.c1[8];
        self.final_stage(&r)
    }

    /// One general stage: RGB, then alpha, each reading the registers as they were before it.
    fn stage(&self, r: &mut [Vec4; 16], stage: usize) {
        let before = *r;
        let mux_on_msb = self.flags & 1 != 0;
        let mux_high = if mux_on_msb {
            before[register::R0][3] >= 0.5
        } else {
            (before[register::R0][3] * 255.0) as u32 & 1 == 1
        };
        let rgb = [self.rgb_inputs[stage], self.rgb_outputs[stage]];
        let alpha = [self.alpha_inputs[stage], self.alpha_outputs[stage]];
        // RGB: three components per input.
        let (ab, cd, sum) = {
            let input = |shift: u32| rgb_input(&before, (rgb[0] >> shift) & 0xff);
            let (a, b, c, d) = (input(24), input(16), input(8), input(0));
            let out = rgb[1];
            let product = |x: [f32; 3], y: [f32; 3], dot: bool| -> [f32; 3] {
                if dot {
                    [x[0] * y[0] + x[1] * y[1] + x[2] * y[2]; 3]
                } else {
                    [x[0] * y[0], x[1] * y[1], x[2] * y[2]]
                }
            };
            let ab = product(a, b, (out >> 12) & 2 != 0);
            let cd = product(c, d, (out >> 12) & 1 != 0);
            let sum = if (out >> 12) & 4 != 0 {
                if mux_high { cd } else { ab }
            } else {
                [ab[0] + cd[0], ab[1] + cd[1], ab[2] + cd[2]]
            };
            (ab, cd, sum)
        };
        let out = rgb[1];
        let mapping = (out >> 12) & 0x38;
        let write = |r: &mut [Vec4; 16], reg: usize, value: [f32; 3], blue_to_alpha: bool| {
            if reg == register::ZERO || !writable(reg) {
                return;
            }
            let mapped = value.map(|v| map_output(v, mapping).clamp(-1.0, 1.0));
            r[reg][..3].copy_from_slice(&mapped);
            if blue_to_alpha {
                r[reg][3] = mapped[2];
            }
        };
        write(r, ((out >> 4) & 0xf) as usize, ab, (out >> 12) & 0x80 != 0);
        write(r, (out & 0xf) as usize, cd, (out >> 12) & 0x40 != 0);
        write(r, ((out >> 8) & 0xf) as usize, sum, false);

        // Alpha: one component per input, from the blue or the alpha channel.
        let input = |shift: u32| alpha_input(&before, (alpha[0] >> shift) & 0xff);
        let (a, b, c, d) = (input(24), input(16), input(8), input(0));
        let out = alpha[1];
        let flags = out >> 12;
        // (No dot products on the alpha half.)
        let ab = a * b;
        let cd = c * d;
        let sum = if flags & 4 != 0 {
            if mux_high { cd } else { ab }
        } else {
            ab + cd
        };
        let mapping = flags & 0x38;
        let write = |r: &mut [Vec4; 16], reg: usize, value: f32| {
            if reg == register::ZERO || !writable(reg) {
                return;
            }
            r[reg][3] = map_output(value, mapping).clamp(-1.0, 1.0);
        };
        write(r, ((out >> 4) & 0xf) as usize, ab);
        write(r, (out & 0xf) as usize, cd);
        write(r, ((out >> 8) & 0xf) as usize, sum);
    }

    /// The final combiner: `D + A * B + (1 - A) * C` on the RGB, G as the alpha.
    fn final_stage(&self, r: &[Vec4; 16]) -> Vec4 {
        let flags = self.final_1 & 0xff;
        let mut r = *r;
        let (v1, r0) = (r[register::V1], r[register::R0]);
        let complement = |v: Vec4, on: bool| if on { [1.0 - v[0], 1.0 - v[1], 1.0 - v[2], 1.0 - v[3]] } else { v };
        let (v1, r0) = (complement(v1, flags & 0x40 != 0), complement(r0, flags & 0x20 != 0));
        let mut sum = [v1[0] + r0[0], v1[1] + r0[1], v1[2] + r0[2], 0.0];
        if flags & 0x80 != 0 {
            sum = sum.map(|v| v.clamp(0.0, 1.0));
        }
        r[register::V1R0_SUM] = sum;
        let e = rgb_input(&r, (self.final_1 >> 24) & 0xff);
        let f = rgb_input(&r, (self.final_1 >> 16) & 0xff);
        r[register::EF_PRODUCT] = [e[0] * f[0], e[1] * f[1], e[2] * f[2], 0.0];
        let input = |shift: u32| rgb_input(&r, (self.final_0 >> shift) & 0xff);
        let (a, b, c, d) = (input(24), input(16), input(8), input(0));
        let g = alpha_input(&r, (self.final_1 >> 8) & 0xff);
        let mix = |i: usize| d[i] + c[i] * (1.0 - a[i]) + b[i] * a[i];
        [mix(0), mix(1), mix(2), g]
    }
}

/// The registers a stage can write: v0, v1, t0 to t3, r0 and r1.
fn writable(register: usize) -> bool {
    matches!(register, 4 | 5 | 8..=13)
}

/// The RGB of an input byte: the register in bits 0..3, the channel in bit 4 (alpha replicated
/// when set), the mapping in bits 5..7.
fn rgb_input(r: &[Vec4; 16], byte: u32) -> [f32; 3] {
    let value = r[(byte & 0xf) as usize];
    let channels = if byte & 0x10 != 0 { [value[3]; 3] } else { [value[0], value[1], value[2]] };
    channels.map(|v| map_input(v, byte & 0xe0))
}

/// The alpha form of an input: the blue channel (bit 4 clear) or the alpha channel.
fn alpha_input(r: &[Vec4; 16], byte: u32) -> f32 {
    let value = r[(byte & 0xf) as usize];
    map_input(if byte & 0x10 != 0 { value[3] } else { value[2] }, byte & 0xe0)
}

/// The input mappings.
fn map_input(v: f32, mapping: u32) -> f32 {
    match mapping {
        0x00 => v.max(0.0),
        0x20 => 1.0 - v.clamp(0.0, 1.0),
        0x40 => 2.0 * v.max(0.0) - 1.0,
        0x60 => -2.0 * v.max(0.0) + 1.0,
        0x80 => v.max(0.0) - 0.5,
        0xa0 => -v.max(0.0) + 0.5,
        0xc0 => v,
        _ => -v,
    }
}

/// The output mappings: bias, scale.
fn map_output(v: f32, mapping: u32) -> f32 {
    match mapping {
        0x08 => v - 0.5,
        0x10 => v * 2.0,
        0x18 => (v - 0.5) * 2.0,
        0x20 => v * 4.0,
        0x30 => v / 2.0,
        _ => v,
    }
}

/// The register an input byte names, for diagnostics.
#[allow(dead_code)]
pub(super) fn describe(byte: u32) -> String {
    let register = match byte & 0xf {
        0 => "zero",
        1 => "c0",
        2 => "c1",
        3 => "fog",
        4 => "v0",
        5 => "v1",
        8 => "t0",
        9 => "t1",
        10 => "t2",
        11 => "t3",
        12 => "r0",
        13 => "r1",
        14 => "v1+r0",
        15 => "e*f",
        _ => "?",
    };
    format!("{register}.{}", if byte & 0x10 != 0 { "a" } else { "rgb" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn latch(words: &[(u16, u32)]) -> BTreeMap<u16, u32> {
        words.iter().copied().collect()
    }

    fn near(a: Vec4, b: Vec4) {
        assert!((0..4).all(|i| (a[i] - b[i]).abs() < 1e-5), "{a:?} != {b:?}");
    }

    /// Direct3D's usual one stage: texture 0 times the diffuse color, in color and alpha, then
    /// the final combiner passing r0.
    fn modulate() -> BTreeMap<u16, u32> {
        latch(&[
            (0x1e60, 1),
            (0x0ac0, 0x0804_0000),
            (0x0260, 0x1814_0000),
            (0x1e40, 0x0c00),
            (0x0aa0, 0x0c00),
            (0x0288, 0x0c),
            (0x028c, 0x1c80),
        ])
    }

    #[test]
    fn single_texture_paths_agree_with_the_register_program() {
        let values = [f32::NEG_INFINITY, -0.75, -0.0, 0.0, 0.3, 0.9, 1.0, 1.5, f32::INFINITY, f32::NAN];
        for (rgb, alpha) in [
            (0x0804_0000, 0x1814_0000),
            (0x0000_2008, 0x1814_0000),
            (0x0804_0000, 0x0000_2014),
        ] {
            let mut words = modulate();
            words.insert(0x0ac0, rgb);
            words.insert(0x0260, alpha);
            let combiner = Combiner::new(&words);
            assert!(combiner.simple.is_some());
            for d in values {
                for t in values {
                    let inputs = Inputs {
                        diffuse: [d; 4],
                        textures: [[t; 4]; 4],
                        texture0: true,
                        ..Inputs::default()
                    };
                    assert_eq!(combiner.run(&inputs), combiner.run_general(&inputs));
                }
            }
            // A different mapping on the RGB stage must leave the fast path.
            words.insert(0x1e40, 0xc00 | (0x10 << 12));
            assert!(Combiner::new(&words).simple.is_none());
        }
    }

    #[test]
    fn diffuse_alpha_stage_does_not_read_texture_alpha_or_diffuse_blue() {
        let mut words = modulate();
        words.insert(0x0260, 0x2014);
        let combiner = Combiner::new(&words);
        for byte in 0..=255 {
            let alpha = byte as f32 / 255.0;
            let inputs = Inputs {
                diffuse: [0.75, 0.5, 0.25, alpha],
                textures: [[0.5, 1.0, 0.875, 1.0 - alpha]; 4],
                texture0: true,
                ..Inputs::default()
            };
            assert_eq!(combiner.run(&inputs), [0.375, 0.5, 0.21875, alpha]);
            assert_eq!(combiner.run(&inputs), combiner.run_general(&inputs));
        }
        words.insert(0x0260, 0x2004);
        assert!(Combiner::new(&words).simple.is_none());
    }

    #[test]
    fn a_stage_multiplies_the_texture_by_the_diffuse_color() {
        let inputs = Inputs {
            diffuse: [1.0, 0.5, 0.0, 0.5],
            textures: [[0.5, 0.5, 1.0, 0.5], [0.0; 4], [0.0; 4], [0.0; 4]],
            texture0: true,
            ..Inputs::default()
        };
        near(Combiner::new(&modulate()).run(&inputs), [0.5, 0.25, 0.0, 0.25]);
    }

    #[test]
    fn input_mappings_expand_invert_and_bias() {
        // One stage computing A * 1 into r0 for each mapping of c0 = (0.5, 0.25, 0.75), final = r0.
        let c0 = 0xff80_40c0; // red 0x80, green 0x40, blue 0xc0
        let run = |mapping: u32| {
            let l = latch(&[
                (0x1e60, 1),
                (0x0a60, c0),
                (0x0ac0, (0x01 | mapping) << 24 | 0x20 << 16),
                (0x1e40, 0x00c0),
                (0x0288, 0x0c),
            ]);
            Combiner::new(&l).run(&Inputs::default())
        };
        let (r, g, b) = (128.0 / 255.0, 64.0 / 255.0, 192.0 / 255.0);
        // The final combiner's own unsigned mapping drops the negative results; it takes no
        // alpha here (G is the zero register).
        near(run(0x00), [r, g, b, 0.0]);
        near(run(0x20), [1.0 - r, 1.0 - g, 1.0 - b, 0.0]);
        near(run(0x40), [(2.0 * r - 1.0).max(0.0), 0.0, 2.0 * b - 1.0, 0.0]);
        near(run(0x80), [r - 0.5, 0.0, b - 0.5, 0.0]);
        near(run(0xa0), [(0.5 - r).max(0.0), 0.5 - g, 0.0, 0.0]);
    }

    #[test]
    fn output_scaling_doubles_halves_and_clamps_to_one() {
        let run = |flags: u32| {
            let l = latch(&[
                (0x1e60, 1),
                (0x0a60, 0xff40_4040),
                (0x0ac0, 0x0120_0000),
                (0x1e40, 0x00c0 | flags << 12),
                (0x0288, 0x0c),
            ]);
            Combiner::new(&l).run(&Inputs::default())[0]
        };
        let q = 64.0 / 255.0;
        assert!((run(0x00) - q).abs() < 1e-6);
        assert!((run(0x10) - 2.0 * q).abs() < 1e-6);
        // four times a quarter and a bit is past 1, which the stage clamps
        assert!((run(0x20) - 1.0).abs() < 1e-6);
        assert!((run(0x30) - q / 2.0).abs() < 1e-6);
        assert!((run(0x08) - 0.0).abs() < 1e-6, "bias below 0.5 is negative, then the final's identity drops it");
        assert!((run(0x18) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn a_sum_or_a_mux_picks_by_the_low_bit_of_r0s_alpha() {
        // AB = v0 * 1, CD = v1 * 1; the third output is AB + CD, or with the mux flag one of them.
        let build = |flags: u32| {
            latch(&[
                (0x1e60, 1),
                (0x0ac0, 0x0420_0520),
                (0x1e40, 0x0c00 | flags << 12),
                (0x0288, 0x0c),
            ])
        };
        let mut inputs = Inputs { diffuse: [0.2; 4], specular: [0.4; 4], ..Inputs::default() };
        near(Combiner::new(&build(0)).run(&inputs), [0.6, 0.6, 0.6, 0.0]);
        // r0.a starts as 1 with no texture: its low bit is set, so the mux takes CD.
        near(Combiner::new(&build(4)).run(&inputs), [0.4, 0.4, 0.4, 0.0]);
        // With a texture its alpha is the starting r0.a: 0 selects AB.
        inputs.texture0 = true;
        inputs.textures[0] = [0.0; 4];
        near(Combiner::new(&build(4)).run(&inputs), [0.2, 0.2, 0.2, 0.0]);
    }

    #[test]
    fn the_final_combiner_mixes_b_and_c_by_a_and_adds_d() {
        // D + A * B + (1 - A) * C with A = v0, B = v1, C = fog, D = zero; alpha from G = fog.a.
        let l = latch(&[(0x0288, 0x0405_0300), (0x028c, 0x0000_1c00)]);
        let inputs = Inputs {
            diffuse: [0.25, 1.0, 0.0, 0.0],
            specular: [1.0, 0.5, 0.5, 0.0],
            fog: [0.0, 0.0, 1.0, 0.75],
            ..Inputs::default()
        };
        let c = Combiner::new(&l);
        // G is r0.a here (0x1c = r0 alpha), which is 1 without a texture.
        near(c.run(&inputs), [0.25, 0.5, 1.0, 1.0]);
    }

    #[test]
    fn the_final_combiners_sum_register_is_v1_plus_r0() {
        // A = zero, B = zero, C = zero, D = V1R0_SUM (0x0e): the clamped sum when flag 0x80 is set.
        let l = latch(&[(0x0288, 0x0e), (0x028c, 0x1c80)]);
        let inputs = Inputs { specular: [0.75, 0.25, 0.0, 0.0], ..Inputs::default() };
        // r0 is zero (alpha 1): the sum is v1.
        near(Combiner::new(&l).run(&inputs), [0.75, 0.25, 0.0, 1.0]);
    }
}
