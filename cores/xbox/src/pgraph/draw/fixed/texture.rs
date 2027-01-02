//! Generate S/T/R/Q separately, then apply the stage's texture matrix.

use super::{Error, Matrix, Registers, Vec3, Vec4, dot, dot4, matrix, unit, vector, xyz};

enum Source {
    Eye(Vec4),
    Object(Vec4),
    Normal,
    Reflection,
    Sphere,
}

#[derive(Default)]
pub(super) struct Texgen {
    channels: Vec<(usize, usize, Source)>,
    matrices: [Option<Matrix>; 4],
    infinite: bool,
    reflection: bool,
    eye: bool,
    normal: bool,
}

impl Texgen {
    pub(super) fn new(r: &Registers) -> Result<Self, Error> {
        let mut out = Self { infinite: r.get(0x09cc) != 0, ..Self::default() };
        for stage in 0..4 {
            let base = 0x40 * stage as u16;
            if r.get(0x0420 + 4 * stage as u16) != 0 {
                out.matrices[stage] = Some(matrix(r, 0x06c0 + base, "texture matrix")?);
            }
            for channel in 0..4 {
                let slot = (4 * stage + channel) as u16;
                let plane = || vector(r, 0x0840 + 16 * slot);
                let source = match r.get(0x03c0 + 4 * slot) {
                    0 => continue,
                    0x2400 => Source::Eye(plane()),
                    0x2401 => Source::Object(plane()),
                    0x8511 if channel < 3 => Source::Normal,
                    0x8512 if channel < 3 => Source::Reflection,
                    0x2402 if channel < 2 => Source::Sphere,
                    _ => return Err(Error::Unsupported("texture coordinate generation")),
                };
                out.eye |= matches!(source, Source::Eye(_));
                out.normal |= matches!(source, Source::Normal);
                out.reflection |= matches!(source, Source::Reflection | Source::Sphere);
                out.channels.push((stage, channel, source));
            }
        }
        Ok(out)
    }

    pub(super) fn needs_eye(&self) -> bool {
        self.eye || (self.reflection && !self.infinite)
    }

    pub(super) fn needs_normal(&self) -> bool {
        self.normal || self.reflection
    }

    pub(super) fn generate(&self, input: &[Vec4; 16], eye: Vec4, normal: Vec3) -> [Vec4; 4] {
        let mut coords = [input[9], input[10], input[11], input[12]];
        let mut reflected = [0.0; 3];
        if self.reflection {
            let ray = if self.infinite { [0.0, 0.0, 1.0] } else { unit(xyz(eye)) };
            let twice = 2.0 * dot(ray, normal);
            reflected = std::array::from_fn(|i| ray[i] - twice * normal[i]);
        }
        for &(stage, component, ref source) in &self.channels {
            coords[stage][component] = match *source {
                Source::Eye(plane) => dot4(plane, eye),
                Source::Object(plane) => dot4(plane, input[0]),
                Source::Normal => normal[component],
                Source::Reflection => reflected[component],
                Source::Sphere => {
                    let [x, y, z] = reflected;
                    let mapped = unit([x, y, z + 1.0]);
                    0.5 * (mapped[component] + 1.0)
                }
            };
        }
        for (coord, transform) in coords.iter_mut().zip(&self.matrices) {
            if let Some(matrix) = transform {
                *coord = matrix.map(|row| dot4(row, *coord));
            }
        }
        coords
    }
}
