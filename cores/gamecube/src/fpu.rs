//! Gekko scalar and paired-single floating point execution.
//!
//! Registers keep two double-width bit representations, including NaN payloads.
//! Scalar double operations preserve ps1; single operations and lfs broadcast.
//! Semantics and encodings follow IBM Gekko User's Manual chapters 2 and 12.
//! Arithmetic uses the host IEEE operations. Exception flags cover the common
//! invalid/zero-divide/overflow cases; precise double rounding, enabled traps,
//! NI arithmetic and the hardware reciprocal estimate tables remain approximate.

use crate::cpu::{Cpu, CpuError};
use crate::memory::Memory;

const FX: u32 = 0x8000_0000;
const FEX: u32 = 0x4000_0000;
const VX: u32 = 0x2000_0000;
const OX: u32 = 0x1000_0000;
const UX: u32 = 0x0800_0000;
const ZX: u32 = 0x0400_0000;
const XX: u32 = 0x0200_0000;
const VXSNAN: u32 = 0x0100_0000;
const VXISI: u32 = 0x0080_0000;
const VXIDI: u32 = 0x0040_0000;
const VXZDZ: u32 = 0x0020_0000;
const VXIMZ: u32 = 0x0010_0000;
const VXVC: u32 = 0x0008_0000;
const FR: u32 = 0x0004_0000;
const FI: u32 = 0x0002_0000;
const VXSQRT: u32 = 0x0000_0200;
const VXCVI: u32 = 0x0000_0100;
const INVALID: u32 = 0x01f8_0700;
const SIGN: u64 = 1 << 63;
const QUIET: u64 = 1 << 51;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fpu {
    pub registers: [[u64; 2]; 32],
    pub fpscr: u32,
}

impl Fpu {
    /// Executes an FPU instruction without advancing the CPU's PC. GQRs are
    /// authoritative in `cpu.spr[912..920]`, shared with mfspr/mtspr.
    pub fn execute(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
        instruction: u32,
    ) -> Result<(), CpuError> {
        let op = instruction >> 26;
        let d = ((instruction >> 21) & 31) as usize;
        let a = ((instruction >> 16) & 31) as usize;
        let b = ((instruction >> 11) & 31) as usize;
        let xo = (instruction >> 1) & 1023;
        let rc = instruction & 1 != 0;
        let invalid = || CpuError::InvalidInstruction {
            pc: cpu.pc,
            instruction,
        };
        let unsupported = || CpuError::UnsupportedInstruction {
            pc: cpu.pc,
            instruction,
        };

        if (48..=55).contains(&op) || op == 31 {
            return self.scalar_memory(cpu, memory, instruction);
        }
        if op == 4 && xo == 1014 {
            if d != 0 || rc {
                return Err(invalid());
            }
            let address = (if a == 0 { 0 } else { cpu.gpr[a] }).wrapping_add(cpu.gpr[b]) & !31;
            return memory
                .fill(address, 32, 0)
                .map_err(|source| CpuError::Memory { pc: cpu.pc, source });
        }
        if matches!(op, 56 | 57 | 60 | 61) || (op == 4 && matches!(xo & 63, 6 | 7 | 38 | 39)) {
            return self.quantized_memory(cpu, memory, instruction);
        }
        if op == 4 {
            return self.paired(cpu, instruction);
        }
        if op != 59 && op != 63 {
            return Err(unsupported());
        }
        if op == 63 {
            match xo {
                0 | 32 => {
                    if rc || instruction & 0x0060_0000 != 0 {
                        return Err(invalid());
                    }
                    self.compare(
                        cpu,
                        (d >> 2) as u32,
                        self.registers[a][0],
                        self.registers[b][0],
                        xo == 32,
                    );
                    return Ok(());
                }
                12 => {
                    if a != 0 {
                        return Err(invalid());
                    }
                    let bits = self.registers[b][0];
                    self.fpscr &= !(FI | FR);
                    self.check_snan(&[bits]);
                    let result = self.single(f64::from_bits(bits));
                    self.registers[d] = [result.to_bits(); 2];
                    self.result_flags(result, true);
                }
                14 | 15 => {
                    if a != 0 {
                        return Err(invalid());
                    }
                    let bits = self.registers[b][0];
                    self.fpscr &= !(FI | FR);
                    self.check_snan(&[bits]);
                    let value = f64::from_bits(bits);
                    let rounded = if xo == 15 {
                        value.trunc()
                    } else {
                        match self.fpscr & 3 {
                            0 => value.round_ties_even(),
                            1 => value.trunc(),
                            2 => value.ceil(),
                            _ => value.floor(),
                        }
                    };
                    let result = if value.is_nan() || rounded < i32::MIN as f64 {
                        self.raise(VXCVI);
                        i32::MIN
                    } else if rounded > i32::MAX as f64 {
                        self.raise(VXCVI);
                        i32::MAX
                    } else {
                        if rounded != value {
                            self.raise(XX);
                            self.fpscr |= FI;
                            if rounded.abs() > value.abs() {
                                self.fpscr |= FR;
                            }
                        } else {
                            self.fpscr &= !(FI | FR);
                        }
                        rounded as i32
                    };
                    self.registers[d][0] = 0xfff8_0000_0000_0000 | result as u32 as u64;
                    if result == 0 && value.is_sign_negative() {
                        self.registers[d][0] |= 1 << 32;
                    }
                }
                40 | 72 | 136 | 264 => {
                    if a != 0 {
                        return Err(invalid());
                    }
                    let bits = self.registers[b][0];
                    self.registers[d][0] = match xo {
                        40 => bits ^ SIGN,
                        72 => bits,
                        136 => bits | SIGN,
                        _ => bits & !SIGN,
                    };
                }
                38 | 70 => {
                    if a != 0 || b != 0 {
                        return Err(invalid());
                    }
                    let mask = 0x8000_0000 >> d;
                    if xo == 38 {
                        if mask & (OX | UX | ZX | XX | INVALID) != 0 {
                            self.raise(mask);
                        } else {
                            self.fpscr |= mask;
                        }
                    } else {
                        self.fpscr &= !mask;
                    }
                    self.summary();
                }
                64 => {
                    if rc || instruction & 0x0063_f800 != 0 {
                        return Err(invalid());
                    }
                    let source = (instruction >> 18) & 7;
                    let shift = 28 - source * 4;
                    set_cr(cpu, (instruction >> 23) & 7, self.fpscr >> shift);
                    // mcrfs clears only copied exception bits, not enables or FPRF.
                    self.fpscr &= !((15 << shift) & (FX | OX | UX | ZX | XX | INVALID));
                    self.summary();
                    return Ok(());
                }
                134 => {
                    if instruction & 0x007f_0800 != 0 {
                        return Err(invalid());
                    }
                    let shift = 28 - ((instruction >> 23) & 7) * 4;
                    self.fpscr =
                        (self.fpscr & !(15 << shift)) | (((instruction >> 12) & 15) << shift);
                    self.summary();
                }
                583 => {
                    if a != 0 || b != 0 {
                        return Err(invalid());
                    }
                    self.registers[d][0] = 0xfff8_0000_0000_0000 | self.fpscr as u64;
                }
                711 => {
                    if instruction & 0x0201_0000 != 0 {
                        return Err(invalid());
                    }
                    let fields = (instruction >> 17) & 255;
                    let value = self.registers[b][0] as u32;
                    for field in 0..8 {
                        if fields & (0x80 >> field) != 0 {
                            let mask = 15 << (28 - field * 4);
                            self.fpscr = (self.fpscr & !mask) | (value & mask);
                        }
                    }
                    self.summary();
                }
                _ => return self.scalar_arithmetic(cpu, instruction),
            }
            if rc {
                self.record(cpu);
            }
            return Ok(());
        }
        self.scalar_arithmetic(cpu, instruction)
    }

    fn scalar_memory(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
        instruction: u32,
    ) -> Result<(), CpuError> {
        let op = instruction >> 26;
        let d = ((instruction >> 21) & 31) as usize;
        let a = ((instruction >> 16) & 31) as usize;
        let b = ((instruction >> 11) & 31) as usize;
        let xo = (instruction >> 1) & 1023;
        let kind = if op == 31 {
            if instruction & 1 != 0 {
                return Err(CpuError::InvalidInstruction {
                    pc: cpu.pc,
                    instruction,
                });
            }
            match xo {
                535 => 48,
                567 => 49,
                599 => 50,
                631 => 51,
                663 => 52,
                695 => 53,
                727 => 54,
                759 => 55,
                983 => 983,
                _ => {
                    return Err(CpuError::UnsupportedInstruction {
                        pc: cpu.pc,
                        instruction,
                    });
                }
            }
        } else {
            op
        };
        let update = kind != 983 && kind & 1 != 0;
        if update && a == 0 {
            return Err(CpuError::InvalidInstruction {
                pc: cpu.pc,
                instruction,
            });
        }
        let base = if a == 0 { 0 } else { cpu.gpr[a] };
        let address = base.wrapping_add(if op == 31 {
            cpu.gpr[b]
        } else {
            instruction as i16 as i32 as u32
        });
        let pc = cpu.pc;
        let error = |source| CpuError::Memory { pc, source };
        match kind {
            48 | 49 => {
                let bits = widen_single(memory.read_u32(address).map_err(error)?);
                self.registers[d] = [bits; 2];
            }
            50 | 51 => self.registers[d][0] = memory.read_u64(address).map_err(error)?,
            52 | 53 => memory
                .write_u32(
                    address,
                    (f64::from_bits(self.registers[d][0]) as f32).to_bits(),
                )
                .map_err(error)?,
            54 | 55 => memory
                .write_u64(address, self.registers[d][0])
                .map_err(error)?,
            983 => memory
                .write_u32(address, self.registers[d][0] as u32)
                .map_err(error)?,
            _ => return Err(CpuError::UnsupportedInstruction { pc, instruction }),
        }
        if update {
            cpu.gpr[a] = address;
        }
        Ok(())
    }

    fn quantized_memory(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
        instruction: u32,
    ) -> Result<(), CpuError> {
        let op = instruction >> 26;
        let d = ((instruction >> 21) & 31) as usize;
        let a = ((instruction >> 16) & 31) as usize;
        let indexed = op == 4;
        let xo = (instruction >> 1) & 63;
        let load = if indexed { xo & 1 == 0 } else { op < 60 };
        let update = if indexed { xo & 32 != 0 } else { op & 1 != 0 };
        if (indexed && instruction & 1 != 0) || (update && a == 0) {
            return Err(CpuError::InvalidInstruction {
                pc: cpu.pc,
                instruction,
            });
        }
        let (one, index, offset) = if indexed {
            (
                instruction & (1 << 10) != 0,
                ((instruction >> 7) & 7) as usize,
                cpu.gpr[((instruction >> 11) & 31) as usize],
            )
        } else {
            (
                instruction & (1 << 15) != 0,
                ((instruction >> 12) & 7) as usize,
                ((instruction as i32) << 20 >> 20) as u32,
            )
        };
        let address = (if a == 0 { 0 } else { cpu.gpr[a] }).wrapping_add(offset);
        let gqr = cpu.spr[912 + index];
        let format = if load { (gqr >> 16) & 7 } else { gqr & 7 };
        let scale_bits = if load {
            (gqr >> 24) & 63
        } else {
            (gqr >> 8) & 63
        };
        let scale = ((scale_bits as i32) << 26) >> 26;
        let size = match format {
            0 => 4,
            4 | 6 => 1,
            5 | 7 => 2,
            _ => {
                return Err(CpuError::InvalidInstruction {
                    pc: cpu.pc,
                    instruction,
                });
            }
        };
        let count = if one { 1 } else { 2 };
        let pc = cpu.pc;
        let error = |source| CpuError::Memory { pc, source };
        if load {
            let mut buffer = [0u8; 8];
            memory.read_into(address, &mut buffer[..size * count]).map_err(error)?;
            let bytes = &buffer[..size * count];
            let mut values = [1.0f64.to_bits(); 2];
            for lane in 0..count {
                let input = &bytes[lane * size..(lane + 1) * size];
                values[lane] = if format == 0 {
                    widen_single(u32::from_be_bytes(input.try_into().unwrap()))
                } else {
                    let integer = match format {
                        4 => input[0] as f64,
                        5 => u16::from_be_bytes(input.try_into().unwrap()) as f64,
                        6 => input[0] as i8 as f64,
                        _ => i16::from_be_bytes(input.try_into().unwrap()) as f64,
                    };
                    ((integer * 2.0f64.powi(-scale)) as f32 as f64).to_bits()
                };
            }
            self.registers[d] = values;
        } else {
            let mut bytes = [0u8; 8];
            for lane in 0..count {
                let value = f64::from_bits(self.registers[d][lane]);
                let target = &mut bytes[lane * size..(lane + 1) * size];
                if format == 0 {
                    let mut single = value as f32;
                    if single.is_subnormal() {
                        single = 0.0f32.copysign(single);
                    }
                    target.copy_from_slice(&single.to_bits().to_be_bytes());
                } else {
                    let scaled = value * 2.0f64.powi(scale);
                    let (min, max) = match format {
                        4 => (0.0, 255.0),
                        5 => (0.0, 65535.0),
                        6 => (-128.0, 127.0),
                        _ => (-32768.0, 32767.0),
                    };
                    let integer = if scaled.is_nan() {
                        max
                    } else {
                        scaled.trunc().clamp(min, max)
                    } as i32;
                    if size == 1 {
                        target[0] = integer as u8;
                    } else {
                        target.copy_from_slice(&(integer as u16).to_be_bytes());
                    }
                }
            }
            memory
                .write_bytes(address, &bytes[..size * count])
                .map_err(error)?;
        }
        if update {
            cpu.gpr[a] = address;
        }
        Ok(())
    }

    fn scalar_arithmetic(&mut self, cpu: &mut Cpu, instruction: u32) -> Result<(), CpuError> {
        let op = instruction >> 26;
        let d = ((instruction >> 21) & 31) as usize;
        let a = ((instruction >> 16) & 31) as usize;
        let b = ((instruction >> 11) & 31) as usize;
        let c = ((instruction >> 6) & 31) as usize;
        let xo = (instruction >> 1) & 31;
        let single = op == 59;
        let invalid = || CpuError::InvalidInstruction {
            pc: cpu.pc,
            instruction,
        };
        if !matches!(xo, 18 | 20 | 21 | 23 | 24 | 25 | 26 | 28..=31)
            || (single && matches!(xo, 23 | 26))
            || (!single && xo == 24)
        {
            return Err(CpuError::UnsupportedInstruction {
                pc: cpu.pc,
                instruction,
            });
        }
        if (matches!(xo, 18 | 20 | 21) && c != 0)
            || (matches!(xo, 24 | 26) && (a != 0 || c != 0))
            || (xo == 25 && b != 0)
        {
            return Err(invalid());
        }
        let aa = self.registers[a][0];
        let bb = self.registers[b][0];
        let cc = self.registers[c][0];
        if xo == 23 {
            self.registers[d][0] = if f64::from_bits(aa) >= -0.0 { cc } else { bb };
        } else {
            let value = self.calculate(xo, aa, bb, cc);
            let result = if single { self.single(value) } else { value };
            self.registers[d][0] = result.to_bits();
            if single {
                self.registers[d][1] = result.to_bits();
            }
            self.result_flags(result, single);
        }
        if instruction & 1 != 0 {
            self.record(cpu);
        }
        Ok(())
    }

    fn paired(&mut self, cpu: &mut Cpu, instruction: u32) -> Result<(), CpuError> {
        let d = ((instruction >> 21) & 31) as usize;
        let a = ((instruction >> 16) & 31) as usize;
        let b = ((instruction >> 11) & 31) as usize;
        let c = ((instruction >> 6) & 31) as usize;
        let xo = (instruction >> 1) & 1023;
        let rc = instruction & 1 != 0;
        let invalid = || CpuError::InvalidInstruction {
            pc: cpu.pc,
            instruction,
        };
        let aa = self.registers[a];
        let bb = self.registers[b];
        let cc = self.registers[c];
        match xo {
            0 | 32 | 64 | 96 => {
                if rc || instruction & 0x0060_0000 != 0 {
                    return Err(invalid());
                }
                let lane = usize::from(xo & 64 != 0);
                self.compare(cpu, (d >> 2) as u32, aa[lane], bb[lane], xo & 32 != 0);
                return Ok(());
            }
            40 | 72 | 136 | 264 => {
                if a != 0 {
                    return Err(invalid());
                }
                self.registers[d] = bb.map(|bits| match xo {
                    40 => bits ^ SIGN,
                    72 => bits,
                    136 => bits | SIGN,
                    _ => bits & !SIGN,
                });
            }
            528 | 560 | 592 | 624 => {
                self.registers[d] = [aa[usize::from(xo & 64 != 0)], bb[usize::from(xo & 32 != 0)]];
            }
            1014 => {
                // dcbz_l belongs to the integer/cache execution path.
                return Err(CpuError::UnsupportedInstruction {
                    pc: cpu.pc,
                    instruction,
                });
            }
            _ => {
                let operation = xo & 31;
                if !matches!(operation, 10..=15 | 18 | 20 | 21 | 23..=26 | 28..=31) {
                    return Err(CpuError::UnsupportedInstruction {
                        pc: cpu.pc,
                        instruction,
                    });
                }
                if (matches!(operation, 18 | 20 | 21) && c != 0)
                    || (matches!(operation, 24 | 26) && (a != 0 || c != 0))
                    || (matches!(operation, 12 | 13 | 25) && b != 0)
                {
                    return Err(invalid());
                }
                let mut results = [0; 2];
                if operation == 10 || operation == 11 {
                    let sum = self.calculate(21, aa[0], bb[1], 0);
                    let sum = self.single(sum).to_bits();
                    results = if operation == 10 {
                        [sum, cc[1]]
                    } else {
                        [cc[0], sum]
                    };
                    self.result_flags(f64::from_bits(sum), true);
                } else {
                    let mut rounding_flags = 0;
                    for lane in 0..2 {
                        results[lane] = if operation == 23 {
                            if f64::from_bits(aa[lane]) >= -0.0 {
                                cc[lane]
                            } else {
                                bb[lane]
                            }
                        } else {
                            let (calc, multiplier) = match operation {
                                12 => (25, cc[0]),
                                13 => (25, cc[1]),
                                14 => (29, cc[0]),
                                15 => (29, cc[1]),
                                _ => (operation, cc[lane]),
                            };
                            let result = self.calculate(calc, aa[lane], bb[lane], multiplier);
                            self.single(result).to_bits()
                        };
                        rounding_flags |= self.fpscr & (FI | FR);
                    }
                    if operation != 23 {
                        self.fpscr |= rounding_flags;
                        self.result_flags(f64::from_bits(results[0]), true);
                    }
                }
                self.registers[d] = results;
            }
        }
        if rc {
            self.record(cpu);
        }
        Ok(())
    }

    fn calculate(&mut self, operation: u32, a_bits: u64, b_bits: u64, c_bits: u64) -> f64 {
        self.fpscr &= !(FI | FR);
        let inputs: &[u64] = match operation {
            24 | 26 => &[b_bits],
            25 => &[a_bits, c_bits],
            18 | 20 | 21 => &[a_bits, b_bits],
            _ => &[a_bits, b_bits, c_bits],
        };
        self.check_snan(inputs);
        if let Some(bits) = inputs.iter().find(|&&bits| f64::from_bits(bits).is_nan()) {
            return f64::from_bits(*bits | QUIET);
        }
        let a = f64::from_bits(a_bits);
        let b = f64::from_bits(b_bits);
        let c = f64::from_bits(c_bits);
        let result = match operation {
            18 => {
                if a == 0.0 && b == 0.0 {
                    self.raise(VXZDZ);
                } else if a.is_infinite() && b.is_infinite() {
                    self.raise(VXIDI);
                } else if b == 0.0 && a.is_finite() {
                    self.raise(ZX);
                }
                a / b
            }
            20 | 21 => {
                let right = if operation == 20 { -b } else { b };
                if a.is_infinite()
                    && right.is_infinite()
                    && a.is_sign_negative() != right.is_sign_negative()
                {
                    self.raise(VXISI);
                }
                a + right
            }
            24 => {
                if b == 0.0 {
                    self.raise(ZX);
                }
                1.0 / b
            }
            26 => {
                if b < 0.0 {
                    self.raise(VXSQRT);
                }
                if b == 0.0 {
                    self.raise(ZX);
                }
                1.0 / b.sqrt()
            }
            25 => {
                if (a == 0.0 && c.is_infinite()) || (c == 0.0 && a.is_infinite()) {
                    self.raise(VXIMZ);
                }
                a * c
            }
            28..=31 => {
                if (a == 0.0 && c.is_infinite()) || (c == 0.0 && a.is_infinite()) {
                    self.raise(VXIMZ);
                }
                let addend = if operation & 1 == 0 { -b } else { b };
                let product = a * c;
                if (a.is_infinite() || c.is_infinite())
                    && product.is_infinite()
                    && addend.is_infinite()
                    && product.is_sign_negative() != addend.is_sign_negative()
                {
                    self.raise(VXISI);
                }
                let result = a.mul_add(c, addend);
                // The negated forms negate the rounded result: -(+0) is -0. Seen through, LLVM's
                // 32-bit ARM backend folds the negation into the fused operation (VFNMA, -b - a*c),
                // which makes an exact zero +0.
                if operation >= 30 && !result.is_nan() {
                    -std::hint::black_box(result)
                } else {
                    result
                }
            }
            _ => unreachable!(),
        };
        if result.is_infinite()
            && inputs.iter().all(|&bits| f64::from_bits(bits).is_finite())
            && !(matches!(operation, 18 | 24 | 26) && b == 0.0)
        {
            self.raise(OX | XX);
        }
        if result.is_nan() {
            f64::from_bits(0x7ff8_0000_0000_0000)
        } else {
            result
        }
    }

    fn single(&mut self, value: f64) -> f64 {
        if value.is_nan() {
            return f64::from_bits(value.to_bits() | QUIET);
        }
        let mut rounded = value as f32;
        if value.is_finite() {
            rounded = match self.fpscr & 3 {
                1 if (rounded as f64).abs() > value.abs() => {
                    if value < 0.0 {
                        rounded.next_up()
                    } else {
                        rounded.next_down()
                    }
                }
                2 if (rounded as f64) < value => rounded.next_up(),
                3 if (rounded as f64) > value => rounded.next_down(),
                _ => rounded,
            };
        }
        let result = rounded as f64;
        if value.is_finite() && result != value {
            self.raise(XX);
            self.fpscr |= FI;
            if result.abs() > value.abs() {
                self.fpscr |= FR;
            }
            if result.is_infinite() {
                self.raise(OX);
            }
            if result == 0.0 || rounded.is_subnormal() {
                self.raise(UX);
            }
        }
        result
    }

    fn compare(&mut self, cpu: &mut Cpu, field: u32, left: u64, right: u64, ordered: bool) {
        self.check_snan(&[left, right]);
        let a = f64::from_bits(left);
        let b = f64::from_bits(right);
        let result = if a.is_nan() || b.is_nan() {
            if ordered {
                self.raise(VXVC);
            }
            1
        } else if a < b {
            8
        } else if a > b {
            4
        } else {
            2
        };
        set_cr(cpu, field, result);
        self.fpscr = (self.fpscr & !0x0000_f000) | (result << 12);
    }

    fn result_flags(&mut self, result: f64, single: bool) {
        let class = if result.is_nan() {
            0x11
        } else if result == 0.0 {
            if result.is_sign_negative() { 0x12 } else { 2 }
        } else if result.is_infinite() {
            if result.is_sign_negative() { 9 } else { 5 }
        } else if if single {
            (result as f32).is_subnormal()
        } else {
            result.is_subnormal()
        } {
            if result.is_sign_negative() {
                0x18
            } else {
                0x14
            }
        } else if result.is_sign_negative() {
            8
        } else {
            4
        };
        self.fpscr = (self.fpscr & !0x0001_f000) | (class << 12);
    }

    fn check_snan(&mut self, inputs: &[u64]) {
        if inputs
            .iter()
            .any(|&bits| f64::from_bits(bits).is_nan() && bits & QUIET == 0)
        {
            self.raise(VXSNAN);
        }
    }

    fn raise(&mut self, bits: u32) {
        if self.fpscr & bits != bits {
            self.fpscr |= FX;
        }
        self.fpscr |= bits;
        self.summary();
    }

    fn summary(&mut self) {
        self.fpscr &= !(VX | FEX);
        if self.fpscr & INVALID != 0 {
            self.fpscr |= VX;
        }
        if ((self.fpscr & VX != 0) && (self.fpscr & 0x80 != 0))
            || ((self.fpscr & OX != 0) && (self.fpscr & 0x40 != 0))
            || ((self.fpscr & UX != 0) && (self.fpscr & 0x20 != 0))
            || ((self.fpscr & ZX != 0) && (self.fpscr & 0x10 != 0))
            || ((self.fpscr & XX != 0) && (self.fpscr & 0x08 != 0))
        {
            self.fpscr |= FEX;
        }
    }

    fn record(&self, cpu: &mut Cpu) {
        set_cr(cpu, 1, self.fpscr >> 28);
    }
}

/// The memory a floating-point load or store reaches from the registers as they are: its
/// address, its size in bytes and whether it stores. None for other instructions, and for a
/// quantized one whose GQR names no format (which the execution refuses).
#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
pub(crate) fn memory_access(instruction: u32, cpu: &Cpu) -> Option<(u32, usize, bool)> {
    let op = instruction >> 26;
    let xo = (instruction >> 1) & 1023;
    let a = ((instruction >> 16) & 31) as usize;
    let b = ((instruction >> 11) & 31) as usize;
    let base = if a == 0 { 0 } else { cpu.gpr[a] };
    let displacement = instruction as i16 as i32 as u32;
    let (address, size, store) = match op {
        48..=55 => (base.wrapping_add(displacement), if op & 2 != 0 { 8 } else { 4 }, op >= 52),
        31 => match xo {
            535 | 567 | 599 | 631 | 663 | 695 | 727 | 759 => {
                let kind = 48 + (xo - 535) / 32;
                (base.wrapping_add(cpu.gpr[b]), if kind & 2 != 0 { 8 } else { 4 }, kind >= 52)
            }
            983 => (base.wrapping_add(cpu.gpr[b]), 4, true),
            _ => return None,
        },
        56 | 57 | 60 | 61 | 4 => {
            let indexed = op == 4;
            if indexed && !matches!(xo & 63, 6 | 7 | 38 | 39) {
                return None;
            }
            let load = if indexed { xo & 1 == 0 } else { op < 60 };
            let (one, index, offset) = if indexed {
                (instruction & (1 << 10) != 0, ((instruction >> 7) & 7) as usize, cpu.gpr[b])
            } else {
                (instruction & (1 << 15) != 0, ((instruction >> 12) & 7) as usize, ((instruction as i32) << 20 >> 20) as u32)
            };
            let gqr = cpu.spr[912 + index];
            let format = if load { (gqr >> 16) & 7 } else { gqr & 7 };
            let size = match format {
                0 => 4,
                4 | 6 => 1,
                5 | 7 => 2,
                _ => return None,
            };
            (base.wrapping_add(offset), size * if one { 1 } else { 2 }, !load)
        }
        _ => return None,
    };
    Some((address, size, store))
}

fn set_cr(cpu: &mut Cpu, field: u32, value: u32) {
    let shift = 28 - field * 4;
    cpu.cr = (cpu.cr & !(15 << shift)) | ((value & 15) << shift);
}

/// Expands a stored single without quieting a signaling NaN during host casts.
fn widen_single(bits: u32) -> u64 {
    let sign = ((bits as u64) & 0x8000_0000) << 32;
    let exponent = (bits >> 23) & 255;
    let fraction = bits & 0x007f_ffff;
    match exponent {
        0 => (f32::from_bits(bits) as f64).to_bits(),
        255 => sign | 0x7ff0_0000_0000_0000 | ((fraction as u64) << 29),
        _ => sign | (((exponent as u64) + 896) << 52) | ((fraction as u64) << 29),
    }
}
