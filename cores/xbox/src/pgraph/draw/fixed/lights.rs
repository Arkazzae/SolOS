//! Front material and directional lights. Kelvin receives pre-multiplied
//! colors for material sources. Vertex sources instead modulate the light
//! colors with the selected primary or secondary vertex attribute.

use super::{Error, Registers, Vec3, Vec4, dot, unit, vector, xyz};

struct Directional {
    direction: Vec3,
    half: Vec3,
    ambient: Vec3,
    diffuse: Vec3,
    specular: Vec3,
}

pub(super) struct Lighting {
    enabled: bool,
    specular: bool,
    separate: bool,
    keep_alpha: bool,
    eye: Option<Vec4>,
    sources: [u32; 4],
    scene: Vec3,
    emission: Vec3,
    alpha: f32,
    power: Vec3,
    lights: Vec<Directional>,
}

impl Lighting {
    pub(super) fn new(r: &Registers) -> Result<Self, Error> {
        let control = r.get(0x0294);
        let enabled = r.get(0x0314) != 0;
        let sources = std::array::from_fn(|i| (r.get(0x0298) >> (2 * i)) & 3);
        if r.get(0x17c4) != 0 {
            return Err(Error::Unsupported("two-sided vertex lighting"));
        }
        let mut lights = Vec::new();
        if enabled {
            if sources.contains(&3) {
                return Err(Error::Unsupported("material color source"));
            }
            for i in 0..8 {
                match (r.get(0x03bc) >> (2 * i)) & 3 {
                    0 => continue,
                    1 => (),
                    _ => return Err(Error::Unsupported("positional vertex light")),
                }
                let base = 0x1000 + 0x80 * i;
                lights.push(Directional {
                    direction: unit(vector(r, base + 0x34)),
                    half: vector(r, base + 0x28),
                    ambient: vector(r, base),
                    diffuse: vector(r, base + 0x0c),
                    specular: vector(r, base + 0x18),
                });
            }
        }
        Ok(Self {
            enabled,
            specular: r.get(0x03b8) != 0,
            separate: control & 1 != 0,
            keep_alpha: control & (1 << 17) != 0,
            eye: (control & (1 << 16) != 0).then(|| vector(r, 0x0a50)),
            sources,
            scene: vector(r, 0x0a10),
            emission: vector(r, 0x03a8),
            alpha: r.float(0x03b4),
            power: vector(r, 0x09e0),
            lights,
        })
    }

    pub(super) fn needs_eye(&self) -> bool {
        self.specular && self.eye.is_some() && self.needs_normal()
    }

    pub(super) fn needs_normal(&self) -> bool {
        !self.lights.is_empty()
    }

    /// The power term is a rational approximation configured with three
    /// method words, not a scalar shininess exponent.
    fn highlight(&self, cosine: f32) -> f32 {
        let [l, m, n] = self.power;
        let divisor = m * cosine + n;
        if cosine <= -l || divisor < 0.0 {
            0.0
        } else if divisor == 0.0 {
            1.0
        } else {
            ((cosine + l) / divisor).clamp(0.0, 10000.0)
        }
    }

    pub(super) fn shade(&self, input: &[Vec4; 16], eye: Vec4, normal: Vec3) -> (Vec4, Vec4) {
        let mut primary = input[3];
        let mut secondary = input[4];
        if self.enabled {
            let [emission, ambient, diffuse, specular] = self.sources;
            let source = |kind| match kind {
                0 => [1.0; 4],
                1 => input[3],
                _ => input[4],
            };
            let tint = source(diffuse);
            primary[3] = if diffuse == 0 { self.alpha } else { tint[3] };
            secondary[..3].fill(0.0);
            let ambient_tint = source(ambient);
            let specular_tint = source(specular);
            let glow = source(emission);
            // The scene register combines whichever terms use the material.
            // If both terms come from vertices the emissive color is direct.
            for c in 0..3 {
                primary[c] = match (emission, ambient) {
                    (0, 0) => self.scene[c],
                    (_, 0) => self.scene[c] + self.emission[c] * glow[c],
                    (0, _) => self.scene[c] + self.emission[c] * ambient_tint[c],
                    _ => glow[c] + self.emission[c] * ambient_tint[c],
                };
            }
            let viewer = self.eye.map(|p| unit(std::array::from_fn(|c| {
                p[c] / p[3] - eye[c] / eye[3]
            })));
            for light in &self.lights {
                let intensity = dot(normal, light.direction).max(0.0);
                let highlight = if self.specular && intensity > 0.0 {
                    let half = match viewer {
                        Some(view) => unit(std::array::from_fn(|i| light.direction[i] + view[i])),
                        None => light.half,
                    };
                    self.highlight(dot(normal, half).max(0.0))
                } else {
                    0.0
                };
                for c in 0..3 {
                    primary[c] += ambient_tint[c] * light.ambient[c]
                        + tint[c] * light.diffuse[c] * intensity;
                    secondary[c] += specular_tint[c] * light.specular[c] * highlight;
                }
            }
            if self.specular && !self.separate {
                for (p, s) in primary.iter_mut().zip(xyz(secondary)) {
                    *p += s;
                }
                secondary = input[4];
            }
        }
        if !self.specular {
            secondary = [0.0, 0.0, 0.0, 1.0];
        } else if !self.keep_alpha {
            secondary[3] = 1.0;
        }
        let clamp = |v: f32| v.clamp(0.0, 1.0);
        (primary.map(clamp), secondary.map(clamp))
    }
}
