//! The NV2A's vertex program (XVS) interpreter.
//!
//! A program is up to 136 slots of 128 bits, loaded through the transform program memory
//! (`SET_TRANSFORM_PROGRAM`); words 1 to 3 of a slot carry the instruction (word 0 is unused).
//! One slot holds a MAC operation (a four-component vector operation) and an ILU operation (a
//! scalar one: reciprocal, reciprocal square root, exponent, logarithm, or LIT), which run side by
//! side on the same inputs, and a write of one of their results to an output register. Inputs are
//! read before anything of the slot is written. The program runs from its start slot to the slot
//! with the FINAL bit.
//!
//! Registers: sixteen input attributes v0..v15, temporaries R0..R11 (R12 is a second name for the
//! position output), 192 constants c0..c191 (a program addresses them relative to A0, which ARL
//! loads), and outputs by number: 0 position, 3 and 4 the front colors, 5 fog, 6 point size, 7 and
//! 8 the back colors, 9 to 12 the texture coordinates. Direct3D's Xbox programs leave the
//! position in screen space already (they apply the viewport themselves), which is what the
//! rasteriser takes.
//!
//! Field layout and operation semantics: xemu `hw/xbox/nv2a/pgraph/vsh_regs.h` and
//! `glsl/vsh-prog.c`, and NV_vertex_program1_1 for the operations. This is an independent
//! implementation of them.

pub const SLOTS: usize = 136;
pub const CONSTANTS: usize = 192;

pub type Vec4 = [f32; 4];

/// The output register numbers.
pub mod output {
    pub const POSITION: usize = 0;
    pub const DIFFUSE: usize = 3;
    pub const SPECULAR: usize = 4;
    pub const FOG: usize = 5;
    pub const POINT_SIZE: usize = 6;
    pub const BACK_DIFFUSE: usize = 7;
    pub const BACK_SPECULAR: usize = 8;
    pub const TEXCOORD0: usize = 9;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// No slot from the start to the end of the memory has the FINAL bit.
    NoFinalSlot,
    /// The program wrote a constant register (an output with ORB = C), which is not modelled.
    ConstantWrite { slot: usize },
    /// An output register no title has been seen to write.
    OutputRegister { slot: usize, register: usize },
    /// A temporary register above R12.
    TemporaryRegister { slot: usize, register: usize },
    /// The output multiplexer picked the ARL (or a NOP) as its source.
    OutputSource { slot: usize },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "XVS {self:?}")
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mac {
    Nop,
    Mov,
    Mul,
    Add,
    Mad,
    Dp3,
    Dph,
    Dp4,
    Dst,
    Min,
    Max,
    Slt,
    Sge,
    Arl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ilu {
    Nop,
    Mov,
    Rcp,
    Rcc,
    Rsq,
    Exp,
    Log,
    Lit,
}

/// `bits` bits of word `word` of a slot from bit `start`.
fn field(slot: &[u32; 4], word: usize, start: u32, bits: u32) -> u32 {
    (slot[word] >> start) & ((1 << bits) - 1)
}

/// Multiplication where a zero factor gives zero whatever the other is (the NV2A: `0 * inf = 0`).
fn mul(a: f32, b: f32) -> f32 {
    if a == 0.0 || b == 0.0 { 0.0 } else { a * b }
}

fn dot(a: Vec4, b: Vec4, parts: usize) -> f32 {
    (0..parts).map(|i| mul(a[i], b[i])).sum()
}

/// What `RCC` makes of a reciprocal: its magnitude clamped to [2^-64, 2^64], sign kept.
fn clamp_reciprocal(value: f32) -> f32 {
    // 2^-64 and 2^64
    const LARGE: f32 = 18_446_744_073_709_551_616.0;
    const SMALL: f32 = 1.0 / LARGE;
    if value.is_nan() {
        return value;
    }
    let magnitude = value.abs().clamp(SMALL, LARGE);
    if value.is_sign_negative() { -magnitude } else { magnitude }
}

struct Registers<'a> {
    inputs: &'a [Vec4; 16],
    constants: &'a [Vec4],
    temporaries: [Vec4; 12],
    outputs: [Vec4; 16],
    a0: i32,
}

impl Registers<'_> {
    /// Operand `mux` (1 temporary, 2 input, 3 constant) of a slot, swizzled and negated.
    fn operand(
        &self,
        slot: &[u32; 4],
        mux: u32,
        register: usize,
        negate: bool,
        swizzle: [u32; 4],
    ) -> Vec4 {
        let value = match mux {
            1 if register < 12 => self.temporaries[register],
            // R12 reads the position output
            1 if register == 12 => self.outputs[output::POSITION],
            2 => self.inputs[field(slot, 1, 9, 4) as usize],
            3 => {
                let index = field(slot, 1, 13, 8) as i64
                    + if field(slot, 3, 1, 1) != 0 { i64::from(self.a0) } else { 0 };
                usize::try_from(index)
                    .ok()
                    .and_then(|index| self.constants.get(index))
                    .copied()
                    .unwrap_or([0.0; 4])
            }
            _ => [0.0; 4],
        };
        let mut out: Vec4 = std::array::from_fn(|i| value[swizzle[i] as usize]);
        if negate {
            for component in &mut out {
                *component = -*component;
            }
        }
        out
    }

    fn write_temporary(&mut self, slot: usize, register: usize, mask: u32, value: Vec4) -> Result<(), Error> {
        let target = match register {
            0..=11 => &mut self.temporaries[register],
            12 => &mut self.outputs[output::POSITION],
            _ => return Err(Error::TemporaryRegister { slot, register }),
        };
        write_masked(target, mask, value);
        Ok(())
    }
}

/// Components x, y, z, w are mask bits 3, 2, 1, 0.
fn write_masked(target: &mut Vec4, mask: u32, value: Vec4) {
    for (i, component) in target.iter_mut().enumerate() {
        if mask & (8 >> i) != 0 {
            *component = value[i];
        }
    }
}

/// Runs the program that starts at slot `start` of `program` for one vertex whose attributes are
/// `inputs`, over `constants`, and returns the sixteen output registers (see `output`).
pub fn run(
    program: &[[u32; 4]],
    start: usize,
    constants: &[Vec4],
    inputs: &[Vec4; 16],
) -> Result<[Vec4; 16], Error> {
    let mut registers = Registers {
        inputs,
        constants,
        temporaries: [[0.0; 4]; 12],
        outputs: [[0.0; 4]; 16],
        a0: 0,
    };
    for (index, slot) in program.iter().enumerate().skip(start) {
        let mac = match field(slot, 1, 21, 4) {
            0 => Mac::Nop,
            1 => Mac::Mov,
            2 => Mac::Mul,
            3 => Mac::Add,
            4 => Mac::Mad,
            5 => Mac::Dp3,
            6 => Mac::Dph,
            7 => Mac::Dp4,
            8 => Mac::Dst,
            9 => Mac::Min,
            10 => Mac::Max,
            11 => Mac::Slt,
            12 => Mac::Sge,
            13 => Mac::Arl,
            // 14 and 15 are not operations
            _ => Mac::Nop,
        };
        let ilu = match field(slot, 1, 25, 3) {
            0 => Ilu::Nop,
            1 => Ilu::Mov,
            2 => Ilu::Rcp,
            3 => Ilu::Rcc,
            4 => Ilu::Rsq,
            5 => Ilu::Exp,
            6 => Ilu::Log,
            _ => Ilu::Lit,
        };
        let swizzle = |word, first| -> [u32; 4] {
            std::array::from_fn(|i| field(slot, word, first - 2 * i as u32, 2))
        };
        let a = registers.operand(
            slot,
            field(slot, 2, 26, 2),
            field(slot, 2, 28, 4) as usize,
            field(slot, 1, 8, 1) != 0,
            swizzle(1, 6),
        );
        let b = registers.operand(
            slot,
            field(slot, 2, 11, 2),
            field(slot, 2, 13, 4) as usize,
            field(slot, 2, 25, 1) != 0,
            swizzle(2, 23),
        );
        let c_register = (field(slot, 2, 0, 2) << 2 | field(slot, 3, 30, 2)) as usize;
        let c_operand = |swizzle: [u32; 4]| {
            registers.operand(
                slot,
                field(slot, 3, 28, 2),
                c_register,
                field(slot, 2, 10, 1) != 0,
                swizzle,
            )
        };
        // The MAC reads all of C; the scalar ILU operations read the swizzle's x for all four.
        let c = c_operand(swizzle(2, 8));
        let c_scalar = c_operand([field(slot, 2, 8, 2); 4]);

        let mac_result = match mac {
            Mac::Nop => None,
            Mac::Mov => Some(a),
            Mac::Mul => Some(std::array::from_fn(|i| mul(a[i], b[i]))),
            Mac::Add => Some(std::array::from_fn(|i| a[i] + c[i])),
            Mac::Mad => Some(std::array::from_fn(|i| mul(a[i], b[i]) + c[i])),
            Mac::Dp3 => Some([dot(a, b, 3); 4]),
            Mac::Dph => Some([dot(a, b, 3) + b[3]; 4]),
            Mac::Dp4 => Some([dot(a, b, 4); 4]),
            Mac::Dst => Some([1.0, mul(a[1], b[1]), a[2], b[3]]),
            Mac::Min => Some(std::array::from_fn(|i| a[i].min(b[i]))),
            Mac::Max => Some(std::array::from_fn(|i| a[i].max(b[i]))),
            Mac::Slt => Some(std::array::from_fn(|i| f32::from(a[i] < b[i]))),
            Mac::Sge => Some(std::array::from_fn(|i| f32::from(a[i] >= b[i]))),
            // A0 is an integer: the title's values are exact in floating point only up to the
            // rounding of the attributes they come from, so a hair is added before flooring.
            Mac::Arl => Some([(a[0] + 0.001).floor(); 4]),
        };
        let ilu_result = match ilu {
            Ilu::Nop => None,
            Ilu::Mov => Some(c),
            Ilu::Rcp => Some([1.0 / c_scalar[0]; 4]),
            Ilu::Rcc => Some([clamp_reciprocal(1.0 / c_scalar[0]); 4]),
            Ilu::Rsq => Some([if c_scalar[0] == 0.0 {
                f32::INFINITY
            } else if c_scalar[0].is_infinite() {
                0.0
            } else {
                1.0 / c_scalar[0].abs().sqrt()
            }; 4]),
            Ilu::Exp => {
                let x = c_scalar[0];
                let floor = x.floor();
                Some([floor.exp2(), x - floor, x.exp2(), 1.0])
            }
            Ilu::Log => {
                let magnitude = c_scalar[0].abs();
                if magnitude == 0.0 {
                    Some([f32::NEG_INFINITY, 1.0, f32::NEG_INFINITY, 1.0])
                } else {
                    let exponent = magnitude.log2().floor();
                    Some([exponent, magnitude / exponent.exp2(), magnitude.log2(), 1.0])
                }
            }
            Ilu::Lit => {
                let epsilon = 1.0 / 256.0;
                let power = c[3].clamp(-(128.0 - epsilon), 128.0 - epsilon);
                let (x, y) = (c[0].max(0.0), c[1].max(0.0));
                Some([1.0, x, if x > 0.0 { mul(power, y.log2()).exp2() } else { 0.0 }, 1.0])
            }
        };

        // Everything is read; now the writes. A MAC result goes to the temporary the slot names
        // (unless an ILU result takes R1 alongside it and the MAC would write R1 too), an ILU
        // result to R1 when paired with a MAC and to the named temporary alone.
        let out_r = field(slot, 3, 20, 4) as usize;
        if mac == Mac::Arl {
            registers.a0 = mac_result.map_or(0, |value| value[0] as i32);
        } else if let Some(value) = mac_result
            && (ilu == Ilu::Nop || out_r != 1)
        {
            registers.write_temporary(index, out_r, field(slot, 3, 24, 4), value)?;
        }
        if let Some(value) = ilu_result {
            let destination = if mac == Mac::Nop { out_r } else { 1 };
            registers.write_temporary(index, destination, field(slot, 3, 16, 4), value)?;
        }
        let output_mask = field(slot, 3, 12, 4);
        if output_mask != 0 {
            let source = if field(slot, 3, 2, 1) == 0 { mac_result } else { ilu_result };
            let value = match source {
                Some(value) if !(field(slot, 3, 2, 1) == 0 && mac == Mac::Arl) => value,
                _ => return Err(Error::OutputSource { slot: index }),
            };
            // ORB 0 selects a constant register, 1 an output.
            if field(slot, 3, 11, 1) == 0 {
                return Err(Error::ConstantWrite { slot: index });
            }
            let register = (field(slot, 3, 3, 8) & 15) as usize;
            match register {
                output::POSITION
                | output::DIFFUSE
                | output::SPECULAR
                | output::FOG
                | output::POINT_SIZE
                | output::BACK_DIFFUSE
                | output::BACK_SPECULAR
                | 9..=12 => {}
                _ => return Err(Error::OutputRegister { slot: index, register }),
            }
            write_masked(&mut registers.outputs[register], output_mask, value);
        }
        if field(slot, 3, 0, 1) != 0 {
            return Ok(registers.outputs);
        }
    }
    Err(Error::NoFinalSlot)
}
