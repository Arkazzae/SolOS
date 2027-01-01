//! Allegrex's vector register file and a functional VFPU interpreter.
//!
//! Register aliases, instruction encodings and prefix behavior are checked
//! against <https://davidgfnet.github.io/psp-vfpu-docs/> and the PSPDEV opcode
//! tables. Hardware-reference checks also use PPSSPP's VFPU test fixtures.
//! Special functions use host floating-point math with PSP special-value,
//! flush-to-zero and prefix rules; their finite results are functional
//! approximations, not bit-exact replicas of the PSP approximation hardware.
//! Pipeline hazards and partially overlapping serialized operands are unsupported.
//! Hardware special-value/prefix vectors:
//! <https://github.com/hrydgard/pspautotests/blob/master/tests/cpu/vfpu/nan_gen.expected>
//! <https://github.com/hrydgard/pspautotests/blob/master/tests/cpu/vfpu/prefix_sat.expected>.
//! Cross/quaternion vectors and overlap limits:
//! <https://github.com/hrydgard/pspautotests/blob/master/tests/cpu/vfpu/vector.expected>
//! <https://github.com/hrydgard/pspautotests/blob/master/tests/cpu/vfpu/overlap_vcrsp.expected>.
//! Matrix-transform vectors and homogeneous destination erratum:
//! <https://github.com/hrydgard/pspautotests/blob/master/tests/cpu/vfpu/matrix.expected>
//! <https://github.com/pspdev/vfpu-docs/blob/master/psp-tests/manual/vfpu-bugs.c>.
//! Integer-byte packing hardware vectors and prefix/overlap checks:
//! <https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/convert.expected>
//! <https://github.com/pspdev/vfpu-docs/blob/f283bbb8d2ed39b6fa3414bd9f62632143b63e06/docs/reference-outputs/prefix_compat.txt>
//! <https://github.com/pspdev/vfpu-docs/blob/f283bbb8d2ed39b6fa3414bd9f62632143b63e06/docs/reference-outputs/reg_compat.txt>.
//! Scalar-byte expansion uses the same primary convert/prefix/register captures;
//! VUC2I replicates each byte before shifting right, preserving all 31 output bits.
//! One-complement hardware values and prefix/alias coverage:
//! <https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/specials.expected>
//! <https://github.com/pspdev/vfpu-docs/blob/f283bbb8d2ed39b6fa3414bd9f62632143b63e06/docs/reference-outputs/prefix_compat.txt#L157>
//! VOCP with nonidentity T or out-of-width S swizzles is unsupported until
//! those paths have hardware vectors. VSOCP remains unsupported.
//! Full RCX seeding, scalar and unprefixed vector RNG hardware vectors:
//! <https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/vrnd.expected>.
//! RNG with active S/T, seeded D, or vector D is explicitly unsupported until
//! the serialized prefix behavior has a sufficiently discriminating capture.
//! Butterfly arithmetic and overlap hardware vectors:
//! <https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/vector.expected#L1374>
//! <https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/overlap.expected#L34>.

use std::fmt;

// Four widths × 128 encodings. The VFPU uses the same aliases for loads,
// stores, arithmetic and matrix columns. Keep this table at 2 KiB on both
// 32-bit and 64-bit hosts. Each entry has zeros in the unused lanes.
static VECTOR_REGISTERS: [[[u8; 4]; 128]; 4] = {
    let mut table = [[[0; 4]; 128]; 4];
    let mut lanes = 1;
    while lanes <= 4 {
        let mut register = 0;
        while register < 128 {
            let matrix = register & 28;
            let column = register & 3;
            let row = match lanes {
                1 => register >> 5,
                3 => register >> 6,
                _ => (register >> 5) & 2,
            };
            let transposed = lanes != 1 && register & 32 != 0;
            let mut lane = 0;
            while lane < lanes {
                let component = (row + lane) & 3;
                let scalar = if transposed {
                    component + column * 32
                } else {
                    column + component * 32
                };
                table[lanes - 1][register][lane] = (matrix + scalar) as u8;
                lane += 1;
            }
            register += 1;
        }
        lanes += 1;
    }
    table
};

const IDENTITY_PREFIX: u32 = 0xe4;
const ONE: u32 = 0x3f80_0000;
const NAN: u32 = 0x7f80_0001;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VfpuError {
    Unsupported { instruction: u32 },
    InvalidRegister { index: u8 },
    InvalidVectorSize { lanes: usize },
}

impl fmt::Display for VfpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported { instruction } => {
                write!(f, "unsupported VFPU instruction {instruction:#010x}")
            }
            Self::InvalidRegister { index } => write!(f, "invalid VFPU register {index}"),
            Self::InvalidVectorSize { lanes } => write!(f, "invalid VFPU vector length {lanes}"),
        }
    }
}

impl std::error::Error for VfpuError {}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Vfpu {
    /// Scalar encoding: matrix in bits 2..4, column in 0..1, row in 5..6.
    #[serde(with = "serde_big_array::BigArray")]
    pub registers: [u32; 128],
    /// S/T/D prefixes, condition bits, INF4, reserved/revision and RNG state.
    pub control: [u32; 16],
}

impl Default for Vfpu {
    fn default() -> Self {
        let mut control = [0; 16];
        control[0] = IDENTITY_PREFIX;
        control[1] = IDENTITY_PREFIX;
        control[3] = 0x3f;
        control[7] = 0x7772_ceab;
        for (index, seed) in [1, 2, 4, 8, 0, 0, 0, 0].into_iter().enumerate() {
            control[8 + index] = ONE | seed;
        }
        Self {
            registers: [0; 128],
            control,
        }
    }
}

impl Vfpu {
    pub fn read_scalar(&self, encoded: u8) -> Result<u32, VfpuError> {
        self.registers
            .get(usize::from(encoded))
            .copied()
            .ok_or(VfpuError::InvalidRegister { index: encoded })
    }

    pub fn write_scalar(&mut self, encoded: u8, value: u32) -> Result<(), VfpuError> {
        let register = self
            .registers
            .get_mut(usize::from(encoded))
            .ok_or(VfpuError::InvalidRegister { index: encoded })?;
        *register = value;
        Ok(())
    }

    pub fn read_control(&self, index: u8) -> Result<u32, VfpuError> {
        self.control
            .get(usize::from(index))
            .copied()
            .ok_or(VfpuError::InvalidRegister { index })
    }

    pub fn write_control(&mut self, index: u8, value: u32) -> Result<(), VfpuError> {
        let register = self
            .control
            .get_mut(usize::from(index))
            .ok_or(VfpuError::InvalidRegister { index })?;
        match index {
            0 | 1 => *register = value & 0x000f_ffff,
            2 => *register = value & 0x0fff,
            3 => *register = value & 0x3f,
            4 => *register = value,
            5..=7 => {} // Read-only reserved/revision registers.
            8..=15 => *register = (value & 0x000f_ffff) | ONE,
            _ => unreachable!(),
        }
        Ok(())
    }

    pub fn condition(&self, index: u8) -> bool {
        index < 6 && self.control[3] & (1 << index) != 0
    }

    /// Returns the physical scalar aliases used by a vector. The result's
    /// unused lanes are zero. Unlike arithmetic, memory transfers do not
    /// apply or consume a pending prefix.
    #[inline]
    pub fn vector_registers(encoded: u8, lanes: usize) -> Result<[usize; 4], VfpuError> {
        if encoded >= 128 {
            return Err(VfpuError::InvalidRegister { index: encoded });
        }
        if !(1..=4).contains(&lanes) {
            return Err(VfpuError::InvalidVectorSize { lanes });
        }
        Ok(VECTOR_REGISTERS[lanes - 1][encoded as usize].map(usize::from))
    }

    #[inline]
    pub fn read_vector(&self, encoded: u8, lanes: usize) -> Result<[u32; 4], VfpuError> {
        let indices = Self::vector_registers(encoded, lanes)?;
        Ok(std::array::from_fn(|lane| {
            if lane < lanes {
                self.registers[indices[lane]]
            } else {
                0
            }
        }))
    }

    #[inline]
    pub fn write_vector(
        &mut self,
        encoded: u8,
        lanes: usize,
        values: [u32; 4],
    ) -> Result<(), VfpuError> {
        let indices = Self::vector_registers(encoded, lanes)?;
        for lane in 0..lanes {
            self.registers[indices[lane]] = values[lane];
        }
        Ok(())
    }

    fn matrix_registers(encoded: u8, side: usize) -> Result<[usize; 16], VfpuError> {
        if !(2..=4).contains(&side) {
            return Err(VfpuError::InvalidVectorSize { lanes: side });
        }
        let mut indices = [0; 16];
        for column in 0..side {
            let vector = (encoded & !3) | ((usize::from(encoded & 3) + column) & 3) as u8;
            let vector_indices = Self::vector_registers(vector, side)?;
            // The alias table already zeros unused rows.
            indices[column * 4..column * 4 + 4].copy_from_slice(&vector_indices);
        }
        Ok(indices)
    }

    /// Matrix data is column-major, with a stride of four even for 2x2/3x3.
    /// Transposed matrix encodings alias the same physical scalar registers.
    pub fn read_matrix(&self, encoded: u8, side: usize) -> Result<[u32; 16], VfpuError> {
        let indices = Self::matrix_registers(encoded, side)?;
        let mut values = [0; 16];
        for column in 0..side {
            for row in 0..side {
                values[column * 4 + row] = self.registers[indices[column * 4 + row]];
            }
        }
        Ok(values)
    }

    pub fn write_matrix(
        &mut self,
        encoded: u8,
        side: usize,
        values: [u32; 16],
    ) -> Result<(), VfpuError> {
        let indices = Self::matrix_registers(encoded, side)?;
        for column in 0..side {
            for row in 0..side {
                self.registers[indices[column * 4 + row]] = values[column * 4 + row];
            }
        }
        Ok(())
    }

    fn matrix_output(&mut self, encoded: u8, side: usize, mut values: [u32; 16]) {
        let indices = Self::matrix_registers(encoded, side).unwrap();
        for column in 0..side {
            for row in 0..side {
                let index = column * 4 + row;
                if column == side - 1 {
                    if self.control[2] & (1 << (8 + row)) != 0 {
                        continue;
                    }
                    values[index] = match (self.control[2] >> (row * 2)) & 3 {
                        1 => clamp(values[index], 0.0, 1.0),
                        3 => clamp(values[index], -1.0, 1.0),
                        _ => values[index],
                    };
                }
                self.registers[indices[index]] = values[index];
            }
        }
    }

    /// VCRSP/VQMUL serialize dot products; prefixes reach only the final
    /// component. Hardware reference vectors: pspautotests/cpu/vfpu/vector,
    /// nan_gen, signed_zero and overlap_vcrsp. Destructive overlap is kept
    /// explicit: snapshotting every input would fabricate a different result.
    fn execute_cross_quaternion(
        &mut self,
        instruction: u32,
        lanes: usize,
    ) -> Result<(), VfpuError> {
        let unsupported = VfpuError::Unsupported { instruction };
        if !matches!(lanes, 3 | 4) {
            return Err(unsupported);
        }
        let destination = (instruction & 127) as u8;
        let source = ((instruction >> 8) & 127) as u8;
        let target = ((instruction >> 16) & 127) as u8;
        let output = Self::vector_registers(destination, lanes)?;
        let source_indices = Self::vector_registers(source, lanes)?;
        let target_indices = Self::vector_registers(target, lanes)?;
        if output[..lanes].iter().any(|index| {
            source_indices[..lanes].contains(index) || target_indices[..lanes].contains(index)
        }) {
            return Err(unsupported);
        }
        let a = self.read_vector(source, lanes)?;
        let b = self.read_vector(target, lanes)?;
        let mut values = [0; 4];
        let target_prefix = if lanes == 3 {
            values[0] = dot(a, [0, b[2], b[1] ^ 0x8000_0000, 0]);
            values[1] = dot(a, [b[2] ^ 0x8000_0000, 0, b[0], 0]);
            // Final dot: s.x*t.y - s.y*t.x, padded to four lanes. Keeping
            // unused terms matters for infinity*zero and prefix constants.
            0x0002_00b1
        } else {
            values[0] = dot(a, [b[3], b[2], b[1] ^ 0x8000_0000, b[0]]);
            values[1] = dot(a, [b[2] ^ 0x8000_0000, b[3], b[0], b[1]]);
            values[2] = dot(a, [b[1], b[0] ^ 0x8000_0000, b[3], b[2]]);
            // Quaternion real component: -s.x*t.x-s.y*t.y-s.z*t.z+s.w*t.w.
            0x0007_00e4
        };
        let a = Self::prefixed(a, self.control[0], 4);
        let b = Self::prefixed(b, (self.control[1] & !0x000f_00ff) | target_prefix, 4);
        values[lanes - 1] = dot(a, b);
        let prefix = self.control[2];
        self.control[2] = ((prefix & 3) << ((lanes - 1) * 2)) | ((prefix & 0x100) << (lanes - 1));
        self.output(destination, lanes, values, true);
        self.consume_prefixes();
        Ok(())
    }

    /// VTFM/VHTFM dimensions come from the opcode, independently of the input
    /// vector-width bits. Homogeneous inputs supply one implicit component.
    /// PSP's shifted VHTFM2/3 destinations are covered by vfpu-docs' manual
    /// vfpu-bugs.c vectors; prefixes affect only the final dot product.
    fn execute_transform(&mut self, instruction: u32, input_lanes: usize) -> Result<(), VfpuError> {
        let unsupported = VfpuError::Unsupported { instruction };
        let side = ((instruction >> 23) & 3) as usize + 1;
        if input_lanes != side && input_lanes + 1 != side {
            return Err(unsupported);
        }
        let homogeneous = input_lanes != side;
        let destination = (instruction & 127) as u8;
        let source = ((instruction >> 8) & 127) as u8;
        let target = ((instruction >> 16) & 127) as u8;
        let mut outputs = Self::vector_registers(destination, side)?;
        if homogeneous && side < 4 && destination & 64 != 0 {
            // The hardware derives the destination offset from the encoded
            // input width: pair shifts to1, triple shifts to2 with wraparound.
            let base = Self::vector_registers(destination & !64, 4)?;
            for lane in 0..side {
                outputs[lane] = base[(input_lanes + lane) & 3];
            }
        }
        let matrix_indices = Self::matrix_registers(source, side)?;
        let vector_indices = Self::vector_registers(target, side)?;
        if outputs[..side].iter().any(|index| {
            vector_indices[..side].contains(index)
                || (0..side)
                    .any(|column| matrix_indices[column * 4..column * 4 + side].contains(index))
        }) {
            return Err(unsupported);
        }
        let matrix = self.read_matrix(source, side)?;
        let vector = self.read_vector(target, side)?;
        let mut wired = [0; 4];
        wired[..input_lanes].copy_from_slice(&vector[..input_lanes]);
        if homogeneous {
            wired[side - 1] = ONE;
        }
        let mut values = [0; 4];
        for lane in 0..side - 1 {
            values[lane] = dot(matrix[lane * 4..lane * 4 + 4].try_into().unwrap(), wired);
        }
        let last = Self::prefixed(
            matrix[(side - 1) * 4..side * 4].try_into().unwrap(),
            self.control[0],
            4,
        );
        // Zero/one components are implemented by forced T constants. Abs and
        // negate flags remain meaningful, including constants in unused lanes.
        let mut prefix = self.control[1];
        for lane in input_lanes..4 {
            prefix = (prefix & !(3 << (lane * 2))) | (1 << (12 + lane));
            if homogeneous && lane == side - 1 {
                prefix |= 1 << (lane * 2);
            }
        }
        values[side - 1] = dot(last, Self::prefixed(vector, prefix, 4));
        for lane in 0..side {
            let mut value = values[lane];
            if lane == side - 1 {
                if self.control[2] & 0x100 != 0 {
                    continue;
                }
                value = match self.control[2] & 3 {
                    1 => clamp(value, 0.0, 1.0),
                    3 => clamp(value, -1.0, 1.0),
                    _ => value,
                };
            }
            self.registers[outputs[lane]] = value;
        }
        self.consume_prefixes();
        Ok(())
    }

    fn execute_matrix(&mut self, instruction: u32, side: usize) -> Result<(), VfpuError> {
        let unsupported = VfpuError::Unsupported { instruction };
        let destination = (instruction & 127) as u8;
        let source = ((instruction >> 8) & 127) as u8;
        let target = ((instruction >> 16) & 127) as u8;
        let family = instruction & 0xff80_0000;
        let unary = instruction >> 16;
        if side < 2 {
            return Err(unsupported);
        }
        let mut values = [0; 16];
        let source_values = self.read_matrix(source, side)?;
        match family {
            0xf000_0000 => {
                let target_values = self.read_matrix(target, side)?;
                // Overlapping matrix multiply outputs corrupt unread source
                // lanes on real hardware; do not silently invent that result.
                if Self::matrix_overlap(destination, source, side)
                    || Self::matrix_overlap(destination, target, side)
                {
                    return Err(unsupported);
                }
                for column in 0..side {
                    for row in 0..side {
                        let mut a: [u32; 4] =
                            source_values[row * 4..row * 4 + 4].try_into().unwrap();
                        let mut b: [u32; 4] = target_values[column * 4..column * 4 + 4]
                            .try_into()
                            .unwrap();
                        if column == side - 1 && row == side - 1 {
                            a = Self::prefixed(a, self.control[0], 4);
                            b = Self::prefixed(b, self.control[1], 4);
                        }
                        values[column * 4 + row] = dot(a, b);
                    }
                }
                self.control[2] = ((self.control[2] & 3) << ((side - 1) * 2))
                    | ((self.control[2] & 0x100) << (side - 1));
            }
            0xf200_0000 => {
                let scalar = self.read_scalar(target)?;
                let mut target_prefix = self.control[1] & !255;
                let scalar_lane = u32::from(target >> 5);
                for lane in 0..4 {
                    target_prefix |= scalar_lane << (lane * 2);
                }
                let b = Self::prefixed([scalar; 4], target_prefix, 4);
                for column in 0..side {
                    let mut a: [u32; 4] = source_values[column * 4..column * 4 + 4]
                        .try_into()
                        .unwrap();
                    if column == side - 1 {
                        a = Self::prefixed(a, self.control[0], 4);
                    }
                    for row in 0..side {
                        values[column * 4 + row] = result(
                            number(a[row])
                                * number(if column == side - 1 { b[row] } else { scalar }),
                        );
                    }
                }
            }
            _ => match unary {
                0xf380 => {
                    values = source_values;
                    let last: [u32; 4] = values[(side - 1) * 4..side * 4].try_into().unwrap();
                    values[(side - 1) * 4..side * 4].copy_from_slice(&Self::prefixed(
                        last,
                        self.control[0],
                        4,
                    ));
                }
                0xf383 | 0xf386 | 0xf387 => {
                    // Matrix initializer saturation hangs actual VFPU
                    // hardware. Keep that unsupported rather than hanging
                    // the host or returning a fabricated matrix.
                    if self.control[2] & 255 != 0 {
                        return Err(unsupported);
                    }
                    for column in 0..side {
                        for row in 0..side {
                            values[column * 4 + row] =
                                if unary == 0xf387 || (unary == 0xf383 && row == column) {
                                    ONE
                                } else {
                                    0
                                };
                        }
                    }
                    let mut prefix = (self.control[0] & !255) | 0xf000;
                    for row in 0..4 {
                        let one = unary == 0xf387 || (unary == 0xf383 && row == side - 1);
                        prefix |= u32::from(one) << (row * 2);
                    }
                    values[(side - 1) * 4..side * 4]
                        .copy_from_slice(&Self::prefixed([0; 4], prefix, 4));
                }
                _ => return Err(unsupported),
            },
        }
        self.matrix_output(destination, side, values);
        self.consume_prefixes();
        Ok(())
    }

    /// Matrices never cross a 4x4 bank (bits 2..4), even with wraparound and transposition.
    /// Two 3x3 or 4x4 matrices in one bank necessarily overlap. Only pairs of 2x2 submatrices
    /// need a comparison of the actual aliases.
    fn matrix_overlap(a: u8, b: u8, side: usize) -> bool {
        if (a ^ b) & 0x1c != 0 {
            return false;
        }
        if side >= 3 {
            return true;
        }
        let aliases = |encoded| {
            let m = Self::matrix_registers(encoded, 2).unwrap();
            [m[0], m[1], m[4], m[5]]
        };
        let b = aliases(b);
        aliases(a).iter().any(|i| b.contains(i))
    }

    /// Advance the entire guest-visible 160-bit RCX state. The LCG/xorshift
    /// components and wider carry rule come from primary hardware research:
    /// https://github.com/hrydgard/ppsspp/issues/16946#issuecomment-1551830337
    /// https://github.com/hrydgard/ppsspp/issues/16946#issuecomment-1567078071
    /// This independent implementation is checked against seeded and directly
    /// written PSP RCX captures, including non-bit carry values after seeding.
    fn random_word(&mut self) -> u32 {
        let words: [u32; 4] = std::array::from_fn(|i| {
            (self.control[8 + i] & 0xffff) | ((self.control[12 + i] & 0xffff) << 16)
        });
        let carry = (0..8).fold(0_u32, |value, i| {
            value | (((self.control[8 + i] >> 16) & 15) << (i * 4))
        });
        let a = words[0].wrapping_mul(69069).wrapping_add(1);
        let mut b = words[1];
        b ^= b << 13;
        b ^= b >> 17;
        b ^= b << 5;
        let c = words[2];
        let d = words[3];
        let next_d = d.wrapping_mul(2).wrapping_add(c).wrapping_add(carry);
        // This is not the ordinary carry from 2*D+C+E. Narrowing it early
        // loses guest-written seed bits and fails the hardware captures.
        let next_carry = ((u64::from(c) + u64::from(d >> 1) + u64::from(carry)) >> 32) as u32;
        let next = [a, b, d, next_d];
        for i in 0..8 {
            self.control[8 + i] = ONE
                | ((next[i % 4] >> ((i / 4) * 16)) & 0xffff)
                | (((next_carry >> (i * 4)) & 15) << 16);
        }
        a.wrapping_add(b).wrapping_add(next_d)
    }

    fn execute_random(&mut self, instruction: u32, lanes: usize) -> Result<(), VfpuError> {
        let unsupported = VfpuError::Unsupported { instruction };
        let operation = instruction >> 16;
        // Source/target-prefix application and consumption on these internal
        // RNG operations is not fully established. Do not discard prefixes
        // silently or mutate RCX before rejecting an unverified combination.
        if self.control[0] != IDENTITY_PREFIX || self.control[1] != IDENTITY_PREFIX {
            return Err(unsupported);
        }
        if operation == 0xd020 {
            if lanes != 1 || self.control[2] != 0 {
                return Err(unsupported);
            }
            // Hardware words D0200400 and D0200004 distinguish vs from vd.
            // The destination field is ignored; the source bits are raw seed
            // bits, including NaN/denormal-looking integer representations.
            let seed = self.read_scalar(((instruction >> 8) & 127) as u8)?;
            for i in 0..8 {
                self.control[8 + i] =
                    ONE | ((seed >> ((i / 4) * 16)) & 0xffff) | (((seed >> (i * 4)) & 15) << 16);
            }
        } else {
            // Draw encodings have no source field. Scalar D is documented;
            // vector D has serialized behavior not covered by a general rule.
            if instruction & 0x7f00 != 0 || (lanes != 1 && self.control[2] != 0) {
                return Err(unsupported);
            }
            let mut values = [0; 4];
            for lane in (0..lanes).rev() {
                let word = self.random_word();
                values[lane] = match operation {
                    0xd021 => word,
                    0xd022 => ONE | (word & 0x007f_ffff),
                    0xd023 => 0x4000_0000 | (word & 0x007f_ffff),
                    _ => unreachable!(),
                };
            }
            self.output((instruction & 127) as u8, lanes, values, true);
        }
        self.consume_prefixes();
        Ok(())
    }

    fn consume_prefixes(&mut self) {
        self.control[0] = IDENTITY_PREFIX;
        self.control[1] = IDENTITY_PREFIX;
        self.control[2] = 0;
    }

    fn prefixed(values: [u32; 4], prefix: u32, lanes: usize) -> [u32; 4] {
        if prefix == IDENTITY_PREFIX && lanes == 4 {
            return values;
        }
        let constants = [0.0_f32, 1.0, 2.0, 0.5, 3.0, 1.0 / 3.0, 0.25, 1.0 / 6.0];
        let mut result = [0; 4];
        for (lane, output) in result.iter_mut().enumerate().take(lanes) {
            let source = ((prefix >> (lane * 2)) & 3) as usize;
            let absolute = prefix & (1 << (8 + lane)) != 0;
            let constant = prefix & (1 << (12 + lane)) != 0;
            let mut value = if constant {
                constants[source + usize::from(absolute) * 4].to_bits()
            } else if source < lanes {
                values[source] & if absolute { 0x7fff_ffff } else { u32::MAX }
            } else {
                0
            };
            if prefix & (1 << (16 + lane)) != 0 {
                value ^= 0x8000_0000;
            }
            *output = value;
        }
        result
    }

    fn input(&self, register: u8, lanes: usize, prefix: usize) -> [u32; 4] {
        let values = self.read_vector(register, lanes).unwrap();
        if self.control[prefix] == IDENTITY_PREFIX {
            values
        } else {
            Self::prefixed(values, self.control[prefix], lanes)
        }
    }

    fn output(&mut self, register: u8, lanes: usize, mut values: [u32; 4], saturation: bool) {
        let indices = Self::vector_registers(register, lanes).unwrap();
        for lane in 0..lanes {
            if self.control[2] & (1 << (8 + lane)) != 0 {
                continue;
            }
            if saturation {
                values[lane] = match (self.control[2] >> (lane * 2)) & 3 {
                    1 => clamp(values[lane], 0.0, 1.0),
                    3 => clamp(values[lane], -1.0, 1.0),
                    _ => values[lane],
                };
            }
            self.registers[indices[lane]] = values[lane];
        }
    }

    /// Executes an arithmetic/prefix/control instruction. CPU branches and
    /// memory transfers live in the CPU/bus; unsupported words leave state
    /// and all pending prefixes intact.
    pub fn execute(&mut self, instruction: u32) -> Result<(), VfpuError> {
        let unsupported = VfpuError::Unsupported { instruction };
        let destination = (instruction & 127) as u8;
        let source = ((instruction >> 8) & 127) as u8;
        let target = ((instruction >> 16) & 127) as u8;
        let lanes = 1 + ((instruction >> 7) & 1) as usize + ((instruction >> 14) & 2) as usize;
        let family = instruction & 0xff80_0000;
        let unary = instruction >> 16;

        if let 0xdc..=0xde = instruction >> 24 {
            self.write_control(((instruction >> 24) - 0xdc) as u8, instruction)?;
            return Ok(());
        }
        // All FFFFxxxx words encode VSYNC with an immediate. There is no
        // pipeline to wait for in an instruction-at-a-time interpreter.
        if instruction >> 16 == 0xffff {
            return Ok(());
        }
        if matches!(unary, 0xd020..=0xd023) {
            return self.execute_random(instruction, lanes);
        }
        if instruction & 0xffe0_0000 == 0xd060_0000 {
            // VCST ignores S/T prefixes, applies D, then consumes all three.
            // Encodings/constant values are hardware facts cross-checked with
            // PSP VFPU docs and PPSSPP Core/MIPS/MIPS.cpp (cst_constants).
            const CONSTANTS: [u32; 32] = [
                0, 0x7f7fffff, 0x3fb504f3, 0x3f3504f3, 0x3f906eba, 0x3f22f983, 0x3ea2f983,
                0x3f490fdb, 0x3fc90fdb, 0x40490fdb, 0x402df854, 0x3fb8aa3b, 0x3ede5bd9, 0x3f317218,
                0x40135d8e, 0x40c90fdb, 0x3f060a92, 0x3e9a209b, 0x40549a78, 0x3f5db3d7, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0,
            ];
            let value = CONSTANTS[(instruction >> 16 & 31) as usize];
            self.output(destination, lanes, [value; 4], true);
            self.consume_prefixes();
            return Ok(());
        }
        if instruction & 0xffff_0080 == 0xd050_0000 {
            let index = ((instruction >> 8) & 127) as u8;
            self.write_scalar(destination, self.read_control(index)?)?;
            return Ok(());
        }
        if instruction & 0xffff_8000 == 0xd051_0000 {
            self.write_control((instruction & 127) as u8, self.read_scalar(source)?)?;
            return Ok(());
        }
        if matches!(family, 0xdf00_0000 | 0xdf80_0000) {
            let value = if family == 0xdf00_0000 {
                (i32::from(instruction as i16) as f32).to_bits()
            } else {
                half_to_float(instruction as u16)
            };
            self.output(target, 1, [value, 0, 0, 0], true);
            self.consume_prefixes();
            return Ok(());
        }
        if instruction & 0xffe0_0000 == 0xf3a0_0000 {
            if lanes < 2 {
                return Err(unsupported);
            }
            // Hardware vrot.expected covers all 32 immediates and serialized
            // source overlap. S modifies sine only, ignoring its negate bit;
            // cosine reads the original angle or an overlapping interim lane.
            let immediate = (instruction >> 16) & 31;
            let cosine_lane = (immediate & 3) as usize;
            let sine_lane = ((immediate >> 2) & 3) as usize;
            let angle = self.read_scalar(source)?;
            let prefixed = Self::prefixed([angle, 0, 0, 0], self.control[0] & !0x10000, 1)[0];
            let mut sine = special_function(0xd012, prefixed);
            if immediate & 16 != 0 {
                sine ^= 0x8000_0000;
            }
            // Cross-check: PPSSPP InterpreterVFPU::Int_Vrot records T's
            // invalid-swizzle interaction only when the S prefix is active.
            if invalid_swizzle(self.control[0], 0, 1)
                || (self.control[0] != IDENTITY_PREFIX && invalid_swizzle(self.control[1], 0, 1))
            {
                sine = 0;
            }
            let mut values = if sine_lane == cosine_lane {
                [sine; 4]
            } else {
                [0; 4]
            };
            values[sine_lane] = sine;
            let indices = Self::vector_registers(destination, lanes)?;
            let cosine_input = indices[..lanes]
                .iter()
                .position(|&index| index == usize::from(source))
                .map_or(angle, |lane| values[lane]);
            values[cosine_lane] = special_function(0xd013, cosine_input);
            // D mask/saturation work on every written lane except cosine's.
            self.control[2] &= !((3 << (cosine_lane * 2)) | (0x100 << cosine_lane));
            self.output(destination, lanes, values, true);
            self.consume_prefixes();
            return Ok(());
        }
        if matches!(family, 0xf080_0000 | 0xf100_0000 | 0xf180_0000) {
            return self.execute_transform(instruction, lanes);
        }
        if family == 0xf280_0000 {
            return self.execute_cross_quaternion(instruction, lanes);
        }
        if matches!(family, 0xf000_0000 | 0xf200_0000 | 0xf380_0000) {
            return self.execute_matrix(instruction, lanes);
        }

        let mut a = self.input(source, lanes, 0);
        let mut b = self.input(target, lanes, 1);
        let mut values = [0; 4];
        let mut output_lanes = lanes;
        let mut saturation = true;
        match family {
            0x6000_0000 | 0x6080_0000 | 0x6380_0000 | 0x6400_0000 => {
                if family == 0x6380_0000 {
                    // Division is serialized: only its last lane receives
                    // lane-x S/T/D prefixes.
                    a = self.read_vector(source, lanes)?;
                    b = self.read_vector(target, lanes)?;
                    a[lanes - 1] = Self::prefixed([a[lanes - 1], 0, 0, 0], self.control[0], 1)[0];
                    b[lanes - 1] = Self::prefixed([b[lanes - 1], 0, 0, 0], self.control[1], 1)[0];
                }
                for lane in 0..lanes {
                    let x = number(a[lane]);
                    let y = number(b[lane]);
                    values[lane] = result(match family {
                        0x6000_0000 => x + y,
                        0x6080_0000 => x - y,
                        0x6400_0000 => x * y,
                        _ => x / y,
                    });
                    if family != 0x6380_0000
                        && (invalid_swizzle(self.control[0], lane, lanes)
                            || invalid_swizzle(self.control[1], lane, lanes))
                    {
                        values[lane] = 0;
                    }
                }
                if family == 0x6380_0000 {
                    if invalid_swizzle(self.control[0], 0, 1)
                        || invalid_swizzle(self.control[1], 0, 1)
                    {
                        values[lanes - 1] = 0;
                    }
                    let prefix = self.control[2];
                    self.control[2] =
                        ((prefix & 3) << ((lanes - 1) * 2)) | ((prefix & 0x100) << (lanes - 1));
                }
            }
            0x6480_0000 | 0x6600_0000 | 0x6700_0000 => {
                let raw_a = self.read_vector(source, lanes)?;
                let raw_b = self.read_vector(target, lanes)?;
                a = Self::prefixed(raw_a, self.control[0], 4);
                b = Self::prefixed(raw_b, self.control[1], 4);
                if family == 0x6600_0000 {
                    let shift = (lanes - 1) * 2;
                    let prefix =
                        (self.control[0] & !(3 << shift)) | (1 << shift) | (1 << (12 + lanes - 1));
                    a = Self::prefixed(raw_a, prefix, 4);
                }
                if family == 0x6700_0000 {
                    if lanes != 2 {
                        return Err(unsupported);
                    }
                    a[1] ^= 0x8000_0000;
                    b = Self::prefixed(raw_b, (self.control[1] & !15) | 1, 4);
                }
                values[0] = dot(a, b);
                output_lanes = 1;
            }
            0x6500_0000 => {
                let scalar = self.read_scalar(target)?;
                let scalar_lane = u32::from(target >> 5);
                let mut prefix = self.control[1] & !255;
                for lane in 0..4 {
                    prefix |= scalar_lane << (lane * 2);
                }
                b = Self::prefixed([scalar; 4], prefix, 4);
                for lane in 0..lanes {
                    values[lane] = result(number(a[lane]) * number(b[lane]));
                }
            }
            0x6680_0000 => {
                if lanes != 3 {
                    return Err(unsupported);
                }
                for lane in 0..3 {
                    values[lane] = result(number(a[(lane + 1) % 3]) * number(b[(lane + 2) % 3]));
                }
            }
            0x6c00_0000 => {
                let condition = instruction & 15;
                let mut flags = 0;
                for lane in 0..lanes {
                    let x = number(a[lane]);
                    let y = number(b[lane]);
                    let yes = match condition {
                        0 => false,
                        1 => x == y,
                        2 => x < y,
                        3 => x <= y,
                        4 => true,
                        5 => x != y,
                        6 => x >= y,
                        7 => x > y,
                        8 => x == 0.0,
                        9 => x.is_nan(),
                        10 => x.is_infinite(),
                        11 => !x.is_finite(),
                        12 => x != 0.0,
                        13 => !x.is_nan(),
                        14 => !x.is_infinite(),
                        _ => x.is_finite(),
                    };
                    flags |= u32::from(yes) << lane;
                }
                let lane_mask = (1 << lanes) - 1;
                let affected = lane_mask | 0x30;
                flags |= u32::from(flags != 0) << 4;
                flags |= u32::from(flags & lane_mask == lane_mask) << 5;
                self.control[3] = (self.control[3] & !affected) | flags;
                self.consume_prefixes();
                return Ok(());
            }
            0x6d00_0000 | 0x6d80_0000 => {
                for lane in 0..lanes {
                    let select_a = if family == 0x6d00_0000 {
                        order(a[lane]) < order(b[lane])
                    } else {
                        order(a[lane]) > order(b[lane])
                    };
                    values[lane] = if select_a { a[lane] } else { b[lane] };
                }
            }
            0x6e80_0000 | 0x6f00_0000 | 0x6f80_0000 => {
                for lane in 0..lanes {
                    let x = number(a[lane]);
                    let y = number(b[lane]);
                    let value: f32 = match family {
                        0x6e80_0000 => {
                            // When the difference is NaN (a NaN, or infinities of one sign), NaN and
                            // infinity rank as numbers beyond every finite one, by signed magnitude, as
                            // in VMIN/VMAX (PPSSPP's Int_Vscmp).
                            let ordering = if (x - y).is_nan() {
                                let signed = |bits: u32| {
                                    let magnitude = i64::from(bits & 0x7fff_ffff);
                                    if bits & 0x8000_0000 != 0 { -magnitude } else { magnitude }
                                };
                                signed(a[lane]).cmp(&signed(b[lane]))
                            } else {
                                x.partial_cmp(&y).unwrap()
                            };
                            match ordering {
                                std::cmp::Ordering::Less => -1.0,
                                std::cmp::Ordering::Greater => 1.0,
                                std::cmp::Ordering::Equal => 0.0,
                            }
                        }
                        0x6f00_0000 => {
                            if x >= y {
                                1.0
                            } else {
                                0.0
                            }
                        }
                        _ => {
                            if x < y {
                                1.0
                            } else {
                                0.0
                            }
                        }
                    };
                    values[lane] = value.to_bits();
                }
                // D's saturation applies (PPSSPP's Int_Vscmp; Metal Gear Solid: Peace Walker clamps VSCMP's -1
                // to 0 with it); VSGE and VSLT give 0 or 1, which no saturation changes.
            }
            _ if matches!(instruction >> 21, 0x690..=0x694) => {
                let kind = (instruction >> 21) & 31;
                let scale = ((instruction >> 16) & 31) as i32;
                for lane in 0..lanes {
                    values[lane] = if kind == 20 {
                        (((a[lane] as i32) as f32) * 2.0_f32.powi(-scale)).to_bits()
                    } else {
                        let x = f64::from(number(a[lane])) * 2.0_f64.powi(scale);
                        let integer = match kind {
                            16 => x.round_ties_even(),
                            17 => x.trunc(),
                            18 => x.ceil(),
                            _ => x.floor(),
                        };
                        if integer.is_nan() {
                            i32::MAX as u32
                        } else {
                            (integer as i32) as u32
                        }
                    };
                }
                saturation = kind == 20;
            }
            _ if instruction & 0xfff0_0000 == 0xd2a0_0000 => {
                let condition = ((instruction >> 16) & 7) as u8;
                let on_false = instruction & (1 << 19) != 0;
                let previous = self.input(destination, lanes, 1);
                for lane in 0..lanes {
                    let selected = self.condition(if condition == 6 {
                        lane as u8
                    } else {
                        condition
                    }) != on_false;
                    values[lane] = if selected { a[lane] } else { previous[lane] };
                }
            }
            _ => match unary {
                0xd000 => values = a,
                0xd001 | 0xd002 => {
                    // These operations rewrite prefix abs/negate bits, so
                    // existing negate is retained by VABS and set by VNEG.
                    let prefix = self.control[0] | if unary == 0xd001 { 0x0f00 } else { 0xf0000 };
                    values = Self::prefixed(self.read_vector(source, lanes)?, prefix, lanes);
                }
                0xd003 | 0xd006 | 0xd007 => {
                    let identity_lane = usize::from(destination) & if lanes == 2 { 1 } else { 3 };
                    let mut prefix = self.control[0] & !0x0000_00ff;
                    prefix |= 0xf000;
                    for lane in 0..lanes {
                        let one = unary == 0xd007 || (unary == 0xd003 && lane == identity_lane);
                        prefix |= u32::from(one) << (2 * lane);
                    }
                    values = Self::prefixed([0; 4], prefix, lanes);
                }
                0xd004 | 0xd005 => {
                    for lane in 0..lanes {
                        values[lane] =
                            clamp(a[lane], if unary == 0xd004 { 0.0 } else { -1.0 }, 1.0);
                    }
                    saturation = unary != 0xd005;
                }
                0xd010..=0xd018 | 0xd01a | 0xd01c => {
                    let source_indices = Self::vector_registers(source, lanes)?;
                    let destination_indices = Self::vector_registers(destination, lanes)?;
                    if source_indices[..lanes] != destination_indices[..lanes]
                        && source_indices[..lanes]
                            .iter()
                            .any(|index| destination_indices[..lanes].contains(index))
                    {
                        return Err(unsupported);
                    }
                    // The SFU serializes vector lanes as individual scalar ops.
                    // Only the last one receives prefix position x, as VDIV does.
                    a = self.read_vector(source, lanes)?;
                    let prefix = self.control[0]
                        & if matches!(unary, 0xd018 | 0xd01a | 0xd01c) {
                            !0x0001_0000
                        } else {
                            u32::MAX
                        };
                    a[lanes - 1] = Self::prefixed([a[lanes - 1], 0, 0, 0], prefix, 1)[0];
                    for lane in 0..lanes {
                        values[lane] = special_function(unary, a[lane]);
                    }
                    if invalid_swizzle(self.control[0], 0, 1) {
                        values[lanes - 1] = 0;
                    }
                    let prefix = self.control[2];
                    self.control[2] =
                        ((prefix & 3) << ((lanes - 1) * 2)) | ((prefix & 0x100) << (lanes - 1));
                }
                0xd033 => {
                    // PSP hardware convert.expected and PSP-3000 prefix_compat:
                    // unpack one/two prefixed raw words into two/four floats.
                    // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/convert.expected#L100
                    // https://github.com/pspdev/vfpu-docs/blob/f283bbb8d2ed39b6fa3414bd9f62632143b63e06/docs/reference-outputs/prefix_compat.txt#L256
                    if lanes > 2 || (0..lanes).any(|i| invalid_swizzle(self.control[0], i, lanes)) {
                        return Err(unsupported);
                    }
                    for lane in 0..lanes {
                        values[lane * 2] = half_to_float(a[lane] as u16);
                        values[lane * 2 + 1] = half_to_float((a[lane] >> 16) as u16);
                    }
                    output_lanes = lanes * 2;
                }
                0xd03a | 0xd03b => {
                    // VUS2I/VS2I.s/p unpack each word's two 16-bit halves, low first, into the top of two
                    // integers: VS2I as they are (Gran Turismo), VUS2I as unsigned 31-bit fractions. S
                    // applies to the raw words, as for VH2F (PPSSPP's Int_Vx2i).
                    if lanes > 2 || (0..lanes).any(|i| invalid_swizzle(self.control[0], i, lanes)) {
                        return Err(unsupported);
                    }
                    for lane in 0..lanes {
                        let (low, high) = (a[lane] & 0xffff, a[lane] & 0xffff_0000);
                        (values[lane * 2], values[lane * 2 + 1]) =
                            if unary == 0xd03b { (low << 16, high) } else { (low << 15, high >> 1) };
                    }
                    output_lanes = lanes * 2;
                }
                0xd038 | 0xd039 => {
                    if lanes != 1 {
                        return Err(unsupported);
                    }
                    // Physical PSP convert.expected: low byte first, S on
                    // the raw scalar before unpacking, D on all four outputs.
                    // VUC2I is a repeated-byte fraction, not simply byte<<23.
                    // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/convert.expected#L2
                    // The measured prefix-consumption case has invalid S.y
                    // plus negate: all outputs are zero, even VUC2I's top
                    // lane. Invalid swizzles therefore bypass sign changes.
                    let packed = if invalid_swizzle(self.control[0], 0, 1) {
                        0
                    } else {
                        a[0]
                    };
                    for (lane, value) in values.iter_mut().enumerate() {
                        let byte = (packed >> (lane * 8)) & 255;
                        *value = if unary == 0xd038 {
                            (byte * 0x0101_0101) >> 1
                        } else {
                            byte << 24
                        };
                    }
                    output_lanes = 4;
                }
                0xd03c => {
                    if lanes != 4 {
                        return Err(unsupported);
                    }
                    // VI2UC.q packs signed 31-bit fractions into four bytes.
                    // Prefix S operates on the raw bits before the integer
                    // shift; D masks/saturates the resulting scalar as fp32.
                    // All register overlaps are hardware-tested as valid.
                    for (lane, bits) in a.iter().copied().enumerate() {
                        if bits & 0x8000_0000 == 0 {
                            values[0] |= (bits >> 23) << (lane * 8);
                        }
                    }
                    output_lanes = 1;
                }
                0xd059..=0xd05b => {
                    // VT4444, VT5551 and VT5650 pack four RGBA8888 colours, whatever the size bits say,
                    // into four 16-bit ones, the first lowest: a pair, or one word for the single form
                    // (Star Wars: Battlefront II; PPSSPP's Int_ColorConv). S applies to the raw colours.
                    let colours = Self::prefixed(self.read_vector(source, 4)?, self.control[0], 4);
                    let packed: Vec<u32> = colours
                        .iter()
                        .map(|&c| {
                            let [r, g, b, a] = c.to_le_bytes().map(u32::from);
                            match unary {
                                0xd059 => (a >> 4) << 12 | (b >> 4) << 8 | (g >> 4) << 4 | r >> 4,
                                0xd05a => (a >> 7) << 15 | (b >> 3) << 10 | (g >> 3) << 5 | r >> 3,
                                _ => (b >> 3) << 11 | (g >> 2) << 5 | r >> 3,
                            }
                        })
                        .collect();
                    values[0] = packed[0] | packed[1] << 16;
                    values[1] = packed[2] | packed[3] << 16;
                    output_lanes = if lanes == 1 { 1 } else { 2 };
                }
                0xd03d => {
                    if lanes != 4 {
                        return Err(unsupported);
                    }
                    // VI2C.q packs the top byte of four signed integers, the first lowest.
                    for (lane, bits) in a.iter().copied().enumerate() {
                        values[0] |= (bits >> 24) << (lane * 8);
                    }
                    output_lanes = 1;
                }
                0xd03e => {
                    if !matches!(lanes, 2 | 4) {
                        return Err(unsupported);
                    }
                    // VI2US.p/q packs each pair of signed 31-bit fractions into two unsigned 16-bit
                    // halves, the first low; a negative one is 0 (as VI2UC).
                    let half = |bits: u32| if bits & 0x8000_0000 != 0 { 0 } else { bits >> 15 };
                    for pair in 0..lanes / 2 {
                        values[pair] = half(a[pair * 2]) | (half(a[pair * 2 + 1]) << 16);
                    }
                    output_lanes = lanes / 2;
                }
                0xd03f => {
                    if !matches!(lanes, 2 | 4) {
                        return Err(unsupported);
                    }
                    // VI2S.p/q packs each pair of signed 32-bit integers into one word of their upper
                    // halves, the first in the low half (Tekken 6); prefixes as VI2UC.
                    for pair in 0..lanes / 2 {
                        values[pair] = (a[pair * 2] >> 16) | (a[pair * 2 + 1] & 0xffff_0000);
                    }
                    output_lanes = lanes / 2;
                }
                0xd042 | 0xd043 => {
                    if (unary == 0xd042 && !matches!(lanes, 2 | 4))
                        || (unary == 0xd043 && lanes != 4)
                    {
                        return Err(unsupported);
                    }
                    // Butterfly lanes add two reads of the same vector. S
                    // forces subtraction signs; T forces the partner swizzle,
                    // retaining its abs/constant/negate flags. This wiring is
                    // cross-checked with PPSSPP's Int_Vbfy; ordinary input
                    // prefixing is not equivalent to prefixing both operands.
                    // https://github.com/hrydgard/ppsspp/blob/3ca9da090a90f85a784b894c53e3e77b4c97513c/Core/MIPS/InterpreterVFPU.cpp#L1261
                    let (negate, swizzle) = if unary == 0xd042 {
                        (0x000a_0000, 0xb1) // [x,-y,z,-w] + [y,x,w,z].
                    } else {
                        (0x000c_0000, 0x4e) // [x,y,-z,-w] + [z,w,x,y].
                    };
                    let raw = self.read_vector(source, lanes)?;
                    a = Self::prefixed(raw, self.control[0] | negate, lanes);
                    b = Self::prefixed(raw, (self.control[1] & !255) | swizzle, lanes);
                    for lane in 0..lanes {
                        values[lane] = result(number(a[lane]) + number(b[lane]));
                    }
                }
                0xd044 => {
                    // PSP-3000 prefix_compat reports swizzle/abs/constants,
                    // but not negate: the instruction forces subtraction.
                    // Nonidentity T is deliberately outside this verified
                    // subset; its internal constant-path behavior is not
                    // established by the available hardware vectors.
                    if self.control[1] != IDENTITY_PREFIX
                        || (0..lanes).any(|lane| invalid_swizzle(self.control[0], lane, lanes))
                    {
                        return Err(unsupported);
                    }
                    let prefix = self.control[0] & !0x000f_0000;
                    a = Self::prefixed(self.read_vector(source, lanes)?, prefix, lanes);
                    for lane in 0..lanes {
                        values[lane] = if number(a[lane]).is_nan() {
                            // specials.expected confirms positive canonical
                            // NaN for both signs of the input NaN.
                            NAN
                        } else {
                            result(1.0 - number(a[lane]))
                        };
                    }
                }
                0xd046 | 0xd047 => {
                    a = Self::prefixed(self.read_vector(source, lanes)?, self.control[0], 4);
                    let mut prefix = self.control[1] & !255;
                    let (selector, absolute) = if unary == 0xd046 {
                        (1, false)
                    } else {
                        match lanes {
                            1 => (0, false),
                            2 => (3, false),
                            3 => (1, true),
                            _ => (2, true),
                        }
                    };
                    if unary == 0xd047 {
                        prefix &= !0xf00;
                    }
                    prefix |= 0xf000;
                    for lane in 0..4 {
                        prefix |= (selector << (lane * 2)) | (u32::from(absolute) << (8 + lane));
                    }
                    values[0] = dot(a, Self::prefixed([0; 4], prefix, 4));
                    output_lanes = 1;
                }
                0xd04a => {
                    for lane in 0..lanes {
                        values[lane] = if a[lane] & 0x7fff_ffff == 0 {
                            0
                        } else if a[lane] >> 31 == 0 {
                            ONE
                        } else {
                            ONE | 0x8000_0000
                        };
                    }
                }
                _ => return Err(unsupported),
            },
        }
        self.output(destination, output_lanes, values, saturation);
        self.consume_prefixes();
        Ok(())
    }
}

fn invalid_swizzle(prefix: u32, lane: usize, lanes: usize) -> bool {
    prefix & (1 << (12 + lane)) == 0 && ((prefix >> (lane * 2)) & 3) as usize >= lanes
}

/// PSP SFU edge cases are represented as bits, so the host never quiets the
/// VFPU's signaling NaN or supplies its own platform-specific NaN sign. Finite
/// arithmetic uses host math; PSP lookup/interpolation precision is not modeled.
fn special_function(operation: u32, bits: u32) -> u32 {
    const SIGN: u32 = 0x8000_0000;
    const INFINITY: u32 = 0x7f80_0000;
    let sign = bits & SIGN;
    let magnitude = bits & !SIGN;
    let x = number(bits);
    match operation {
        0xd010 | 0xd018 => {
            let value = if magnitude < 0x0080_0000 {
                sign | INFINITY
            } else if magnitude > INFINITY {
                sign | NAN
            } else {
                result(1.0 / x)
            };
            value ^ if operation == 0xd018 { SIGN } else { 0 }
        }
        0xd011 => {
            if magnitude < 0x0080_0000 {
                sign | INFINITY
            } else if sign != 0 {
                SIGN | NAN
            } else if magnitude > INFINITY {
                NAN
            } else {
                result(1.0 / x.sqrt())
            }
        }
        0xd012 | 0xd013 | 0xd01a => {
            let value = if magnitude >= INFINITY {
                NAN | if operation == 0xd013 { 0 } else { sign }
            } else {
                special_trig(bits, operation == 0xd013)
            };
            value ^ if operation == 0xd01a { SIGN } else { 0 }
        }
        0xd014 | 0xd01c => {
            let x = if operation == 0xd01c { -x } else { x };
            if x.is_nan() {
                NAN
            } else if x <= -126.0 {
                0
            } else if x >= 128.0 {
                INFINITY
            } else {
                result(x.exp2())
            }
        }
        0xd015 => {
            if magnitude < 0x0080_0000 {
                SIGN | INFINITY
            } else if sign != 0 || magnitude > INFINITY {
                NAN
            } else {
                result(x.log2())
            }
        }
        0xd016 => {
            if magnitude < 0x0080_0000 {
                0
            } else if sign != 0 || magnitude > INFINITY {
                NAN
            } else {
                result(x.sqrt())
            }
        }
        0xd017 => {
            if magnitude > ONE {
                sign | NAN
            } else if magnitude < 0x3400_0000 {
                sign
            } else {
                result(x.asin() / std::f32::consts::FRAC_PI_2)
            }
        }
        _ => unreachable!("only decoded special functions reach this helper"),
    }
}

/// Trigonometric inputs are quarter turns. Reduce them before host sine so
/// exact quarter turns keep the PSP's exact units and signed-zero endpoints.
/// PSP's truncated small-angle input and large-exponent reduction datapath are
/// not bit-exact here; finite non-endpoint results use host f32 sine.
fn special_trig(bits: u32, cosine: bool) -> u32 {
    let negative = bits >> 31 != 0;
    let magnitude = number(bits & 0x7fff_ffff);
    let phase = f64::from(magnitude) % 4.0;
    let (angle, sign) = if cosine {
        if phase < 1.0 {
            (1.0 - phase, false)
        } else if phase < 2.0 {
            (phase - 1.0, true)
        } else if phase < 3.0 {
            (3.0 - phase, true)
        } else {
            (phase - 3.0, false)
        }
    } else if phase < 1.0 {
        (phase, negative)
    } else if phase < 2.0 {
        (2.0 - phase, negative)
    } else if phase < 3.0 {
        (phase - 2.0, !negative)
    } else {
        (4.0 - phase, !negative)
    };
    let value = if angle == 0.0 {
        0
    } else if angle == 1.0 {
        ONE
    } else {
        result(((angle as f32) * std::f32::consts::FRAC_PI_2).sin())
    };
    value | (u32::from(sign) << 31)
}

fn number(bits: u32) -> f32 {
    f32::from_bits(if bits & 0x7f80_0000 == 0 {
        bits & 0x8000_0000
    } else {
        bits
    })
}

fn result(value: f32) -> u32 {
    if value.is_nan() {
        NAN | (value.to_bits() & 0x8000_0000)
    } else if value.is_subnormal() {
        value.to_bits() & 0x8000_0000
    } else {
        value.to_bits()
    }
}

fn clamp(bits: u32, minimum: f32, maximum: f32) -> u32 {
    let value = f32::from_bits(bits);
    if value.is_nan() {
        bits
    } else if value <= minimum {
        minimum.to_bits()
    } else if value >= maximum {
        maximum.to_bits()
    } else {
        bits
    }
}

fn order(bits: u32) -> i32 {
    let magnitude = bits & 0x7fff_ffff;
    let magnitude = if magnitude < 0x0080_0000 {
        0
    } else {
        magnitude as i32
    };
    if bits >> 31 == 0 {
        magnitude
    } else {
        -magnitude
    }
}

/// The VFPU dot accumulator keeps two guard bits, aligns by truncation and
/// rounds the final sum to nearest-even. This is deliberately integer math:
/// a host multiply-add chain does not match cancellation on the VFPU.
fn dot(a: [u32; 4], b: [u32; 4]) -> u32 {
    let mut maximum_exponent = 0;
    let mut products = [(0_u64, 0_u32, false); 4];
    let mut infinity_sign = None;
    for lane in 0..4 {
        // The exponent checks below already treat every subnormal as zero.
        let x = a[lane];
        let y = b[lane];
        let ex = (x >> 23) & 255;
        let ey = (y >> 23) & 255;
        let negative = (x ^ y) >> 31 != 0;
        if ex == 255 || ey == 255 {
            if f32::from_bits(x).is_nan() || f32::from_bits(y).is_nan() || ex == 0 || ey == 0 {
                return NAN;
            }
            if infinity_sign.is_some_and(|previous| previous != negative) {
                return NAN;
            }
            infinity_sign = Some(negative);
        } else if ex != 0 && ey != 0 {
            let mantissa =
                u64::from((x & 0x7f_ffff) | 0x80_0000) * u64::from((y & 0x7f_ffff) | 0x80_0000);
            let kept = (mantissa >> 21) | u64::from(mantissa & 0x1f_ffff != 0);
            products[lane] = (kept, ex + ey, negative);
            maximum_exponent = maximum_exponent.max(ex + ey);
        }
    }
    if let Some(negative) = infinity_sign {
        return 0x7f80_0000 | (u32::from(negative) << 31);
    }
    let mut total = 0_i64;
    for (mantissa, exponent, negative) in products {
        let aligned = (mantissa >> (maximum_exponent - exponent).min(63)) as i64;
        total += if negative { -aligned } else { aligned };
    }
    let sign = u32::from(total < 0) << 31;
    let magnitude = total.unsigned_abs() >> 2;
    if magnitude == 0 {
        return sign;
    }
    let length = 64 - magnitude.leading_zeros();
    let mut exponent = maximum_exponent as i32 - 277 + length as i32 - 1;
    let mut significand = if length <= 24 {
        magnitude << (24 - length)
    } else {
        let shift = length - 24;
        let quotient = magnitude >> shift;
        let remainder = magnitude & ((1 << shift) - 1);
        quotient
            + u64::from(
                remainder > (1 << (shift - 1))
                    || (remainder == (1 << (shift - 1)) && quotient & 1 != 0),
            )
    };
    if significand >= 1 << 24 {
        significand >>= 1;
        exponent += 1;
    }
    if exponent < -126 {
        sign
    } else if exponent > 127 {
        sign | 0x7f80_0000
    } else {
        sign | (((exponent + 127) as u32) << 23) | (significand as u32 & 0x7f_ffff)
    }
}

fn half_to_float(value: u16) -> u32 {
    let sign = u32::from(value & 0x8000) << 16;
    let exponent = (value >> 10) & 31;
    let mantissa = u32::from(value & 1023);
    match exponent {
        // Hardware VFIM and VH2F both flush half subnormals to signed zero.
        // NaN payloads below stay in the low ten bits instead of IEEE shifting.
        // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/vfim.expected
        0 => sign,
        31 => sign | 0x7f80_0000 | mantissa,
        _ => sign | ((u32::from(exponent) + 112) << 23) | (mantissa << 13),
    }
}

#[test]
fn matrix_overlap_matches_every_pair_of_physical_register_sets() {
    for side in 2..=4 {
        let aliases = |encoded| {
            let m = Vfpu::matrix_registers(encoded, side).unwrap();
            let mut mask = 0_u128;
            for column in 0..side {
                for row in 0..side {
                    mask |= 1 << m[column * 4 + row];
                }
            }
            mask
        };
        let masks: Vec<_> = (0..128).map(aliases).collect();
        for a in 0..128 {
            for b in 0..128 {
                assert_eq!(
                    Vfpu::matrix_overlap(a, b, side),
                    masks[a as usize] & masks[b as usize] != 0,
                    "side {side}, {a} versus {b}"
                );
            }
        }
    }
}
