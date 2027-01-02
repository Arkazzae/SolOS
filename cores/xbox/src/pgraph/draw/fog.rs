//! Kelvin generates a fog distance per vertex. The fog curve is applied before
//! interpolation, but saturation belongs to the register combiner input.
//! Register definitions: nxdk pbkit/nv_regs.h. Curves and non-finite cases
//! follow the NV2A behavior documented in xemu's pgraph/glsl/vsh.c.

use super::{Error, Registers, State, Vec4};

#[derive(Default)]
pub(super) struct Fog {
    mode: u32,
    source: u32,
    offset: f32,
    scale: f32,
    plane: Vec4,
}

impl Fog {
    pub(super) fn new(state: &State) -> Result<Self, Error> {
        let r = Registers(&state.latch);
        if r.get(0x02a4) == 0 {
            return Ok(Self::default());
        }
        let mode = r.get(0x029c);
        if !matches!(mode, 0x2601 | 0x800..=0x804) {
            return Err(Error::Unsupported("fog mode"));
        }
        let source = r.get(0x02a0);
        if r.get(0x1e94) & 3 == 0 && !matches!(source, 0..=3 | 6) {
            return Err(Error::Unsupported("fog coordinate source"));
        }
        Ok(Self {
            mode,
            source,
            offset: r.float(0x09c0),
            scale: r.float(0x09c4),
            plane: std::array::from_fn(|i| r.float(0x09d0 + 4 * i as u16)),
        })
    }

    pub(super) fn fixed(&self, input: &[Vec4; 16], eye: Vec4) -> f32 {
        if self.mode == 0 {
            return 1.0;
        }
        let [x, y, z, _] = eye;
        let distance = match self.source {
            0 => input[4][3].clamp(0.0, 1.0),
            1 => (x * x + y * y + z * z).sqrt(),
            2 | 3 => {
                let [a, b, c, d] = self.plane;
                let dot = x * a + y * b + z * c + d;
                if self.source == 3 { dot.abs() } else { dot }
            }
            6 => input[5][0],
            _ => unreachable!(),
        };
        self.factor(distance)
    }

    /// Vertex programs supply the distance directly through oFog.x.
    pub(super) fn factor(&self, distance: f32) -> f32 {
        if self.mode == 0 {
            return 1.0;
        }
        if !distance.is_finite() {
            return if matches!(self.mode, 0x2601 | 0x804 | 0x800) { 1.0 } else { 0.0 };
        }
        let t = self.scale * distance;
        let f = match self.mode {
            0x2601 | 0x804 => (self.offset + t) - 1.0,
            0x800 | 0x802 => (self.offset + (16.0 * t).exp2()) - 1.5,
            0x801 | 0x803 => (self.offset + (-32.0 * t * t).exp2()) - 1.5,
            _ => unreachable!(),
        };
        let f = if matches!(self.mode, 0x802..=0x804) { f.abs() } else { f };
        f.clamp(-f32::MAX, f32::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_sources_use_eye_space_or_the_named_attribute() {
        let mut state = State::default();
        for (reg, value) in [
            (0x02a4, 1), (0x029c, 0x2601), (0x09c0, 2f32.to_bits()),
            (0x09c4, (-0.125f32).to_bits()), (0x09d4, (-1f32).to_bits()),
            (0x09dc, 2f32.to_bits()),
        ] {
            state.latch.insert(reg, value);
        }
        let mut input = [[0.0; 4]; 16];
        input[4][3] = 0.5;
        input[5][0] = 6.0;
        let eye = [3., 4., 0., 0.25];
        for (source, expected) in [(0, 0.9375), (1, 0.375), (2, 1.25), (3, 0.75), (6, 0.25)] {
            state.latch.insert(0x02a0, source);
            assert_eq!(Fog::new(&state).unwrap().fixed(&input, eye), expected);
        }
        state.latch.insert(0x02a0, 5);
        assert!(Fog::new(&state).is_err());
        state.latch.insert(0x02a4, 0);
        assert_eq!(Fog::new(&state).unwrap().fixed(&input, eye), 1.0);
    }

    #[test]
    fn curves_and_absolute_modes_are_distinct() {
        let mut fog = Fog { mode: 0x800, scale: -1.0 / 16.0, offset: 1.5, ..Fog::default() };
        assert_eq!(fog.factor(1.0), 0.5);
        fog.mode = 0x801;
        assert_eq!(fog.factor(4.0), 0.25);
        fog.offset = 1.0;
        for (mode, distance, expected) in [(0x802, 2., 0.25), (0x803, 4., 0.25), (0x804, 8., 0.5)] {
            fog.mode = mode;
            assert_eq!(fog.factor(distance), expected);
        }
        assert_eq!(fog.factor(f32::NAN), 1.0);
    }
}
