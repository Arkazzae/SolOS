//! DSP-1 without its firmware: the commands of the NEC µPD77C25 program that
//! Nintendo's DSP-1 cartridges carry, written clean-room from their published
//! descriptions (the SNES Development Manual, Book II, section 3: parameters,
//! formats and equations; fullsnes: the command list and the DR/SR protocol),
//! not from the firmware or other emulators' code. Where the manual leaves a
//! convention open (which way the azimuth turns, how far the sight line may
//! tilt, the units of the results) it was settled by asking another
//! emulator's DSP-1 about chosen inputs, as a black box, from a test cartridge.
//!
//! The S-CPU writes a command byte to DR, then each parameter as a 16-bit word
//! (low byte first), and reads the results the same way; after them DR holds
//! 80h. Results come at once, so SR's RQM is always set. The firmware's own
//! arithmetic (its sine table, its divisions) is not known, so results can be
//! a unit or two off the chip's, more so on raster lines close to the horizon.

use savestate::state;

/// SR's upper byte as the S-CPU reads it: RQM, DRS (second byte of a word
/// next), DRC (8-bit DR, between commands).
const RQM: u8 = 0x80;
const DRS: u8 = 0x10;
const DRC: u8 = 0x04;

/// How far the sight line may tilt from straight down, in angle units
/// (79.85°): Parameter keeps the horizon this far above the screen's centre.
const TILT: i32 = 0x38c8;

#[derive(Clone, Default)]
pub(crate) struct Dsp1 {
    /// DSP-1B: answers the version command with 0101h instead of 0100h.
    revision_b: bool,
    /// The command running, or None while waiting for one.
    command: Option<u8>,
    inputs: [u16; 8],
    received: u8,
    outputs: [u16; 4],
    sent: u8,
    produced: u8,
    /// Between the two bytes of a word.
    high: bool,
    low: u8,
    /// Raster's next line.
    raster: i16,
    /// Attitude matrices A, B, C (rows F, L, U), T format.
    matrix: [[[i16; 3]; 3]; 3],
    /// Parameter's inputs: Fx, Fy, Fz, Lfe, Les, Aas, Azs.
    projection: [u16; 7],
}

state!(Dsp1 { revision_b, command, inputs, received, outputs, sent, produced, high, low, raster, matrix, projection });

/// Inputs and results of a command, None for an unknown one. Raster's results
/// go on line after line.
fn shape(command: u8) -> Option<(u8, u8)> {
    if command >= 0x40 {
        return None;
    }
    Some(match command {
        0x00 | 0x20 => (2, 1),
        0x10 | 0x30 => (2, 2),
        0x04 | 0x24 => (2, 2),
        0x08 => (3, 2),
        0x18 | 0x38 => (4, 1),
        0x28 => (3, 1),
        0x0c | 0x2c => (3, 2),
        0x1c | 0x3c => (6, 3),
        0x02 | 0x12 | 0x22 | 0x32 => (7, 4),
        0x0a | 0x1a | 0x2a | 0x3a => (1, 4),
        0x06 | 0x16 | 0x26 | 0x36 => (3, 3),
        0x0e | 0x1e | 0x2e | 0x3e => (2, 2),
        0x01 | 0x05 | 0x31 | 0x35 | 0x11 | 0x15 | 0x21 | 0x25 => (4, 0),
        0x0d | 0x09 | 0x39 | 0x3d | 0x1d | 0x19 | 0x2d | 0x29 => (3, 3),
        0x03 | 0x33 | 0x13 | 0x23 => (3, 3),
        0x0b | 0x3b | 0x1b | 0x2b => (3, 1),
        0x14 | 0x34 => (6, 3),
        // Memory test, data ROM dump (zeros here: we have no data ROM), version.
        0x0f | 0x1f | 0x2f | 0x3f => (1, 1),
        _ => return None,
    })
}

/// sin and cos of an angle in units of 2π/65536, from our own Taylor series:
/// only IEEE additions, multiplications and divisions, so every machine gets
/// the same bits (the system's sin may differ in the last one).
fn sin_cos(angle: i32) -> (f64, f64) {
    let a = angle as u16;
    let x = f64::from(a & 0x3fff) * (std::f64::consts::FRAC_PI_2 / 16384.0);
    let x2 = x * x;
    let (mut sin, mut cos) = (x, 1.0);
    let (mut s, mut c) = (x, 1.0);
    for n in 1..13 {
        s *= -x2 / f64::from((2 * n) * (2 * n + 1));
        c *= -x2 / f64::from((2 * n - 1) * (2 * n));
        sin += s;
        cos += c;
    }
    match a >> 14 {
        0 => (sin, cos),
        1 => (cos, -sin),
        2 => (-sin, -cos),
        _ => (-cos, sin),
    }
}

/// sin or cos as a T-format fraction (4000h = 0.5), 1.0 held at 7FFFh.
fn fraction(x: f64) -> i32 {
    ((x * 32768.0).round() as i32).clamp(-32768, 32767)
}

/// A T-format product: (a·b) >> 15, rounded down.
fn mul(a: i32, b: i32) -> i32 {
    (a * b) >> 15
}

/// An integer result, rounded down and held within a word.
fn sat(x: f64) -> u16 {
    (x.floor() as i32).clamp(-32767, 32767) as u16
}

/// A cyclic integer (CI) result: wraps instead of saturating.
fn cyclic(x: f64) -> u16 {
    x.round().rem_euclid(65536.0) as u32 as u16
}

fn signed(w: u16) -> i32 {
    i32::from(w as i16)
}

/// The view Parameter sets up: a viewpoint E behind the base point along the
/// sight line, and a screen Les in front of it, square to the sight line.
/// Ground coordinates run east (X) and south (Y), like the BG map; the azimuth
/// turns the sight line from north (0) toward east, and the zenith angle tilts
/// it from straight down toward the horizon, held to TILT.
struct View {
    /// The base point, where cyclic coordinates are measured from.
    base: (i32, i32),
    /// E relative to the base point.
    eye: (f64, f64, f64),
    les: f64,
    /// Ahead on the ground and right on the screen, unit vectors.
    ahead: (f64, f64),
    right: (f64, f64),
    /// sin and cos of the tilt actually used.
    sin: f64,
    cos: f64,
    /// Rasters between the tilt used and the one asked for.
    offset: f64,
}

impl View {
    fn new(p: &[u16; 7]) -> Self {
        let (fx, fy, fz) = (signed(p[0]), signed(p[1]), signed(p[2]));
        let (lfe, les) = (f64::from(p[3]), f64::from(p[4]));
        let (sin_a, cos_a) = sin_cos(i32::from(p[5]));
        let zenith = signed(p[6]);
        let used = zenith.clamp(-TILT, TILT);
        let (sin_z, cos_z) = sin_cos(zenith);
        let (sin, cos) = sin_cos(used);
        let ahead = (sin_a, -cos_a);
        let (sin_o, cos_o) = sin_cos(zenith - used);
        // E sits Lfe back along the sight line asked for, the ground point
        // seen at the centre along the tilt used.
        let eye = (-lfe * sin_z * ahead.0, -lfe * sin_z * ahead.1, f64::from(fz) + lfe * cos_z);
        View { base: (fx, fy), eye, les, ahead, right: (cos_a, sin_a), sin, cos, offset: les * sin_o / cos_o }
    }

    /// Vof, Vva, Cx, Cy.
    fn parameter(&self) -> [u16; 4] {
        let horizon = -self.les * self.cos / self.sin;
        let reach = self.eye.2 * self.sin / self.cos;
        let cx = f64::from(self.base.0) + self.eye.0 + reach * self.ahead.0;
        let cy = f64::from(self.base.1) + self.eye.1 + reach * self.ahead.1;
        [sat(self.offset.round()), sat(horizon.round()), cyclic(cx), cyclic(cy)]
    }

    /// The Mode 7 matrix of raster line v (I8): A, C step one pixel right on
    /// the ground, B, D one line down, both scaled by the line's distance.
    fn raster(&self, v: i16) -> [u16; 4] {
        // The line's distance below the horizon in whole rasters, as the chip
        // has it: Les·cos and v·sin each rounded down (two lines next to the
        // horizon can share a matrix).
        let les = self.les as i32;
        let den = (les * fraction(self.cos) >> 15) + (i32::from(v) * fraction(self.sin) >> 15);
        let across = 256.0 * self.eye.2 / f64::from(den);
        let across = across.clamp(-32767.0, 32767.0);
        let down = (across / self.cos).clamp(-32767.0, 32767.0);
        [
            sat(across * self.right.0),
            sat(-down * self.ahead.0),
            sat(across * self.right.1),
            sat(-down * self.ahead.1),
        ]
    }

    /// H, V and the enlargement (256 = life size at Les) of a point.
    fn project(&self, x: i32, y: i32, z: i32) -> [u16; 3] {
        let q = (
            f64::from((x - self.base.0) as i16) - self.eye.0,
            f64::from((y - self.base.1) as i16) - self.eye.1,
            f64::from(z) - self.eye.2,
        );
        let depth = (q.0 * self.ahead.0 + q.1 * self.ahead.1) * self.sin - q.2 * self.cos;
        let across = q.0 * self.right.0 + q.1 * self.right.1;
        let down = -(q.0 * self.ahead.0 + q.1 * self.ahead.1) * self.cos - q.2 * self.sin;
        let scale = self.les / depth;
        [sat(across * scale), sat(down * scale), sat(256.0 * scale)]
    }

    /// The ground point seen at screen point (h, v).
    fn target(&self, h: i32, v: i32) -> [u16; 2] {
        let (h, v) = (f64::from(h), f64::from(v));
        let t = self.eye.2 / (self.les * self.cos + v * self.sin);
        let forward = t * (self.les * self.sin - v * self.cos);
        let x = f64::from(self.base.0) + self.eye.0 + forward * self.ahead.0 + t * h * self.right.0;
        let y = f64::from(self.base.1) + self.eye.1 + forward * self.ahead.1 + t * h * self.right.1;
        [cyclic(x), cyclic(y)]
    }
}

impl Dsp1 {
    pub fn new(revision_b: bool) -> Self {
        Dsp1 { revision_b, ..Self::default() }
    }

    /// A command known, its inputs still coming or its results not all
    /// read, and nothing past the arrays.
    pub fn valid_state(&self) -> bool {
        let phase = |(inputs, _)| {
            self.received < inputs && self.produced == 0 || self.received == inputs && self.sent < self.produced
        };
        self.command.is_none_or(|c| shape(c).is_some_and(phase)) && self.sent <= self.produced && self.produced <= 4
    }

    pub fn read_status(&self) -> u8 {
        RQM | if self.high { DRS } else { 0 } | if self.command.is_none() { DRC } else { 0 }
    }

    /// DR's next byte without taking it.
    pub fn peek_data(&self) -> u8 {
        let word = self.current();
        if self.high { (word >> 8) as u8 } else { word as u8 }
    }

    fn current(&self) -> u16 {
        match self.command {
            Some(_) if self.sent < self.produced => self.outputs[usize::from(self.sent)],
            _ => 0x80,
        }
    }

    pub fn read_data(&mut self) -> u8 {
        match self.command {
            Some(_) if self.sent < self.produced => self.take(None),
            _ => 0x80,
        }
    }

    pub fn write_data(&mut self, value: u8) {
        let Some(command) = self.command else {
            return self.begin(value);
        };
        if self.sent < self.produced {
            if command & 0x0f == 0x0a {
                // Raster cannot tell a write from a read: the byte written
                // stands in for the one not read.
                self.take(Some(value));
            } else {
                // Results left unread: the byte starts the next command.
                self.begin(value);
            }
            return;
        }
        if !self.high {
            self.low = value;
            self.high = true;
            return;
        }
        self.high = false;
        let word = u16::from(self.low) | u16::from(value) << 8;
        let Some(slot) = self.inputs.get_mut(usize::from(self.received)) else {
            return;
        };
        *slot = word;
        self.received += 1;
        if Some(self.received) == shape(command).map(|s| s.0) {
            self.execute(command);
        }
    }

    /// A command byte; others (80h, which games write to get the chip back
    /// to waiting for a command, and the rest from 40h up) are ignored.
    fn begin(&mut self, value: u8) {
        self.command = None;
        let Some((inputs, _)) = shape(value) else {
            return;
        };
        self.command = Some(value);
        self.received = 0;
        (self.sent, self.produced, self.high) = (0, 0, false);
        if inputs == 0 {
            self.execute(value);
        }
    }

    /// One byte of the results, read or (Raster) written over. Raster goes
    /// on to the next line after D is read; writing D's upper byte instead
    /// (8000h, as the manual has it) ends it.
    fn take(&mut self, written: Option<u8>) -> u8 {
        let word = self.outputs[usize::from(self.sent)];
        if !self.high {
            self.high = true;
            return word as u8;
        }
        self.high = false;
        self.sent += 1;
        if self.sent == self.produced {
            if self.command.is_some_and(|c| c & 0x0f == 0x0a) && written.is_none() {
                self.raster = self.raster.wrapping_add(1);
                self.run_raster();
            } else {
                self.command = None;
            }
        }
        (word >> 8) as u8
    }

    fn execute(&mut self, command: u8) {
        let w = self.inputs;
        let i = w.map(signed);
        let mut out = [0u16; 4];
        let count = match command & 0x0f {
            0x00 if command & 0x30 == 0x10 || command & 0x30 == 0x30 => {
                // Inverse: a·2^b → its reciprocal as a fraction and exponent.
                let (a, b) = inverse(i[0], i[1]);
                out[..2].copy_from_slice(&[a as u16, b as u16]);
                2
            }
            0x00 => {
                // Multiply: T × T → T, or I × I → H2.
                out[0] = mul(i[0], i[1]) as u16;
                1
            }
            0x04 if command & 0x10 == 0 => {
                // Triangle: r·sin θ, r·cos θ.
                let (sin, cos) = sin_cos(i[0]);
                out[0] = mul(i[1], fraction(sin)) as u16;
                out[1] = mul(i[1], fraction(cos)) as u16;
                2
            }
            0x04 => {
                self.gyrate(&i, &mut out);
                3
            }
            0x08 => match command & 0x30 {
                0x00 => {
                    // Radius: x² + y² + z² as a double half integer (D2).
                    let sum = (i[0] * i[0] + i[1] * i[1]).wrapping_add(i[2] * i[2]).wrapping_mul(2);
                    out[..2].copy_from_slice(&[sum as u16, (sum >> 16) as u16]);
                    2
                }
                0x20 => {
                    // Distance: the vector's length.
                    let sum = (i64::from(i[0]).pow(2) + i64::from(i[1]).pow(2) + i64::from(i[2]).pow(2)) as f64;
                    out[0] = sat(sum.sqrt());
                    1
                }
                _ => {
                    // Range: x² + y² + z² − r², T or H2 like Multiply.
                    let sum = i64::from(i[0]).pow(2) + i64::from(i[1]).pow(2) + i64::from(i[2]).pow(2)
                        - i64::from(i[3]).pow(2);
                    out[0] = (sum >> 15) as u16;
                    1
                }
            },
            0x0c if command & 0x10 == 0 => {
                // Rotate: (x, y) turned by θ.
                let (sin, cos) = sin_cos(i[0]);
                let (s, c) = (fraction(sin), fraction(cos));
                out[0] = (mul(i[1], c) + mul(i[2], s)) as u16;
                out[1] = (mul(i[2], c) - mul(i[1], s)) as u16;
                2
            }
            0x0c => {
                self.polar(&i, &mut out);
                3
            }
            0x02 => {
                self.projection.copy_from_slice(&w[..7]);
                out = View::new(&self.projection).parameter();
                4
            }
            0x0a => {
                self.raster = i[0] as i16;
                self.run_raster();
                return self.log(command);
            }
            0x06 => {
                let p = View::new(&self.projection).project(i[0], i[1], i[2]);
                out[..3].copy_from_slice(&p);
                3
            }
            0x0e => {
                out[..2].copy_from_slice(&View::new(&self.projection).target(i[0], i[1]));
                2
            }
            0x01 | 0x05 => {
                self.attitude(command, &i);
                0
            }
            0x09 | 0x0d => {
                // Objective: global → object, by the transposed matrix (2I).
                let m = &self.matrix[usize::from(command >> 4 & 3) % 3];
                for (o, row) in out.iter_mut().zip(m) {
                    *o = ((i[0] * i32::from(row[0]) + i[1] * i32::from(row[1]) + i[2] * i32::from(row[2])) >> 16) as u16;
                }
                3
            }
            0x03 => {
                // Subjective: object (2I) → global.
                let m = &self.matrix[usize::from(command >> 4 & 3) % 3];
                for (k, o) in out.iter_mut().take(3).enumerate() {
                    let sum = i[0] * i32::from(m[0][k]) + i[1] * i32::from(m[1][k]) + i[2] * i32::from(m[2][k]);
                    *o = (sum >> 14).clamp(-32768, 32767) as u16;
                }
                3
            }
            0x0b => {
                // Scalar: the inner product with the matrix's forward row.
                let row = &self.matrix[usize::from(command >> 4 & 3) % 3][0];
                let sum = i[0] * i32::from(row[0]) + i[1] * i32::from(row[1]) + i[2] * i32::from(row[2]);
                out[0] = (sum >> 15).clamp(-32768, 32767) as u16;
                1
            }
            0x0f => {
                // Memory test passes; the version.
                out[0] = match command {
                    0x2f => 0x0100 | u16::from(self.revision_b),
                    _ => 0,
                };
                1
            }
            _ => 0,
        };
        self.produced = count;
        self.outputs = out;
        self.sent = 0;
        if self.produced == 0 {
            self.command = None;
        }
        self.log(command);
    }

    fn log(&self, command: u8) {
        if std::env::var_os("DSP1LOG").is_some() {
            eprintln!("DSP1 {command:02x} {:04x?}", &self.inputs[..usize::from(self.received)]);
        }
    }

    fn run_raster(&mut self) {
        self.outputs = View::new(&self.projection).raster(self.raster);
        self.produced = 4;
        self.sent = 0;
    }

    /// Attitude: m · Ry(ψ) · Rx(φ) · Rz(θ) into matrix A, B or C.
    fn attitude(&mut self, command: u8, i: &[i32; 8]) {
        let m = f64::from(i[0]) / 32768.0;
        let (st, ct) = sin_cos(i[1]);
        let (sf, cf) = sin_cos(i[2]);
        let (sp, cp) = sin_cos(i[3]);
        let ry = [[cp, 0.0, -sp], [0.0, 1.0, 0.0], [sp, 0.0, cp]];
        let rx = [[1.0, 0.0, 0.0], [0.0, cf, sf], [0.0, -sf, cf]];
        let rz = [[ct, st, 0.0], [-st, ct, 0.0], [0.0, 0.0, 1.0]];
        let product = times(&times(&ry, &rx), &rz);
        let target = &mut self.matrix[usize::from(command >> 4 & 3) % 3];
        for (row, values) in target.iter_mut().zip(product) {
            for (cell, value) in row.iter_mut().zip(values) {
                *cell = fraction(m * value) as i16;
            }
        }
    }

    /// Polar: (x, y, z) · Ry(φ)ᵀ · Rx(ψ)ᵀ · Rz(θ)ᵀ.
    fn polar(&self, i: &[i32; 8], out: &mut [u16; 4]) {
        let (st, ct) = sin_cos(i[0]);
        let (sf, cf) = sin_cos(i[1]);
        let (sp, cp) = sin_cos(i[2]);
        let ry = [[cp, 0.0, sp], [0.0, 1.0, 0.0], [-sp, 0.0, cp]];
        let rx = [[1.0, 0.0, 0.0], [0.0, cf, -sf], [0.0, sf, cf]];
        let rz = [[ct, -st, 0.0], [st, ct, 0.0], [0.0, 0.0, 1.0]];
        let m = times(&times(&ry, &rx), &rz);
        let v = [f64::from(i[3]), f64::from(i[4]), f64::from(i[5])];
        for (k, o) in out.iter_mut().take(3).enumerate() {
            *o = sat(v[0] * m[0][k] + v[1] * m[1][k] + v[2] * m[2][k]);
        }
    }

    /// Gyrate: attitude angles after a small turn about the object's axes.
    fn gyrate(&self, i: &[i32; 8], out: &mut [u16; 4]) {
        let (sf, cf) = sin_cos(i[1]);
        let (sp, cp) = sin_cos(i[2]);
        let (du, df, dl) = (f64::from(i[3]), f64::from(i[4]), f64::from(i[5]));
        let turn = du * cp - df * sp;
        let z = f64::from(i[0]) + turn / cf;
        let x = f64::from(i[1]) + du * sp + df * cp;
        let y = f64::from(i[2]) - turn * sf / cf + dl;
        for (o, a) in out.iter_mut().zip([z, x, y]) {
            *o = a.round().rem_euclid(65536.0) as u32 as u16;
        }
    }
}

/// a·2^b → (A, B) with A·2^B = 1/(a·2^b), A a fraction of at least one half.
fn inverse(a: i32, b: i32) -> (i16, i16) {
    if a == 0 {
        return (0x7fff, 0x002f);
    }
    let (mut a, mut b) = (a, b);
    while (-0x4000..0x4000).contains(&a) {
        a <<= 1;
        b -= 1;
    }
    let r = ((1i64 << 29) / i64::from(a)).clamp(-32768, 32767) as i16;
    (r, (1 - b) as i16)
}

fn times(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut m = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            m[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    m
}

#[cfg(test)]
#[path = "dsp1_tests.rs"]
mod tests;
