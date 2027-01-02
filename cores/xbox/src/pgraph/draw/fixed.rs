//! NV097's fixed vertex path. Registers are described in nxdk pbkit/nv_regs.h.
//! Matrix conventions, skin weights and light/texgen semantics were checked
//! against xemu's pgraph/glsl/vsh-ff.c. All state is resolved once per draw.

use super::{Error, Registers, State, Vec4, Vertex, fog::Fog};

mod clip;
mod lights;
mod texture;

#[cfg(test)]
mod tests;

type Vec3 = [f32; 3];
type Matrix = [Vec4; 4];

fn xyz(v: Vec4) -> Vec3 {
    [v[0], v[1], v[2]]
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn dot4(a: Vec4, b: Vec4) -> f32 {
    dot(xyz(a), xyz(b)) + a[3] * b[3]
}

fn unit(v: Vec3) -> Vec3 {
    let len = dot(v, v).sqrt();
    if len == 0.0 { v } else { v.map(|c| c / len) }
}

fn vector<const N: usize>(r: &Registers, base: u16) -> [f32; N] {
    std::array::from_fn(|i| r.float(base + 4 * i as u16))
}

/// Each group of four consecutive method words gives one output component.
fn matrix<const N: usize>(r: &Registers, base: u16, name: &'static str) -> Result<[Vec4; N], Error> {
    let mut m = [[0.0; 4]; N];
    for (i, element) in m.iter_mut().flatten().enumerate() {
        let bits = r.0.get(&(base + 4 * i as u16)).ok_or(Error::MissingState(name))?;
        *element = f32::from_bits(*bits);
    }
    Ok(m)
}

struct Model {
    view: Matrix,
    normal: [Vec4; 3],
}

struct Skin {
    models: Vec<Model>,
    generated: bool,
    normalize: bool,
}

impl Skin {
    fn new(r: &Registers, needs_eye: bool, needs_normal: bool) -> Result<Self, Error> {
        let mode = r.get(0x0328);
        let count = match mode {
            0 => usize::from(needs_eye || needs_normal),
            1..=6 => 2 + (mode as usize - 1) / 2,
            _ => return Err(Error::Unsupported("vertex skin mode")),
        };
        let mut models = Vec::with_capacity(count);
        for i in 0..count {
            let offset = i as u16 * 0x40;
            models.push(Model {
                view: if needs_eye || mode != 0 {
                    matrix(r, 0x0480 + offset, "model-view matrix")?
                } else {
                    [[0.0; 4]; 4]
                },
                normal: if needs_normal {
                    matrix(r, 0x0580 + offset, "inverse model-view matrix")?
                } else {
                    [[0.0; 4]; 3]
                },
            });
        }
        Ok(Self {
            models,
            generated: mode & 1 != 0,
            normalize: r.get(0x03a4) != 0,
        })
    }

    fn apply(&self, input: &[Vec4; 16]) -> (Vec4, Vec3) {
        let mut eye = [0.0; 4];
        let mut normal = [0.0; 3];
        let mut remaining = 1.0;
        for (i, model) in self.models.iter().enumerate() {
            // The G modes store one fewer weight and generate the remainder.
            let weight = if self.models.len() == 1 || (self.generated && i + 1 == self.models.len()) {
                remaining
            } else {
                remaining -= input[1][i];
                input[1][i]
            };
            for (c, row) in eye.iter_mut().zip(model.view) {
                *c += weight * dot4(row, input[0]);
            }
            for (c, row) in normal.iter_mut().zip(model.normal) {
                *c += weight * dot(xyz(row), xyz(input[2]));
            }
        }
        (eye, if self.normalize { unit(normal) } else { normal })
    }
}

/// Distance attenuation uses the eye-space position and the range and
/// bias prepared by the guest. The point-size register has three fraction bits.
fn point_size(params: [f32; 8], eye: Vec4) -> f32 {
    let [a, b, c, range, _, _, bias, min] = params;
    let d = dot4(eye, eye).sqrt();
    let scale = (a + b * d + c * d * d).sqrt().recip() + bias;
    min + range * scale.max(0.0).min(1.0)
}

/// The composite already contains the viewport scale. In unskinned draws
/// it also includes model-view. Keep homogeneous coordinates until clipping.
pub(super) fn transform(
    state: &State,
    primitive: u32,
    attributes: &[[Vec4; 16]],
) -> Result<(u32, Vec<Vertex>), Error> {
    let r = Registers(&state.latch);
    let composite: Matrix = matrix(&r, 0x0680, "composite matrix")?;
    let fog = Fog::new(state)?;
    let lights = lights::Lighting::new(&r)?;
    let texture = texture::Texgen::new(&r)?;
    let eye_fog = r.get(0x02a4) != 0 && matches!(r.get(0x02a0), 1..=3);
    let points = (primitive == 1 && r.get(0x0318) != 0).then(|| vector(&r, 0x0a30));
    let skin = Skin::new(
        &r,
        eye_fog || points.is_some() || lights.needs_eye() || texture.needs_eye(),
        lights.needs_normal() || texture.needs_normal(),
    )?;
    let vertices = attributes.iter().map(|input| {
        let (eye, normal) = skin.apply(input);
        let point = if skin.models.len() > 1 { eye } else { input[0] };
        let (diffuse, specular) = lights.shade(input, eye, normal);
        Vertex {
            position: composite.map(|row| dot4(row, point)),
            point_size: points.map_or(0.0, |params| point_size(params, eye)),
            diffuse,
            specular,
            fog: fog.fixed(input, eye),
            textures: texture.generate(input, eye, normal),
        }
    }).collect();
    clip::project(&r, primitive, vertices)
}
