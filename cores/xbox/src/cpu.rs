//! Small IA-32 reference interpreter for diagnostic XBE startup.
//!
//! This is not a Pentium III system model: only flat segments plus an explicit
//! FS base are modeled, with CPL0 flag-control semantics. Descriptor checks,
//! interrupt delivery/timing and MMX are not implemented. A bounded x87 subset
//! uses integer-based extended precision; selected SSE operations are modeled. Unsupported
//! encodings stop explicitly. Semantics follow Intel's IA-32 instruction
//! reference (https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html).

use crate::fpu::{self, Control, Ext80, FpuError, Outcome};
use crate::memory::{Memory, MemoryError};
use crate::sse;
use crate::transcendental;

pub const EAX: usize = 0;
pub const ECX: usize = 1;
pub const EDX: usize = 2;
pub const EBX: usize = 3;
pub const ESP: usize = 4;
pub const EBP: usize = 5;
pub const ESI: usize = 6;
pub const EDI: usize = 7;
pub const CF: u32 = 1;
pub const PF: u32 = 1 << 2;
pub const AF: u32 = 1 << 4;
pub const ZF: u32 = 1 << 6;
pub const SF: u32 = 1 << 7;
pub const IF: u32 = 1 << 9;
pub const DF: u32 = 1 << 10;
pub const OF: u32 = 1 << 11;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Cpu {
    pub regs: [u32; 8],
    pub eip: u32,
    pub eflags: u32,
    pub fs_base: u32,
    /// Xbox's initial x87 control/status.
    pub fcw: u16,
    pub fsw: u16,
    /// Physical x87 registers; logical ST(i) uses TOP from FSW.
    pub st: [Ext80; 8],
    /// Full x87 tag word: two bits per physical register, 11 means empty.
    pub ftw: u16,
    pub xmm: [u128; 8],
    pub mxcsr: u32,
    /// Time-stamp counter: one tick per retired instruction, a deterministic
    /// stand-in for the Pentium III's clock. The machine keeps it global
    /// across thread switches.
    pub tsc: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    Continue,
    Halted,
    Interrupt(u8),
}

#[derive(Debug)]
pub enum CpuError {
    Memory {
        eip: u32,
        source: MemoryError,
    },
    Unsupported {
        eip: u32,
        opcode: u8,
        second: Option<u8>,
    },
    Invalid {
        eip: u32,
        reason: &'static str,
    },
    DivideError {
        eip: u32,
    },
    FloatingPoint {
        eip: u32,
        control: u16,
        status: u16,
    },
    Fpu {
        eip: u32,
        source: FpuError,
    },
    SimdFloatingPoint {
        eip: u32,
        mxcsr: u32,
        exceptions: u16,
    },
    Alignment {
        eip: u32,
        address: u32,
        alignment: u32,
    },
    Port {
        eip: u32,
        error: crate::ports::Error,
    },
}

impl std::fmt::Display for CpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory { eip, source } => write!(f, "memory at EIP {eip:#010x}: {source}"),
            Self::Unsupported {
                eip,
                opcode,
                second,
            } => {
                write!(f, "unsupported opcode {opcode:02x}")?;
                if let Some(second) = second {
                    write!(f, " {second:02x}")?;
                }
                write!(f, " at EIP {eip:#010x}")
            }
            Self::Invalid { eip, reason } => {
                write!(f, "invalid instruction at EIP {eip:#010x}: {reason}")
            }
            Self::DivideError { eip } => write!(f, "divide error at EIP {eip:#010x}"),
            Self::FloatingPoint {
                eip,
                control,
                status,
            } => write!(
                f,
                "pending unmasked x87 exception at EIP {eip:#010x}: FCW={control:#06x}, FSW={status:#06x}"
            ),
            Self::Fpu { eip, source } => write!(f, "x87 at EIP {eip:#010x}: {source}"),
            Self::SimdFloatingPoint {
                eip,
                mxcsr,
                exceptions,
            } => write!(
                f,
                "unmasked SSE exception at EIP {eip:#010x}: MXCSR={mxcsr:#010x}, exception bits={exceptions:#04x}"
            ),
            Self::Port { eip, error } => write!(f, "at EIP {eip:#010x}: {error}"),
            Self::Alignment {
                eip,
                address,
                alignment,
            } => write!(
                f,
                "unaligned SSE access at EIP {eip:#010x}: {address:#010x}, alignment {alignment}"
            ),
        }
    }
}

impl std::error::Error for CpuError {}

#[derive(Clone, Copy)]
enum Operand {
    Reg(u8),
    /// Effective offset, translated through this instruction's data segment.
    Mem(u32),
    /// Flat linear address, for the ES destination of a string operation.
    Linear(u32),
}

struct Decode<'a> {
    memory: &'a mut Memory,
    start: u32,
    next: u32,
    length: u8,
    // Snapshot only the first eight bytes within one readable RAM page.
    // Refilled on every instruction, including after a guest/DMA code write.
    head: Option<[u8; 8]>,
    segment_base: u32,
}

impl Decode<'_> {
    #[inline]
    fn byte(&mut self) -> Result<u8, CpuError> {
        if let Some(head) = &self.head
            && let Some(&b) = head.get(self.length as usize)
        {
            self.next = self.next.wrapping_add(1);
            self.length += 1;
            return Ok(b);
        }
        self.fetch_byte()
    }

    #[inline(never)]
    fn fetch_byte(&mut self) -> Result<u8, CpuError> {
        if self.length >= 15 {
            return Err(CpuError::Invalid {
                eip: self.start,
                reason: "instruction exceeds 15 bytes",
            });
        }
        let b = self
            .memory
            .read8(self.next)
            .map_err(|source| CpuError::Memory {
                eip: self.start,
                source,
            })?;
        self.next = self.next.wrapping_add(1);
        self.length += 1;
        Ok(b)
    }
    fn word(&mut self) -> Result<u16, CpuError> {
        Ok(u16::from_le_bytes([self.byte()?, self.byte()?]))
    }
    fn dword(&mut self) -> Result<u32, CpuError> {
        Ok(u32::from_le_bytes([
            self.byte()?,
            self.byte()?,
            self.byte()?,
            self.byte()?,
        ]))
    }
    fn immediate(&mut self, bits: u32) -> Result<u32, CpuError> {
        match bits {
            8 => self.byte().map(u32::from),
            16 => self.word().map(u32::from),
            _ => self.dword(),
        }
    }
    fn unsupported(&self, opcode: u8, second: Option<u8>) -> CpuError {
        CpuError::Unsupported {
            eip: self.start,
            opcode,
            second,
        }
    }
    fn modrm(&mut self, regs: &[u32; 8]) -> Result<(u8, Operand), CpuError> {
        let b = self.byte()?;
        self.modrm_first(b, regs)
    }
    fn modrm_first(&mut self, b: u8, regs: &[u32; 8]) -> Result<(u8, Operand), CpuError> {
        let mode = b >> 6;
        let field = (b >> 3) & 7;
        let rm = b & 7;
        if mode == 3 {
            return Ok((field, Operand::Reg(rm)));
        }
        let mut address;
        if rm == 4 {
            let sib = self.byte()?;
            let base = sib & 7;
            let index = (sib >> 3) & 7;
            address = if base == 5 && mode == 0 {
                self.dword()?
            } else {
                regs[base as usize]
            };
            if index != 4 {
                address =
                    address.wrapping_add(regs[index as usize].wrapping_shl((sib >> 6) as u32));
            }
        } else if rm == 5 && mode == 0 {
            address = self.dword()?;
        } else {
            address = regs[rm as usize];
        }
        if mode == 1 {
            address = address.wrapping_add(self.byte()? as i8 as i32 as u32);
        }
        if mode == 2 {
            address = address.wrapping_add(self.dword()?);
        }
        Ok((field, Operand::Mem(address)))
    }
    fn read(&self, cpu: &Cpu, operand: Operand, bits: u32) -> Result<u32, CpuError> {
        match operand {
            Operand::Reg(r) if bits == 8 => Ok(cpu.reg8(r)),
            Operand::Reg(r) => Ok(cpu.regs[r as usize] & mask(bits)),
            Operand::Mem(a) | Operand::Linear(a) => {
                let a = if matches!(operand, Operand::Mem(_)) {
                    a.wrapping_add(self.segment_base)
                } else {
                    a
                };
                let result = match bits {
                    8 => self.memory.read8(a).map(u32::from),
                    16 => self.memory.read16(a).map(u32::from),
                    _ => self.memory.read32(a),
                };
                result.map_err(|source| CpuError::Memory {
                    eip: self.start,
                    source,
                })
            }
        }
    }
    fn write(
        &mut self,
        cpu: &mut Cpu,
        operand: Operand,
        bits: u32,
        value: u32,
    ) -> Result<(), CpuError> {
        match operand {
            Operand::Reg(r) if bits == 8 => cpu.set_reg8(r, value as u8),
            Operand::Reg(r) => {
                cpu.regs[r as usize] = (cpu.regs[r as usize] & !mask(bits)) | (value & mask(bits))
            }
            Operand::Mem(a) | Operand::Linear(a) => {
                let a = if matches!(operand, Operand::Mem(_)) {
                    a.wrapping_add(self.segment_base)
                } else {
                    a
                };
                let result = match bits {
                    8 => self.memory.write8(a, value as u8),
                    16 => self.memory.write16(a, value as u16),
                    _ => self.memory.write32(a, value),
                };
                result.map_err(|source| CpuError::Memory {
                    eip: self.start,
                    source,
                })?;
            }
        }
        Ok(())
    }
    fn push(&mut self, cpu: &mut Cpu, value: u32, bits: u32) -> Result<(), CpuError> {
        let address = cpu.regs[ESP].wrapping_sub(bits / 8);
        (if bits == 16 {
            self.memory.write16(address, value as u16)
        } else {
            self.memory.write32(address, value)
        })
        .map_err(|source| CpuError::Memory {
            eip: self.start,
            source,
        })?;
        cpu.regs[ESP] = address;
        Ok(())
    }
    fn pop(&self, cpu: &mut Cpu, bits: u32) -> Result<u32, CpuError> {
        let value = (if bits == 16 {
            self.memory.read16(cpu.regs[ESP]).map(u32::from)
        } else {
            self.memory.read32(cpu.regs[ESP])
        })
        .map_err(|source| CpuError::Memory {
            eip: self.start,
            source,
        })?;
        cpu.regs[ESP] = cpu.regs[ESP].wrapping_add(bits / 8);
        Ok(value)
    }
    fn read64(&self, operand: Operand) -> Result<u64, CpuError> {
        let address = match operand {
            Operand::Mem(offset) => offset.wrapping_add(self.segment_base),
            Operand::Linear(address) => address,
            Operand::Reg(_) => {
                return Err(CpuError::Invalid {
                    eip: self.start,
                    reason: "64-bit memory operand required",
                });
            }
        };
        let mut bytes = [0u8; 8];
        self.memory
            .read_bytes(address, &mut bytes)
            .map_err(|source| CpuError::Memory {
                eip: self.start,
                source,
            })?;
        Ok(u64::from_le_bytes(bytes))
    }
    fn write64(&mut self, operand: Operand, value: u64) -> Result<(), CpuError> {
        let address = match operand {
            Operand::Mem(offset) => offset.wrapping_add(self.segment_base),
            Operand::Linear(address) => address,
            Operand::Reg(_) => {
                return Err(CpuError::Invalid {
                    eip: self.start,
                    reason: "64-bit memory operand required",
                });
            }
        };
        self.memory
            .write_bytes(address, &value.to_le_bytes())
            .map_err(|source| CpuError::Memory {
                eip: self.start,
                source,
            })
    }
    fn write_xmm(
        &mut self,
        cpu: &mut Cpu,
        operand: Operand,
        value: u128,
        aligned: bool,
    ) -> Result<(), CpuError> {
        match operand {
            Operand::Reg(reg) => cpu.xmm[reg as usize] = value,
            Operand::Mem(offset) | Operand::Linear(offset) => {
                let address = if matches!(operand, Operand::Mem(_)) {
                    offset.wrapping_add(self.segment_base)
                } else {
                    offset
                };
                if aligned && address & 15 != 0 {
                    return Err(CpuError::Alignment {
                        eip: self.start,
                        address,
                        alignment: 16,
                    });
                }
                self.memory
                    .write_bytes(address, &value.to_le_bytes())
                    .map_err(|source| CpuError::Memory {
                        eip: self.start,
                        source,
                    })?;
            }
        }
        Ok(())
    }
    fn read_xmm(&self, cpu: &Cpu, operand: Operand, aligned: bool) -> Result<u128, CpuError> {
        match operand {
            Operand::Reg(reg) => Ok(cpu.xmm[reg as usize]),
            Operand::Mem(offset) | Operand::Linear(offset) => {
                let address = if matches!(operand, Operand::Mem(_)) {
                    offset.wrapping_add(self.segment_base)
                } else {
                    offset
                };
                if aligned && address & 15 != 0 {
                    return Err(CpuError::Alignment {
                        eip: self.start,
                        address,
                        alignment: 16,
                    });
                }
                let mut bytes = [0u8; 16];
                self.memory
                    .read_bytes(address, &mut bytes)
                    .map_err(|source| CpuError::Memory {
                        eip: self.start,
                        source,
                    })?;
                Ok(u128::from_le_bytes(bytes))
            }
        }
    }
}

impl Cpu {
    pub fn new(entry: u32, stack: u32) -> Self {
        let mut regs = [0; 8];
        regs[ESP] = stack;
        Self {
            regs,
            eip: entry,
            eflags: 2,
            fs_base: 0,
            fcw: 0x027f,
            fsw: 0,
            st: [Ext80 {
                sign_exponent: 0,
                significand: 0,
            }; 8],
            ftw: 0xffff,
            xmm: [0; 8],
            mxcsr: 0x1f80,
            tsc: 0,
        }
    }
    fn reg8(&self, r: u8) -> u32 {
        (self.regs[(r & 3) as usize] >> if r & 4 != 0 { 8 } else { 0 }) & 0xff
    }
    fn set_reg8(&mut self, r: u8, value: u8) {
        let shift = if r & 4 != 0 { 8 } else { 0 };
        let reg = &mut self.regs[(r & 3) as usize];
        *reg = (*reg & !(0xff << shift)) | (u32::from(value) << shift);
    }
    fn bit(&mut self, flag: u32, set: bool) {
        self.eflags = (self.eflags & !flag) | if set { flag } else { 0 };
    }
    fn szp(&mut self, value: u32, bits: u32) {
        let value = value & mask(bits);
        self.bit(SF, value & (1 << (bits - 1)) != 0);
        self.bit(ZF, value == 0);
        self.bit(PF, (value as u8).count_ones() & 1 == 0);
    }
    /// ADD/OR/ADC/SBB/AND/SUB/XOR/CMP, the x86 group-1 order.
    fn alu(&mut self, operation: u8, a: u32, b: u32, bits: u32) -> u32 {
        let (a, b) = (a & mask(bits), b & mask(bits));
        let carry = u32::from(self.eflags & CF != 0 && matches!(operation, 2 | 3));
        let result = match operation {
            0 | 2 => {
                let wide = u64::from(a) + u64::from(b) + u64::from(carry);
                let result = wide as u32 & mask(bits);
                self.bit(CF, wide > u64::from(mask(bits)));
                self.bit(OF, (!(a ^ b) & (a ^ result)) & (1 << (bits - 1)) != 0);
                self.bit(AF, (a ^ b ^ result) & 0x10 != 0);
                result
            }
            3 | 5 | 7 => {
                let result = a.wrapping_sub(b).wrapping_sub(carry) & mask(bits);
                self.bit(CF, u64::from(a) < u64::from(b) + u64::from(carry));
                self.bit(OF, ((a ^ b) & (a ^ result)) & (1 << (bits - 1)) != 0);
                self.bit(AF, (a ^ b ^ result) & 0x10 != 0);
                result
            }
            _ => {
                self.bit(CF | OF, false);
                // AF is undefined for these instructions; preserve it.
                match operation {
                    1 => a | b,
                    4 => a & b,
                    6 => a ^ b,
                    _ => unreachable!(),
                }
            }
        };
        self.szp(result, bits);
        result
    }
    fn shift(&mut self, operation: u8, value: u32, count: u32, bits: u32) -> u32 {
        let value = value & mask(bits);
        let count = count & 31;
        if count == 0 {
            return value;
        }
        let sign = value & (1 << (bits - 1)) != 0;
        let result = match operation {
            4 => (value << count) & mask(bits),
            5 => value >> count,
            7 => {
                let signed = match bits {
                    8 => value as i8 as i32,
                    16 => value as i16 as i32,
                    _ => value as i32,
                };
                (signed >> count) as u32 & mask(bits)
            }
            _ => unreachable!(),
        };
        // Intel leaves CF undefined for SHL/SHR at counts >= operand width.
        // Preserve it there; SAR continues shifting the original sign bit.
        if operation == 7 && count >= bits {
            self.bit(CF, sign);
        } else if count < bits {
            let bit = if operation == 4 {
                bits - count
            } else {
                count - 1
            };
            self.bit(CF, value & (1 << bit) != 0);
        }
        if count == 1 {
            let overflow = match operation {
                4 => (result & (1 << (bits - 1)) != 0) != (self.eflags & CF != 0),
                5 => sign,
                7 => false,
                _ => unreachable!(),
            };
            self.bit(OF, overflow);
        }
        // OF (counts > 1) and AF are undefined, and retain their old values.
        self.szp(result, bits);
        result
    }
    /// ROL/ROR/RCL/RCR. Only CF and OF change; OF is defined for a count
    /// of one and otherwise keeps its value, like the other undefined cases.
    fn rotate(&mut self, operation: u8, value: u32, count: u32, bits: u32) -> u32 {
        let value = value & mask(bits);
        let count = count & 31;
        if count == 0 {
            return value;
        }
        let top = 1 << (bits - 1);
        match operation {
            0 | 1 => {
                let n = count % bits;
                let result = if n == 0 {
                    value
                } else if operation == 0 {
                    ((value << n) | (value >> (bits - n))) & mask(bits)
                } else {
                    ((value >> n) | (value << (bits - n))) & mask(bits)
                };
                if operation == 0 {
                    self.bit(CF, result & 1 != 0);
                    if count == 1 {
                        self.bit(OF, (result & top != 0) != (result & 1 != 0));
                    }
                } else {
                    self.bit(CF, result & top != 0);
                    if count == 1 {
                        self.bit(OF, (result & top != 0) != (result & (top >> 1) != 0));
                    }
                }
                result
            }
            _ => {
                let n = count % (bits + 1);
                let mut result = value;
                let mut carry = self.eflags & CF != 0;
                if operation == 3 && count == 1 {
                    self.bit(OF, (value & top != 0) != carry);
                }
                for _ in 0..n {
                    if operation == 2 {
                        let out = result & top != 0;
                        result = ((result << 1) | u32::from(carry)) & mask(bits);
                        carry = out;
                    } else {
                        let out = result & 1 != 0;
                        result = (result >> 1) | if carry { top } else { 0 };
                        carry = out;
                    }
                }
                self.bit(CF, carry);
                if operation == 2 && count == 1 {
                    self.bit(OF, (result & top != 0) != carry);
                }
                result
            }
        }
    }

    /// SHLD (left) and SHRD for a count of 1..=bits: the vacated bits come
    /// from `fill`. OF is defined for a count of one only.
    fn double_shift(&mut self, left: bool, value: u32, fill: u32, count: u32, bits: u32) -> u32 {
        let wide = if left {
            ((u64::from(value) << bits) | u64::from(fill)) << count >> bits
        } else {
            ((u64::from(fill) << bits) | u64::from(value)) >> count
        };
        let result = wide as u32 & mask(bits);
        let carry = if left {
            value >> (bits - count) & 1 != 0
        } else {
            value >> (count - 1) & 1 != 0
        };
        self.bit(CF, carry);
        if count == 1 {
            self.bit(OF, (result ^ value) & (1 << (bits - 1)) != 0);
        }
        self.szp(result, bits);
        result
    }

    /// MUL/IMUL/DIV/IDIV with an 8- or 16-bit operand (AX, DX:AX).
    fn multiply_divide(
        &mut self,
        group: u8,
        value: u32,
        bits: u32,
        eip: u32,
    ) -> Result<(), CpuError> {
        let accumulator = self.regs[EAX] & mask(bits);
        let high = if bits == 8 {
            (self.regs[EAX] >> 8) & 0xff
        } else {
            self.regs[EDX] & 0xffff
        };
        let (low, upper) = match group {
            4 | 5 => {
                let product = if group == 4 {
                    accumulator * value
                } else {
                    (signed(accumulator, bits) * signed(value, bits)) as u32
                };
                let overflow = if group == 4 {
                    product >> bits != 0
                } else {
                    signed(product & mask(bits), bits) != signed(product & mask(bits * 2), bits * 2)
                };
                self.bit(CF | OF, overflow);
                (product & mask(bits), (product >> bits) & mask(bits))
            }
            _ => {
                if value == 0 {
                    return Err(CpuError::DivideError { eip });
                }
                let dividend = (high << bits) | accumulator;
                let (quotient, remainder) = if group == 6 {
                    (i64::from(dividend / value), i64::from(dividend % value))
                } else {
                    let dividend = signed(dividend, bits * 2);
                    let divisor = signed(value, bits);
                    (dividend / divisor, dividend % divisor)
                };
                let fits = if group == 6 {
                    quotient <= i64::from(mask(bits))
                } else {
                    quotient == signed(quotient as u32 & mask(bits), bits)
                };
                if !fits {
                    return Err(CpuError::DivideError { eip });
                }
                (quotient as u32 & mask(bits), remainder as u32 & mask(bits))
            }
        };
        if bits == 8 {
            self.regs[EAX] = (self.regs[EAX] & !0xffff) | low | (upper << 8);
        } else {
            self.regs[EAX] = (self.regs[EAX] & !0xffff) | low;
            self.regs[EDX] = (self.regs[EDX] & !0xffff) | upper;
        }
        Ok(())
    }

    /// DAA and DAS, after the Intel SDM pseudocode.
    fn decimal_adjust(&mut self, subtract: bool) {
        let old_al = self.regs[EAX] & 0xff;
        let old_cf = self.eflags & CF != 0;
        let mut al = old_al;
        let mut cf = false;
        if al & 0x0f > 9 || self.eflags & AF != 0 {
            al = if subtract { al.wrapping_sub(6) } else { al + 6 } & 0xff;
            cf = old_cf
                || if subtract {
                    old_al < 6
                } else {
                    old_al + 6 > 0xff
                };
            self.bit(AF, true);
        } else {
            self.bit(AF, false);
        }
        if old_al > 0x99 || old_cf {
            al = if subtract {
                al.wrapping_sub(0x60)
            } else {
                al + 0x60
            } & 0xff;
            cf = true;
        }
        self.bit(CF, cf);
        self.regs[EAX] = (self.regs[EAX] & !0xff) | al;
        self.szp(al, 8);
    }

    /// The Xbox's Pentium III (Coppermine, family 6 model 8 stepping 10,
    /// 128 KiB L2): FPU, TSC, CX8, CMOV, MMX, FXSR and SSE, no SSE2.
    fn cpuid(&mut self) {
        let (a, b, c, d) = match self.regs[EAX] {
            0 => (2, 0x756e_6547, 0x6c65_746e, 0x4965_6e69),
            1 => (0x0000_068a, 0, 0, 0x0383_f9ff),
            2 => (0x0302_0101, 0, 0, 0x0c04_0841),
            _ => (0, 0, 0, 0),
        };
        self.regs[EAX] = a;
        self.regs[EBX] = b;
        self.regs[ECX] = c;
        self.regs[EDX] = d;
    }

    /// An Ext80 error as the x87 commit reports it: unmasked exceptions are
    /// merged into FSW with the summary bit.
    fn fp_error(&mut self, source: FpuError, eip: u32) -> CpuError {
        if let FpuError::UnmaskedException { exceptions } = source {
            self.fsw &= !0x200;
            if let Err(error) = self.fp_flags(exceptions, eip) {
                return error;
            }
        }
        CpuError::Fpu { eip, source }
    }

    /// An x87 arithmetic result into ST(dest), C1 from its rounding.
    fn fp_arith(
        &mut self,
        op: u8,
        a: Ext80,
        b: Ext80,
        dest: usize,
        pop: bool,
        eip: u32,
    ) -> Result<(), CpuError> {
        let control = self.fp_control(eip)?;
        self.fsw &= !0x200;
        let result = match op {
            0 => a.add(b, false, control),
            1 => a.mul(b, control),
            4 => a.add(b, true, control),
            5 => b.add(a, true, control),
            6 => a.div(b, control),
            _ => b.div(a, control),
        };
        let value = self.fp_result(result, eip)?;
        self.fp_set(dest, value);
        if pop {
            self.fp_pop();
        }
        Ok(())
    }

    /// FCOM/FUCOM/FTST into C0/C2/C3, or FCOMI/FUCOMI into ZF/PF/CF.
    fn fp_compare(
        &mut self,
        a: Ext80,
        b: Ext80,
        signal_quiet: bool,
        eflags: bool,
        pops: u8,
        eip: u32,
    ) -> Result<(), CpuError> {
        let (order, flags) = a
            .compare(b, signal_quiet)
            .map_err(|source| CpuError::Fpu { eip, source })?;
        self.fp_flags(flags, eip)?;
        let (c0, c2, c3) = match order {
            None => (true, true, true),
            Some(std::cmp::Ordering::Less) => (true, false, false),
            Some(std::cmp::Ordering::Equal) => (false, false, true),
            Some(std::cmp::Ordering::Greater) => (false, false, false),
        };
        self.fsw &= !0x200;
        if eflags {
            self.eflags &= !(ZF | PF | CF | OF | SF | AF);
            self.bit(CF, c0);
            self.bit(PF, c2);
            self.bit(ZF, c3);
        } else {
            self.fsw = (self.fsw & !0x4500)
                | if c0 { 0x100 } else { 0 }
                | if c2 { 0x400 } else { 0 }
                | if c3 { 0x4000 } else { 0 };
        }
        for _ in 0..pops {
            self.fp_pop();
        }
        Ok(())
    }

    /// A memory operand for arithmetic: real (keeping an SNaN signalling
    /// until the operation picks its result, reporting a denormal) or integer.
    fn fp_memory_operand(
        &mut self,
        d: &Decode,
        operand: Operand,
        kind: u8,
        eip: u32,
    ) -> Result<Ext80, CpuError> {
        let (outcome, signaling) = match kind {
            0 => {
                let bits = d.read(self, operand, 32)?;
                (
                    Ext80::from_f32_bits(bits),
                    bits & 0x7f80_0000 == 0x7f80_0000
                        && bits & 0x7f_ffff != 0
                        && bits & 0x40_0000 == 0,
                )
            }
            2 => {
                let bits = d.read64(operand)?;
                (
                    Ext80::from_f64_bits(bits),
                    bits & 0x7ff0_0000_0000_0000 == 0x7ff0_0000_0000_0000
                        && bits & 0xf_ffff_ffff_ffff != 0
                        && bits & 0x8_0000_0000_0000 == 0,
                )
            }
            1 => {
                return Ok(Ext80::from_i64(
                    i64::from(d.read(self, operand, 32)? as i32),
                ));
            }
            _ => {
                return Ok(Ext80::from_i64(
                    i64::from(d.read(self, operand, 16)? as i16),
                ));
            }
        };
        let mut value = outcome.value;
        if signaling {
            value.significand &= !(1 << 62);
        }
        let st0 = self.fp_get(0, eip)?;
        if !fp_is_nan(st0) && !fp_is_nan(value) {
            self.fp_flags(outcome.exceptions & fpu::DE, eip)?;
        }
        Ok(value)
    }

    fn fp_tag_word(&self) -> u16 {
        self.ftw
    }

    /// FNSTENV's 28-byte protected-mode image. The last instruction and
    /// operand pointers are not tracked and read as zero.
    fn fp_environment(&self) -> [u8; 28] {
        let mut image = [0; 28];
        for (index, value) in [
            0xffff_0000 | u32::from(self.fcw),
            0xffff_0000 | u32::from(self.fsw),
            0xffff_0000 | u32::from(self.fp_tag_word()),
            0,
            0,
            0,
            0xffff_0000,
        ]
        .into_iter()
        .enumerate()
        {
            image[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        image
    }

    /// FLDENV/FRSTOR: control, status and which registers are empty; the
    /// other tags are recomputed from the register contents.
    fn fp_load_environment(&mut self, image: &[u8]) {
        let word = |index: usize| u16::from_le_bytes([image[index * 4], image[index * 4 + 1]]);
        self.fcw = word(0);
        self.fsw = word(1);
        let tags = word(2);
        for physical in 0..8 {
            if (tags >> (physical * 2)) & 3 == 3 {
                self.ftw |= 3 << (physical * 2);
            } else {
                let top = self.fp_top();
                let logical = (physical + 8 - top) & 7;
                let value = self.st[physical];
                self.fp_set(logical, value);
            }
        }
    }

    fn execute_x87(&mut self, d: &mut Decode, opcode: u8) -> Result<(), CpuError> {
        let eip = d.start;
        let second = d.byte()?;
        // The non-waiting forms skip the pending-exception check.
        let no_wait_register = matches!((opcode, second), (0xdb, 0xe2 | 0xe3) | (0xdf, 0xe0));
        let no_wait_memory =
            second < 0xc0 && matches!((opcode, (second >> 3) & 7), (0xd9, 6 | 7) | (0xdd, 6 | 7));
        let waits = !(no_wait_register || no_wait_memory);
        if waits {
            self.check_x87_pending(eip)?;
        }
        if second >= 0xc0 {
            let i = usize::from(second & 7);
            let group = (second >> 3) & 7;
            match (opcode, group) {
                (0xd8, 2 | 3) | (0xdc, 2 | 3) => {
                    let (a, b) = (self.fp_get(0, eip)?, self.fp_get(i, eip)?);
                    self.fp_compare(a, b, true, false, u8::from(group == 3), eip)?;
                }
                (0xd8, _) => {
                    let (a, b) = (self.fp_get(0, eip)?, self.fp_get(i, eip)?);
                    self.fp_arith(group, a, b, 0, false, eip)?;
                }
                (0xdc | 0xde, 0 | 1 | 4..=7) => {
                    // ST(i) = ST(i) op ST(0); the register forms swap the
                    // reversed and plain subtract/divide encodings.
                    let op = match group {
                        4 => 5,
                        5 => 4,
                        6 => 7,
                        7 => 6,
                        other => other,
                    };
                    let (a, b) = (self.fp_get(i, eip)?, self.fp_get(0, eip)?);
                    self.fp_arith(op, a, b, i, opcode == 0xde, eip)?;
                }
                (0xde, 3) if i == 1 => {
                    let (a, b) = (self.fp_get(0, eip)?, self.fp_get(1, eip)?);
                    self.fp_compare(a, b, true, false, 2, eip)?;
                }
                (0xd9, 0) => {
                    let value = self.fp_get(i, eip)?;
                    self.fsw &= !0x200;
                    self.fp_push(
                        Outcome {
                            value,
                            exceptions: 0,
                            rounded_up: false,
                        },
                        eip,
                    )?;
                }
                (0xd9, 1) => {
                    let (a, b) = (self.fp_get(0, eip)?, self.fp_get(i, eip)?);
                    self.fp_set(0, b);
                    self.fp_set(i, a);
                    self.fsw &= !0x200;
                }
                (0xd9, 2) if i == 0 => {}
                (0xd9, 4) => match i {
                    0 | 1 => {
                        let value = self.fp_get(0, eip)?;
                        let sign = if i == 0 {
                            value.sign_exponent ^ 0x8000
                        } else {
                            value.sign_exponent & 0x7fff
                        };
                        self.fp_set(
                            0,
                            Ext80 {
                                sign_exponent: sign,
                                ..value
                            },
                        );
                        self.fsw &= !0x200;
                    }
                    4 => {
                        let value = self.fp_get(0, eip)?;
                        self.fp_compare(value, Ext80::zero(false), true, false, 0, eip)?;
                    }
                    5 => {
                        let top = self.fp_top();
                        let value = self.st[top];
                        let class = if self.fp_empty(top) {
                            0b101
                        } else {
                            value.examine()
                        };
                        self.fsw = (self.fsw & !0x4700)
                            | if class & 1 != 0 { 0x100 } else { 0 }
                            | if value.negative() { 0x200 } else { 0 }
                            | if class & 2 != 0 { 0x400 } else { 0 }
                            | if class & 4 != 0 { 0x4000 } else { 0 };
                    }
                    _ => return Err(d.unsupported(opcode, Some(second))),
                },
                (0xd9, 5) if i != 7 => {
                    let rounding = self.fp_control(eip)?.rounding;
                    self.fsw &= !0x200;
                    let value = Ext80::constant(i as u8, rounding);
                    self.fp_push(
                        Outcome {
                            value,
                            exceptions: 0,
                            rounded_up: false,
                        },
                        eip,
                    )?;
                }
                (0xd9, 6) => match i {
                    0 => {
                        self.fsw &= !0x200;
                        let x = self.fp_get(0, eip)?;
                        let r = transcendental::exp2m1(x)
                            .map_err(|source| CpuError::Fpu { eip, source })?;
                        let value = self.fp_accept(r, eip)?;
                        self.fp_set(0, value);
                    }
                    1 | 3 => {
                        // FYL2X and FPATAN: ST(1) = f(ST(1), ST(0)), then pop.
                        let control = self.fp_control(eip)?;
                        self.fsw &= !0x200;
                        let (x, y) = (self.fp_get(0, eip)?, self.fp_get(1, eip)?);
                        let r = if i == 1 {
                            transcendental::y_log2_x(y, x, control)
                        } else {
                            transcendental::atan2(y, x)
                        };
                        let value = self.fp_result(r, eip)?;
                        self.fp_set(1, value);
                        self.fp_pop();
                    }
                    2 => {
                        self.fsw &= !0x200;
                        let x = self.fp_get(0, eip)?;
                        match transcendental::tan(x)
                            .map_err(|source| CpuError::Fpu { eip, source })?
                        {
                            None => self.fsw |= 0x400,
                            Some(r) => {
                                let value = self.fp_accept(r, eip)?;
                                self.fsw &= !0x400;
                                self.fp_set(0, value);
                                self.fp_push(
                                    Outcome {
                                        value: Ext80::ONE,
                                        exceptions: 0,
                                        rounded_up: false,
                                    },
                                    eip,
                                )?;
                            }
                        }
                    }
                    4 => {
                        let control = self.fp_control(eip)?;
                        let value = self.fp_get(0, eip)?;
                        let (exponent, significand) = value
                            .extract(control)
                            .map_err(|source| self.fp_error(source, eip))?;
                        self.fp_flags(exponent.exceptions, eip)?;
                        self.fp_set(0, exponent.value);
                        self.fp_push(
                            Outcome {
                                value: significand,
                                exceptions: 0,
                                rounded_up: false,
                            },
                            eip,
                        )?;
                    }
                    6 | 7 => {
                        let top = self.fp_top();
                        self.fp_set_top(if i == 6 { top.wrapping_sub(1) } else { top + 1 } & 7);
                        self.fsw &= !0x200;
                    }
                    5 => self.fp_remainder(true, eip)?,
                    _ => return Err(d.unsupported(opcode, Some(second))),
                },
                (0xd9, 7) => match i {
                    0 => self.fp_remainder(false, eip)?,
                    1 => {
                        let control = self.fp_control(eip)?;
                        self.fsw &= !0x200;
                        let (x, y) = (self.fp_get(0, eip)?, self.fp_get(1, eip)?);
                        let value =
                            self.fp_result(transcendental::y_log2_1p_x(y, x, control), eip)?;
                        self.fp_set(1, value);
                        self.fp_pop();
                    }
                    3 | 6 | 7 => {
                        // FSINCOS, FSIN, FCOS: C2 set and ST(0) kept out of range.
                        self.fsw &= !0x200;
                        let x = self.fp_get(0, eip)?;
                        match transcendental::sincos(x)
                            .map_err(|source| CpuError::Fpu { eip, source })?
                        {
                            None => self.fsw |= 0x400,
                            Some((sine, cosine)) => {
                                self.fsw &= !0x400;
                                if i == 7 {
                                    let value = self.fp_accept(cosine, eip)?;
                                    self.fp_set(0, value);
                                } else {
                                    let value = self.fp_accept(sine, eip)?;
                                    self.fp_set(0, value);
                                    if i == 3 {
                                        self.fp_push(cosine, eip)?;
                                    }
                                }
                            }
                        }
                    }
                    2 => {
                        let control = self.fp_control(eip)?;
                        self.fsw &= !0x200;
                        let value = self.fp_get(0, eip)?;
                        let value = self.fp_result(value.sqrt(control), eip)?;
                        self.fp_set(0, value);
                    }
                    4 => {
                        let control = self.fp_control(eip)?;
                        self.fsw &= !0x200;
                        let value = self.fp_get(0, eip)?;
                        let value = self.fp_result(value.round_to_integral(control), eip)?;
                        self.fp_set(0, value);
                    }
                    5 => {
                        let control = self.fp_control(eip)?;
                        self.fsw &= !0x200;
                        let (a, b) = (self.fp_get(0, eip)?, self.fp_get(1, eip)?);
                        let value = self.fp_result(a.scale(b, control), eip)?;
                        self.fp_set(0, value);
                    }
                    _ => return Err(d.unsupported(opcode, Some(second))),
                },
                (0xda | 0xdb, 0..=3) => {
                    let has = |bit| self.eflags & bit != 0;
                    let condition = match group {
                        0 => has(CF),
                        1 => has(ZF),
                        2 => has(CF) || has(ZF),
                        _ => has(PF),
                    };
                    let (st0, sti) = (self.fp_get(0, eip)?, self.fp_get(i, eip)?);
                    self.fsw &= !0x200;
                    if condition != (opcode == 0xdb) {
                        self.fp_set(0, sti);
                    } else {
                        self.fp_set(0, st0);
                    }
                }
                (0xda, 5) if i == 1 => {
                    let (a, b) = (self.fp_get(0, eip)?, self.fp_get(1, eip)?);
                    self.fp_compare(a, b, false, false, 2, eip)?;
                }
                (0xdb, 4) if i == 2 => self.fsw &= !0x80ff,
                (0xdb, 4) if i == 3 => {
                    self.fcw = 0x037f;
                    self.fsw = 0;
                    self.ftw = 0xffff;
                }
                (0xdb | 0xdf, 5 | 6) => {
                    let (a, b) = (self.fp_get(0, eip)?, self.fp_get(i, eip)?);
                    self.fp_compare(a, b, group == 6, true, u8::from(opcode == 0xdf), eip)?;
                }
                (0xdd, 0) => self.ftw |= 3 << (((self.fp_top() + i) & 7) * 2),
                (0xdd, 2 | 3) => {
                    let value = self.fp_get(0, eip)?;
                    self.fsw &= !0x200;
                    self.fp_set(i, value);
                    if group == 3 {
                        self.fp_pop();
                    }
                }
                (0xdd, 4 | 5) => {
                    let (a, b) = (self.fp_get(0, eip)?, self.fp_get(i, eip)?);
                    self.fp_compare(a, b, false, false, u8::from(group == 5), eip)?;
                }
                (0xdf, 4) if i == 0 => {
                    d.write(self, Operand::Reg(EAX as u8), 16, u32::from(self.fsw))?;
                }
                _ => return Err(d.unsupported(opcode, Some(second))),
            }
            return Ok(());
        }
        let (group, operand) = d.modrm_first(second, &self.regs)?;
        match (opcode, group) {
            (0xd8 | 0xda | 0xdc | 0xde, _) => {
                let kind = match opcode {
                    0xd8 => 0,
                    0xda => 1,
                    0xdc => 2,
                    _ => 3,
                };
                let value = self.fp_memory_operand(d, operand, kind, eip)?;
                let st0 = self.fp_get(0, eip)?;
                if matches!(group, 2 | 3) {
                    self.fp_compare(st0, value, true, false, u8::from(group == 3), eip)?;
                } else {
                    self.fp_arith(group, st0, value, 0, false, eip)?;
                }
            }
            (0xd9 | 0xdd, 0) => {
                let outcome = if opcode == 0xd9 {
                    Ext80::from_f32_bits(d.read(self, operand, 32)?)
                } else {
                    Ext80::from_f64_bits(d.read64(operand)?)
                };
                self.fsw &= !0x200;
                self.fp_push(outcome, eip)?;
            }
            (0xd9 | 0xdd, 2 | 3) => {
                self.fsw &= !0x200;
                let value = self.fp_get(0, eip)?;
                let control = self.fp_control(eip)?;
                if opcode == 0xd9 {
                    let bits = self.fp_result(value.to_f32_bits(control), eip)?;
                    d.write(self, operand, 32, bits)?;
                } else {
                    let bits = self.fp_result(value.to_f64_bits(control), eip)?;
                    d.write64(operand, bits)?;
                }
                if group == 3 {
                    self.fp_pop();
                }
            }
            (0xd9, 4) | (0xdd, 4) => {
                let size = if opcode == 0xd9 { 28 } else { 108 };
                let address = linear(d, operand);
                let mut image = vec![0; size];
                d.memory
                    .read_bytes(address, &mut image)
                    .map_err(|source| CpuError::Memory { eip, source })?;
                self.fp_load_environment(&image[..28]);
                if opcode == 0xdd {
                    for logical in 0..8 {
                        let at = 28 + logical * 10;
                        let value = Ext80 {
                            significand: u64::from_le_bytes(image[at..at + 8].try_into().unwrap()),
                            sign_exponent: u16::from_le_bytes([image[at + 8], image[at + 9]]),
                        };
                        self.st[(self.fp_top() + logical) & 7] = value;
                    }
                    self.fp_load_environment(&image[..28]);
                }
            }
            (0xd9, 5) => self.fcw = d.read(self, operand, 16)? as u16,
            (0xd9, 6) | (0xdd, 6) => {
                let mut image = self.fp_environment().to_vec();
                if opcode == 0xdd {
                    for logical in 0..8 {
                        let value = self.st[(self.fp_top() + logical) & 7];
                        image.extend_from_slice(&value.significand.to_le_bytes());
                        image.extend_from_slice(&value.sign_exponent.to_le_bytes());
                    }
                }
                let address = linear(d, operand);
                d.memory
                    .write_bytes(address, &image)
                    .map_err(|source| CpuError::Memory { eip, source })?;
                if opcode == 0xdd {
                    self.fcw = 0x037f;
                    self.fsw = 0;
                    self.ftw = 0xffff;
                } else {
                    self.fcw |= 0x3f;
                }
            }
            (0xd9, 7) => d.write(self, operand, 16, u32::from(self.fcw))?,
            (0xdd, 7) => d.write(self, operand, 16, u32::from(self.fsw))?,
            (0xdb, 0) | (0xdf, 0 | 5) => {
                let integer = match (opcode, group) {
                    (0xdb, _) => i64::from(d.read(self, operand, 32)? as i32),
                    (_, 0) => i64::from(d.read(self, operand, 16)? as i16),
                    _ => d.read64(operand)? as i64,
                };
                self.fsw &= !0x200;
                self.fp_push(
                    Outcome {
                        value: Ext80::from_i64(integer),
                        exceptions: 0,
                        rounded_up: false,
                    },
                    eip,
                )?;
            }
            (0xdb, 2 | 3) | (0xdf, 2 | 3 | 7) => {
                let bits = match (opcode, group) {
                    (0xdb, _) => 32,
                    (_, 7) => 64,
                    _ => 16,
                };
                self.fsw &= !0x200;
                let value = self.fp_get(0, eip)?;
                let control = self.fp_control(eip)?;
                let integer = self.fp_result(value.to_integer(bits, control), eip)?;
                match bits {
                    64 => d.write64(operand, integer as u64)?,
                    _ => d.write(self, operand, bits, integer as u32)?,
                }
                if group != 2 {
                    self.fp_pop();
                }
            }
            (0xdb, 5) => {
                let address = linear(d, operand);
                let mut bytes = [0; 10];
                d.memory
                    .read_bytes(address, &mut bytes)
                    .map_err(|source| CpuError::Memory { eip, source })?;
                let value = Ext80 {
                    significand: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
                    sign_exponent: u16::from_le_bytes([bytes[8], bytes[9]]),
                };
                self.fsw &= !0x200;
                self.fp_push(
                    Outcome {
                        value,
                        exceptions: 0,
                        rounded_up: false,
                    },
                    eip,
                )?;
            }
            (0xdb, 7) => {
                self.fsw &= !0x200;
                let value = self.fp_get(0, eip)?;
                let mut bytes = [0; 10];
                bytes[..8].copy_from_slice(&value.significand.to_le_bytes());
                bytes[8..].copy_from_slice(&value.sign_exponent.to_le_bytes());
                let address = linear(d, operand);
                d.memory
                    .write_bytes(address, &bytes)
                    .map_err(|source| CpuError::Memory { eip, source })?;
                self.fp_pop();
            }
            _ => return Err(d.unsupported(opcode, Some(second))),
        }
        Ok(())
    }

    /// FPREM/FPREM1 on ST(0) by ST(1): C2 set while incomplete, otherwise
    /// the quotient's low bits in C0, C3, C1.
    fn fp_remainder(&mut self, ieee: bool, eip: u32) -> Result<(), CpuError> {
        let control = self.fp_control(eip)?;
        let (a, b) = (self.fp_get(0, eip)?, self.fp_get(1, eip)?);
        let remainder = a
            .remainder(b, ieee, control)
            .map_err(|source| self.fp_error(source, eip))?;
        self.fp_flags(remainder.value.exceptions, eip)?;
        self.fp_set(0, remainder.value.value);
        let q = remainder.quotient;
        self.fsw = (self.fsw & !0x4700)
            | if remainder.complete { 0 } else { 0x400 }
            | if q & 4 != 0 { 0x100 } else { 0 }
            | if q & 1 != 0 { 0x200 } else { 0 }
            | if q & 2 != 0 { 0x4000 } else { 0 };
        Ok(())
    }

    fn mm(&self, index: u8) -> u64 {
        self.st[usize::from(index & 7)].significand
    }

    /// An MMX write: the register's exponent field reads as all ones.
    fn set_mm(&mut self, index: u8, value: u64) {
        self.st[usize::from(index & 7)] = Ext80 {
            sign_exponent: 0xffff,
            significand: value,
        };
    }

    /// MMX and the SSE integer instructions on MMX registers. MMX registers
    /// are the x87 registers' significands: every instruction but EMMS sets
    /// TOP to 0 and tags all eight valid; EMMS tags them empty.
    fn execute_mmx(&mut self, d: &mut Decode, second: u8) -> Result<(), CpuError> {
        let eip = d.start;
        self.check_x87_pending(eip)?;
        if second == 0x77 {
            self.ftw = 0xffff;
            return Ok(());
        }
        let (reg, operand) = d.modrm(&self.regs)?;
        let source = |cpu: &Cpu, d: &Decode| -> Result<u64, CpuError> {
            match operand {
                Operand::Reg(r) => Ok(cpu.mm(r)),
                _ => d.read64(operand),
            }
        };
        let a = self.mm(reg);
        let result: Option<u64> = match second {
            0x6e => Some(u64::from(d.read(self, operand, 32)?)),
            0x7e => {
                d.write(self, operand, 32, a as u32)?;
                None
            }
            0x6f => Some(source(self, d)?),
            0x7f | 0xe7 => {
                match operand {
                    Operand::Reg(r) if second == 0x7f => self.set_mm(r, a),
                    Operand::Reg(_) => return Err(d.unsupported(0x0f, Some(second))),
                    _ => d.write64(operand, a)?,
                }
                None
            }
            0x60..=0x62 | 0x68..=0x6a => {
                let b = source(self, d)?;
                let bits = 8 << (second & 3);
                let high = second >= 0x68;
                let (x, y) = if high { (a >> 32, b >> 32) } else { (a, b) };
                let mask = (1u64 << bits) - 1;
                Some((0..32 / bits).fold(0, |acc, lane| {
                    let shift = lane * bits;
                    acc | (((x >> shift) & mask) << (2 * shift))
                        | (((y >> shift) & mask) << (2 * shift + bits))
                }))
            }
            0x63 | 0x67 | 0x6b => {
                let b = source(self, d)?;
                let (bits, unsigned) = match second {
                    0x63 => (16, false),
                    0x67 => (16, true),
                    _ => (32, false),
                };
                let out = bits / 2;
                let pack = |value: u64| {
                    (0..64 / bits).fold(0u64, |acc, lane| {
                        let v = sign_extend(value >> (lane * bits), bits);
                        let narrowed = if unsigned {
                            saturate_unsigned(v, out)
                        } else {
                            saturate_signed(v, out)
                        };
                        acc | ((narrowed & ((1 << out) - 1)) << (lane * out))
                    })
                };
                Some(pack(a) | (pack(b) << 32))
            }
            0x64..=0x66 | 0x74..=0x76 => {
                let b = source(self, d)?;
                let bits = 8 << (second & 3);
                let greater = second < 0x74;
                Some(lanewise(a, b, bits, |x, y| {
                    let hit = if greater {
                        sign_extend(x, bits) > sign_extend(y, bits)
                    } else {
                        x == y
                    };
                    if hit { u64::MAX } else { 0 }
                }))
            }
            0x71..=0x73 => {
                let Operand::Reg(target) = operand else {
                    return Err(d.unsupported(0x0f, Some(second)));
                };
                let count = u64::from(d.byte()?);
                let bits = 16 << (second - 0x71);
                let value = self.mm(target);
                let shifted = match (second, reg) {
                    (_, 2) => mmx_shift(value, count, bits, 0),
                    (0x71 | 0x72, 4) => mmx_shift(value, count, bits, 1),
                    (_, 6) => mmx_shift(value, count, bits, 2),
                    _ => return Err(d.unsupported(0x0f, Some(second))),
                };
                self.set_mm(target, shifted);
                None
            }
            0xd1..=0xd3 | 0xe1 | 0xe2 | 0xf1..=0xf3 => {
                let count = source(self, d)?;
                let bits = 8 << (second & 3);
                let kind = match second >> 4 {
                    0xd => 0,
                    0xe => 1,
                    _ => 2,
                };
                Some(mmx_shift(a, count, bits, kind))
            }
            0xd5 | 0xe5 | 0xe4 => {
                let b = source(self, d)?;
                Some(lanewise(a, b, 16, |x, y| match second {
                    0xd5 => x.wrapping_mul(y),
                    0xe5 => ((sign_extend(x, 16) * sign_extend(y, 16)) >> 16) as u64,
                    _ => (x * y) >> 16,
                }))
            }
            0xf5 => {
                let b = source(self, d)?;
                Some(lanewise(a, b, 32, |x, y| {
                    let lo = sign_extend(x, 16) * sign_extend(y, 16);
                    let hi = sign_extend(x >> 16, 16) * sign_extend(y >> 16, 16);
                    (lo + hi) as u64
                }))
            }
            0xd8 | 0xd9 | 0xdc | 0xdd | 0xe8 | 0xe9 | 0xec | 0xed | 0xf8..=0xfa | 0xfc..=0xfe => {
                let b = source(self, d)?;
                let bits = match second {
                    0xd8 | 0xdc | 0xe8 | 0xec | 0xf8 | 0xfc => 8,
                    0xfa | 0xfe => 32,
                    _ => 16,
                };
                let add = matches!(second, 0xdc | 0xdd | 0xec | 0xed | 0xfc..=0xfe);
                Some(lanewise(a, b, bits, |x, y| match second {
                    0xd8 | 0xd9 => saturate_unsigned(x as i64 - y as i64, bits),
                    0xdc | 0xdd => saturate_unsigned(x as i64 + y as i64, bits),
                    0xe8 | 0xe9 => {
                        saturate_signed(sign_extend(x, bits) - sign_extend(y, bits), bits)
                    }
                    0xec | 0xed => {
                        saturate_signed(sign_extend(x, bits) + sign_extend(y, bits), bits)
                    }
                    _ if add => x.wrapping_add(y),
                    _ => x.wrapping_sub(y),
                }))
            }
            0xdb | 0xdf | 0xeb | 0xef => {
                let b = source(self, d)?;
                Some(match second {
                    0xdb => a & b,
                    0xdf => !a & b,
                    0xeb => a | b,
                    _ => a ^ b,
                })
            }
            0xda | 0xde | 0xea | 0xee | 0xe0 | 0xe3 => {
                let b = source(self, d)?;
                Some(match second {
                    0xda => lanewise(a, b, 8, |x, y| x.min(y)),
                    0xde => lanewise(a, b, 8, |x, y| x.max(y)),
                    0xea => lanewise(a, b, 16, |x, y| {
                        sign_extend(x, 16).min(sign_extend(y, 16)) as u64
                    }),
                    0xee => lanewise(a, b, 16, |x, y| {
                        sign_extend(x, 16).max(sign_extend(y, 16)) as u64
                    }),
                    0xe0 => lanewise(a, b, 8, |x, y| (x + y + 1) >> 1),
                    _ => lanewise(a, b, 16, |x, y| (x + y + 1) >> 1),
                })
            }
            0xf6 => {
                let b = source(self, d)?;
                let sum: u64 = (0..8)
                    .map(|n| ((a >> (n * 8)) & 0xff).abs_diff((b >> (n * 8)) & 0xff))
                    .sum();
                Some(sum)
            }
            0x70 => {
                let b = source(self, d)?;
                let order = d.byte()?;
                Some((0..4).fold(0, |acc, lane| {
                    let pick = u64::from((order >> (lane * 2)) & 3);
                    acc | (((b >> (pick * 16)) & 0xffff) << (lane * 16))
                }))
            }
            0xc4 => {
                let word = u64::from(d.read(self, operand, 16)? as u16);
                let lane = u64::from(d.byte()? & 3);
                Some((a & !(0xffff << (lane * 16))) | (word << (lane * 16)))
            }
            0xc5 | 0xd7 => {
                let Operand::Reg(source) = operand else {
                    return Err(d.unsupported(0x0f, Some(second)));
                };
                let value = self.mm(source);
                self.regs[usize::from(reg)] = if second == 0xc5 {
                    let lane = u64::from(d.byte()? & 3);
                    ((value >> (lane * 16)) & 0xffff) as u32
                } else {
                    (0..8)
                        .map(|n| (((value >> (n * 8 + 7)) & 1) as u32) << n)
                        .sum()
                };
                None
            }
            0xf7 => {
                // MASKMOVQ: bytes whose mask byte has its top bit set go to DS:[EDI].
                let Operand::Reg(mask_register) = operand else {
                    return Err(d.unsupported(0x0f, Some(second)));
                };
                let mask = self.mm(mask_register);
                for n in 0..8 {
                    if (mask >> (n * 8 + 7)) & 1 != 0 {
                        let address = self.regs[EDI].wrapping_add(n as u32);
                        d.write(
                            self,
                            Operand::Mem(address),
                            8,
                            ((a >> (n * 8)) & 0xff) as u32,
                        )?;
                    }
                }
                None
            }
            _ => return Err(d.unsupported(0x0f, Some(second))),
        };
        if let Some(value) = result {
            self.set_mm(reg, value);
        }
        self.fp_set_top(0);
        self.ftw = 0;
        Ok(())
    }

    /// Records lane exception flags in MXCSR; an unmasked one faults before
    /// the destination changes.
    fn sse_flags(&mut self, flags: u32, eip: u32) -> Result<(), CpuError> {
        self.mxcsr |= flags & 0x3f;
        let unmasked = flags & !(self.mxcsr >> 7) & 0x3f;
        if unmasked != 0 {
            return Err(CpuError::SimdFloatingPoint {
                eip,
                mxcsr: self.mxcsr,
                exceptions: unmasked as u16,
            });
        }
        Ok(())
    }

    /// CVTSI2SS/CVTPI2PS lane: exact in Ext80, rounded by MXCSR.RC.
    fn sse_from_i32(&mut self, value: u32, eip: u32) -> Result<u32, CpuError> {
        let control = Control {
            precision: fpu::Precision::Single24,
            rounding: match (self.mxcsr >> 13) & 3 {
                0 => fpu::Rounding::NearestEven,
                1 => fpu::Rounding::Down,
                2 => fpu::Rounding::Up,
                _ => fpu::Rounding::Zero,
            },
            exception_mask: ((self.mxcsr >> 7) & 0x3f) as u16,
        };
        match Ext80::from_i64(i64::from(value as i32)).to_f32_bits(control) {
            Ok(outcome) => {
                self.mxcsr |= u32::from(outcome.exceptions);
                Ok(outcome.value)
            }
            Err(FpuError::UnmaskedException { exceptions }) => {
                self.mxcsr |= u32::from(exceptions);
                Err(CpuError::SimdFloatingPoint {
                    eip,
                    mxcsr: self.mxcsr,
                    exceptions,
                })
            }
            Err(source) => Err(CpuError::Fpu { eip, source }),
        }
    }

    fn sse_rounding(&self, eip: u32) -> Result<(), CpuError> {
        if (self.mxcsr >> 13) & 3 != 0 {
            return Err(CpuError::Invalid {
                eip,
                reason: "SSE rounding modes other than nearest are not implemented",
            });
        }
        Ok(())
    }

    /// The SSE1 single-precision set: packed (no prefix) and scalar (F3).
    fn execute_sse(&mut self, d: &mut Decode, second: u8, scalar: bool) -> Result<(), CpuError> {
        let eip = d.start;
        if scalar
            && !matches!(second, 0x10 | 0x11 | 0x2a | 0x2c | 0x2d | 0x51..=0x53 | 0x58 | 0x59 | 0x5c..=0x5f | 0xc2)
        {
            return Err(d.unsupported(0xf3, Some(second)));
        }
        if second == 0xae {
            let (group, operand) = d.modrm(&self.regs)?;
            return match (group, operand) {
                (2, Operand::Mem(_)) => {
                    let value = d.read(self, operand, 32)?;
                    if value & !sse::MXCSR_WRITABLE != 0 {
                        return Err(CpuError::Invalid {
                            eip,
                            reason: "LDMXCSR sets reserved bits (general protection)",
                        });
                    }
                    self.mxcsr = value;
                    Ok(())
                }
                (3, Operand::Mem(_)) => d.write(self, operand, 32, self.mxcsr),
                (7, Operand::Reg(_)) => Ok(()), // SFENCE: stores are already ordered.
                _ => Err(d.unsupported(0x0f, Some(0xae))),
            };
        }
        let (reg, operand) = d.modrm(&self.regs)?;
        let reg = reg as usize;
        let destination = self.xmm[reg];
        // A scalar memory source is 32 bits; packed ones are 128 bits and
        // aligned except for MOVUPS.
        let source = |cpu: &Cpu, d: &Decode, aligned: bool| -> Result<u128, CpuError> {
            if scalar && !matches!(operand, Operand::Reg(_)) {
                d.read(cpu, operand, 32).map(u128::from)
            } else {
                d.read_xmm(cpu, operand, aligned)
            }
        };
        let low = |value: u128, lane: u32| (value & !u128::from(u32::MAX)) | u128::from(lane);
        match second {
            0x10 | 0x11 => {
                if second == 0x10 {
                    self.xmm[reg] = match (scalar, operand) {
                        // MOVSS reg,reg keeps the upper lanes; a load clears them.
                        (true, Operand::Reg(source)) => {
                            low(destination, self.xmm[source as usize] as u32)
                        }
                        (true, _) => u128::from(d.read(self, operand, 32)?),
                        (false, _) => d.read_xmm(self, operand, false)?,
                    };
                } else {
                    match (scalar, operand) {
                        (true, Operand::Reg(target)) => {
                            self.xmm[target as usize] =
                                low(self.xmm[target as usize], destination as u32)
                        }
                        (true, _) => d.write(self, operand, 32, destination as u32)?,
                        (false, _) => d.write_xmm(self, operand, destination, false)?,
                    }
                }
            }
            0x12 | 0x16 => {
                // MOVLPS/MOVHPS load 64 bits; the register forms are MOVHLPS/MOVLHPS.
                let half = match operand {
                    Operand::Reg(source) => {
                        let source = self.xmm[source as usize];
                        if second == 0x12 {
                            source >> 64
                        } else {
                            source & u128::from(u64::MAX)
                        }
                    }
                    _ => u128::from(d.read64(operand)?),
                };
                self.xmm[reg] = if second == 0x12 {
                    (destination & !u128::from(u64::MAX)) | half
                } else {
                    (destination & u128::from(u64::MAX)) | (half << 64)
                };
            }
            0x13 | 0x17 => {
                if matches!(operand, Operand::Reg(_)) {
                    return Err(d.unsupported(0x0f, Some(second)));
                }
                let half = if second == 0x13 {
                    destination as u64
                } else {
                    (destination >> 64) as u64
                };
                d.write64(operand, half)?;
            }
            0x14 | 0x15 => {
                let a = sse::lanes(destination);
                let b = sse::lanes(source(self, d, true)?);
                self.xmm[reg] = if second == 0x14 {
                    sse::pack([a[0], b[0], a[1], b[1]])
                } else {
                    sse::pack([a[2], b[2], a[3], b[3]])
                };
            }
            0x28 => self.xmm[reg] = d.read_xmm(self, operand, true)?,
            0x29 => d.write_xmm(self, operand, destination, true)?,
            0x2b => {
                if matches!(operand, Operand::Reg(_)) {
                    return Err(d.unsupported(0x0f, Some(second)));
                }
                d.write_xmm(self, operand, destination, true)?;
            }
            0x2a => {
                // Every MXCSR rounding mode, through the exact Ext80 path.
                if scalar {
                    let value = self.sse_from_i32(d.read(self, operand, 32)?, eip)?;
                    self.xmm[reg] = low(destination, value);
                } else {
                    // CVTPI2PS from an MMX register is an MMX instruction too.
                    let pair = match operand {
                        Operand::Reg(r) => {
                            self.check_x87_pending(eip)?;
                            self.fp_set_top(0);
                            self.ftw = 0;
                            self.mm(r)
                        }
                        _ => d.read64(operand)?,
                    };
                    let a = self.sse_from_i32(pair as u32, eip)?;
                    let b = self.sse_from_i32((pair >> 32) as u32, eip)?;
                    let lanes = sse::lanes(destination);
                    self.xmm[reg] = sse::pack([a, b, lanes[2], lanes[3]]);
                }
            }
            0x2c | 0x2d if !scalar => {
                // CVT(T)PS2PI: the two low lanes into an MMX register.
                if second == 0x2d {
                    self.sse_rounding(eip)?;
                }
                let lanes = match operand {
                    Operand::Reg(r) => self.xmm[r as usize],
                    _ => u128::from(d.read64(operand)?),
                };
                let (low, f0) = sse::to_i32(lanes as u32, second == 0x2c);
                let (high, f1) = sse::to_i32((lanes >> 32) as u32, second == 0x2c);
                self.check_x87_pending(eip)?;
                self.sse_flags(f0 | f1, eip)?;
                self.set_mm(reg as u8, u64::from(low) | (u64::from(high) << 32));
                self.fp_set_top(0);
                self.ftw = 0;
            }
            0x2c | 0x2d => {
                if second == 0x2d {
                    self.sse_rounding(eip)?;
                }
                let value = source(self, d, false)? as u32;
                let (integer, flags) = sse::to_i32(value, second == 0x2c);
                self.sse_flags(flags, eip)?;
                self.regs[reg] = integer;
            }
            0x2e | 0x2f => {
                let b = match operand {
                    Operand::Reg(source) => self.xmm[source as usize] as u32,
                    _ => d.read(self, operand, 32)?,
                };
                let ((zf, pf, cf), flags) =
                    sse::compare_scalar(destination as u32, b, second == 0x2f);
                self.sse_flags(flags, eip)?;
                self.eflags &= !(ZF | PF | CF | OF | SF | AF);
                self.bit(ZF, zf);
                self.bit(PF, pf);
                self.bit(CF, cf);
            }
            0x50 => {
                let Operand::Reg(source) = operand else {
                    return Err(d.unsupported(0x0f, Some(second)));
                };
                let lanes = sse::lanes(self.xmm[source as usize]);
                self.regs[reg] = lanes
                    .iter()
                    .enumerate()
                    .map(|(n, lane)| (lane >> 31) << n)
                    .sum();
            }
            0x51..=0x53 => {
                if second == 0x51 {
                    self.sse_rounding(eip)?;
                }
                let input = sse::lanes(source(self, d, true)?);
                let count = if scalar { 1 } else { 4 };
                let mut out = sse::lanes(destination);
                let mut flags = 0;
                for lane in 0..count {
                    out[lane] = match second {
                        0x51 => {
                            let (value, f) = sse::sqrt(input[lane]);
                            flags |= f;
                            value
                        }
                        0x52 => sse::reciprocal_sqrt(input[lane]),
                        _ => sse::reciprocal(input[lane]),
                    };
                }
                self.sse_flags(flags, eip)?;
                self.xmm[reg] = sse::pack(out);
            }
            0x54..=0x57 => {
                let b = source(self, d, true)?;
                self.xmm[reg] = match second {
                    0x54 => destination & b,
                    0x55 => !destination & b,
                    0x56 => destination | b,
                    _ => destination ^ b,
                };
            }
            0x58 | 0x59 | 0x5c..=0x5f => {
                let op = match second {
                    0x58 => sse::Arith::Add,
                    0x59 => sse::Arith::Mul,
                    0x5c => sse::Arith::Sub,
                    0x5d => sse::Arith::Min,
                    0x5e => sse::Arith::Div,
                    _ => sse::Arith::Max,
                };
                if !matches!(op, sse::Arith::Min | sse::Arith::Max) {
                    self.sse_rounding(eip)?;
                }
                let a = sse::lanes(destination);
                let b = sse::lanes(source(self, d, true)?);
                let mut out = a;
                let mut flags = 0;
                for lane in 0..if scalar { 1 } else { 4 } {
                    let (value, f) = sse::arith(op, a[lane], b[lane], self.mxcsr);
                    out[lane] = value;
                    flags |= f;
                }
                self.sse_flags(flags, eip)?;
                self.xmm[reg] = sse::pack(out);
            }
            0xc2 => {
                let b = sse::lanes(source(self, d, true)?);
                let predicate = d.byte()?;
                if predicate > 7 {
                    return Err(CpuError::Invalid {
                        eip,
                        reason: "CMPPS predicate above 7 is reserved",
                    });
                }
                let a = sse::lanes(destination);
                let mut out = a;
                let mut flags = 0;
                for lane in 0..if scalar { 1 } else { 4 } {
                    let (result, f) = sse::compare(predicate, a[lane], b[lane]);
                    out[lane] = if result { u32::MAX } else { 0 };
                    flags |= f;
                }
                self.sse_flags(flags, eip)?;
                self.xmm[reg] = sse::pack(out);
            }
            0xc6 => {
                let b = sse::lanes(source(self, d, true)?);
                let order = d.byte()?;
                let a = sse::lanes(destination);
                let pick = |lanes: [u32; 4], shift: u8| lanes[usize::from((order >> shift) & 3)];
                self.xmm[reg] = sse::pack([pick(a, 0), pick(a, 2), pick(b, 4), pick(b, 6)]);
            }
            _ => return Err(d.unsupported(0x0f, Some(second))),
        }
        Ok(())
    }

    fn condition(&self, condition: u8) -> bool {
        let has = |bit| self.eflags & bit != 0;
        match condition & 15 {
            0 => has(OF),
            1 => !has(OF),
            2 => has(CF),
            3 => !has(CF),
            4 => has(ZF),
            5 => !has(ZF),
            6 => has(CF) || has(ZF),
            7 => !has(CF) && !has(ZF),
            8 => has(SF),
            9 => !has(SF),
            10 => has(PF),
            11 => !has(PF),
            12 => has(SF) != has(OF),
            13 => has(SF) == has(OF),
            14 => has(ZF) || has(SF) != has(OF),
            _ => !has(ZF) && has(SF) == has(OF),
        }
    }
    fn check_x87_pending(&self, eip: u32) -> Result<(), CpuError> {
        if self.fsw & !self.fcw & 0x3f != 0 {
            Err(CpuError::FloatingPoint {
                eip,
                control: self.fcw,
                status: self.fsw,
            })
        } else {
            Ok(())
        }
    }
    fn fp_top(&self) -> usize {
        usize::from((self.fsw >> 11) & 7)
    }
    fn fp_set_top(&mut self, top: usize) {
        self.fsw = (self.fsw & !0x3800) | ((top as u16 & 7) << 11);
    }
    fn fp_empty(&self, physical: usize) -> bool {
        (self.ftw >> (physical * 2)) & 3 == 3
    }
    fn fp_set(&mut self, logical: usize, value: Ext80) {
        let physical = (self.fp_top() + logical) & 7;
        self.st[physical] = value;
        let exponent = value.sign_exponent & 0x7fff;
        let tag = if exponent == 0 && value.significand == 0 {
            1 // zero
        } else if exponent == 0 || exponent == 0x7fff || value.significand >> 63 == 0 {
            2 // denormal, infinity, NaN or unsupported encoding
        } else {
            0 // normal
        };
        self.ftw = (self.ftw & !(3 << (physical * 2))) | (tag << (physical * 2));
    }
    fn fp_flags(&mut self, exceptions: u16, eip: u32) -> Result<(), CpuError> {
        self.fsw |= exceptions & 0x3f;
        if exceptions & !self.fcw & 0x3f != 0 {
            self.fsw |= 0x8080; // exception summary and busy
            return Err(CpuError::FloatingPoint {
                eip,
                control: self.fcw,
                status: self.fsw,
            });
        }
        Ok(())
    }
    fn fp_stack_fault(&mut self, overflow: bool, eip: u32) -> Result<(), CpuError> {
        self.fsw = (self.fsw & !0x200) | 0x40 | if overflow { 0x200 } else { 0 };
        self.fp_flags(fpu::IE, eip)
    }
    fn fp_get(&mut self, logical: usize, eip: u32) -> Result<Ext80, CpuError> {
        let physical = (self.fp_top() + logical) & 7;
        if self.fp_empty(physical) {
            self.fp_stack_fault(false, eip)?;
            Ok(Ext80::INDEFINITE)
        } else {
            Ok(self.st[physical])
        }
    }
    fn fp_accept<T>(&mut self, outcome: Outcome<T>, eip: u32) -> Result<T, CpuError> {
        self.fsw = (self.fsw & !0x200) | if outcome.rounded_up { 0x200 } else { 0 };
        self.fp_flags(outcome.exceptions, eip)?;
        Ok(outcome.value)
    }
    fn fp_result<T>(
        &mut self,
        result: Result<Outcome<T>, FpuError>,
        eip: u32,
    ) -> Result<T, CpuError> {
        match result {
            Ok(outcome) => self.fp_accept(outcome, eip),
            Err(FpuError::UnmaskedException { exceptions }) => {
                self.fsw &= !0x200;
                self.fp_flags(exceptions, eip)?;
                unreachable!("unmasked FPU error must raise a CPU error")
            }
            Err(source) => Err(CpuError::Fpu { eip, source }),
        }
    }
    fn fp_control(&self, eip: u32) -> Result<Control, CpuError> {
        Control::from_word(self.fcw).map_err(|source| CpuError::Fpu { eip, source })
    }
    fn fp_push(&mut self, outcome: Outcome<Ext80>, eip: u32) -> Result<(), CpuError> {
        let next = self.fp_top().wrapping_sub(1) & 7;
        let value = if !self.fp_empty(next) {
            self.fp_stack_fault(true, eip)?;
            Ext80::INDEFINITE
        } else {
            self.fp_accept(outcome, eip)?
        };
        self.fp_set_top(next);
        self.fp_set(0, value);
        Ok(())
    }
    fn fp_pop(&mut self) {
        let top = self.fp_top();
        self.ftw |= 3 << (top * 2);
        self.fp_set_top((top + 1) & 7);
    }
    pub fn step(&mut self, memory: &mut Memory) -> Result<StepOutcome, CpuError> {
        // Only extended opcodes can modify the large register files. EIP
        // is committed after the last fallible operation. Keep the integer
        // rollback small on the common path (including REP iterations).
        let regs = self.regs;
        let flags = self.eflags;
        let result = self.execute(memory);
        if result.is_ok() {
            self.tsc = self.tsc.wrapping_add(1);
        } else {
            self.regs = regs;
            self.eflags = flags;
        }
        result
    }

    fn extended(
        &mut self,
        execute: impl FnOnce(&mut Cpu) -> Result<(), CpuError>,
    ) -> Result<(), CpuError> {
        let before = *self;
        let result = execute(self);
        if result.is_err() {
            let fsw = self.fsw;
            let mxcsr = self.mxcsr;
            *self = before;
            // Arithmetic exceptions update sticky status while suppressing
            // destination, stack and instruction-pointer changes.
            if matches!(result, Err(CpuError::FloatingPoint { .. })) {
                self.fsw = fsw;
            }
            if matches!(result, Err(CpuError::SimdFloatingPoint { .. })) {
                self.mxcsr = mxcsr;
            }
        }
        result
    }
    fn execute(&mut self, memory: &mut Memory) -> Result<StepOutcome, CpuError> {
        let mut d = Decode {
            head: memory.ram_read(self.eip),
            memory,
            start: self.eip,
            next: self.eip,
            length: 0,
            segment_base: 0,
        };
        let mut operand16 = false;
        let mut repeat = false;
        let mut repeat_ne = false;
        let opcode = loop {
            let byte = d.byte()?;
            match byte {
                0x66 => operand16 = true,
                0x64 => d.segment_base = self.fs_base,
                0x26 | 0x2e | 0x36 | 0x3e => d.segment_base = 0,
                // One processor and no bus model: LOCK only orders memory,
                // which a sequential interpreter already does.
                0xf0 => {}
                0xf3 => {
                    repeat = true;
                    repeat_ne = false;
                }
                0xf2 => {
                    repeat = true;
                    repeat_ne = true;
                }
                _ => break byte,
            }
        };
        let word_bits = if operand16 { 16 } else { 32 };
        let string = matches!(opcode, 0xa4..=0xa7 | 0xaa..=0xaf);
        // F3 also selects PAUSE (F3 90) and SSE scalar forms (F3 0F); F2 0F is SSE2.
        let allowed = string || (!repeat_ne && matches!(opcode, 0x90 | 0x0f));
        if repeat && !allowed {
            return Err(d.unsupported(if repeat_ne { 0xf2 } else { 0xf3 }, Some(opcode)));
        }
        // A 16-bit operand size truncates EIP for near branches, or changes a
        // frame's slot size: not used by Xbox code, so it stays diagnostic.
        if operand16
            && matches!(opcode, 0x70..=0x7f | 0xc2 | 0xc3 | 0xc8 | 0xc9 | 0xe0..=0xe3 | 0xe8 | 0xe9 | 0xeb | 0x60 | 0x61)
        {
            return Err(d.unsupported(0x66, Some(opcode)));
        }
        let mut next = None;
        let mut outcome = StepOutcome::Continue;
        match opcode {
            0x00..=0x3d if opcode & 7 <= 5 => {
                let operation = (opcode >> 3) & 7;
                let form = opcode & 7;
                let bits = if form & 1 == 0 { 8 } else { word_bits };
                let (dst, a, b) = if form < 4 {
                    let (r, rm) = d.modrm(&self.regs)?;
                    let reg = Operand::Reg(r);
                    let (dst, src) = if form & 2 == 0 { (rm, reg) } else { (reg, rm) };
                    (dst, d.read(self, dst, bits)?, d.read(self, src, bits)?)
                } else {
                    let immediate = d.immediate(bits)?;
                    (
                        Operand::Reg(0),
                        d.read(self, Operand::Reg(0), bits)?,
                        immediate,
                    )
                };
                let result = self.alu(operation, a, b, bits);
                if operation != 7 {
                    d.write(self, dst, bits, result)?;
                }
            }
            0x40..=0x4f => {
                let reg = (opcode & 7) as usize;
                let cf = self.eflags & CF;
                let result = self.alu(
                    if opcode & 8 == 0 { 0 } else { 5 },
                    self.regs[reg],
                    1,
                    word_bits,
                );
                self.eflags = (self.eflags & !CF) | cf;
                d.write(self, Operand::Reg(reg as u8), word_bits, result)?;
            }
            0x50..=0x57 => d.push(self, self.regs[(opcode & 7) as usize], word_bits)?,
            0x58..=0x5f => {
                let value = d.pop(self, word_bits)?;
                d.write(self, Operand::Reg(opcode & 7), word_bits, value)?;
            }
            0x68 | 0x6a => {
                let value = if opcode == 0x68 {
                    d.immediate(word_bits)?
                } else {
                    d.byte()? as i8 as i32 as u32
                };
                d.push(self, value, word_bits)?;
            }
            0x69 | 0x6b => {
                let (reg, operand) = d.modrm(&self.regs)?;
                let value = signed(d.read(self, operand, word_bits)?, word_bits);
                let immediate = if opcode == 0x69 {
                    signed(d.immediate(word_bits)?, word_bits)
                } else {
                    d.byte()? as i8 as i64
                };
                let product = value * immediate;
                d.write(self, Operand::Reg(reg), word_bits, product as u32)?;
                self.bit(CF | OF, product != signed(product as u32, word_bits));
            }
            0x70..=0x7f => {
                let displacement = d.byte()? as i8 as i32 as u32;
                if self.condition(opcode & 15) {
                    next = Some(d.next.wrapping_add(displacement));
                }
            }
            0x80 | 0x81 | 0x83 => {
                let (operation, operand) = d.modrm(&self.regs)?;
                let bits = if opcode == 0x80 { 8 } else { word_bits };
                let value = d.read(self, operand, bits)?;
                let immediate = match opcode {
                    0x80 => u32::from(d.byte()?),
                    0x81 => d.immediate(word_bits)?,
                    _ => d.byte()? as i8 as i32 as u32,
                };
                let result = self.alu(operation, value, immediate, bits);
                if operation != 7 {
                    d.write(self, operand, bits, result)?;
                }
            }
            0x84 | 0x85 => {
                let (reg, operand) = d.modrm(&self.regs)?;
                let bits = if opcode == 0x84 { 8 } else { word_bits };
                let (a, b) = (
                    d.read(self, operand, bits)?,
                    d.read(self, Operand::Reg(reg), bits)?,
                );
                self.alu(4, a, b, bits);
            }
            0x86 | 0x87 => {
                let (reg, operand) = d.modrm(&self.regs)?;
                let bits = if opcode == 0x86 { 8 } else { word_bits };
                let (a, b) = (
                    d.read(self, operand, bits)?,
                    d.read(self, Operand::Reg(reg), bits)?,
                );
                d.write(self, operand, bits, b)?;
                d.write(self, Operand::Reg(reg), bits, a)?;
            }
            0x88..=0x8b => {
                let (reg, rm) = d.modrm(&self.regs)?;
                let bits = if opcode & 1 == 0 { 8 } else { word_bits };
                let (dst, src) = if opcode & 2 == 0 {
                    (rm, Operand::Reg(reg))
                } else {
                    (Operand::Reg(reg), rm)
                };
                let value = d.read(self, src, bits)?;
                d.write(self, dst, bits, value)?;
            }
            0x8d => {
                let (reg, operand) = d.modrm(&self.regs)?;
                let Operand::Mem(address) = operand else {
                    return Err(CpuError::Invalid {
                        eip: d.start,
                        reason: "LEA requires a memory operand",
                    });
                };
                d.write(self, Operand::Reg(reg), word_bits, address)?;
            }
            0x8f => {
                // The effective address uses ESP after the pop (Intel SDM).
                let value = d.pop(self, word_bits)?;
                let (group, operand) = d.modrm(&self.regs)?;
                if group != 0 {
                    return Err(d.unsupported(opcode, Some(group)));
                }
                d.write(self, operand, word_bits, value)?;
            }
            0x90 => {}
            0x27 | 0x2f => self.decimal_adjust(opcode == 0x2f),
            0x37 | 0x3f => {
                let al = self.regs[EAX] & 0xff;
                if al & 0x0f > 9 || self.eflags & AF != 0 {
                    let ax = if opcode == 0x37 {
                        (self.regs[EAX] & 0xffff).wrapping_add(0x106)
                    } else {
                        let ax = (self.regs[EAX] & 0xffff).wrapping_sub(6);
                        (ax & 0xff) | (((self.regs[EAX] >> 8).wrapping_sub(1) & 0xff) << 8)
                    };
                    self.regs[EAX] = (self.regs[EAX] & !0xffff) | (ax & 0xffff);
                    self.bit(AF | CF, true);
                } else {
                    self.bit(AF | CF, false);
                }
                self.regs[EAX] &= !0x0f;
            }
            0x60 => {
                let esp = self.regs[ESP];
                for reg in [EAX, ECX, EDX, EBX] {
                    d.push(self, self.regs[reg], 32)?;
                }
                d.push(self, esp, 32)?;
                for reg in [EBP, ESI, EDI] {
                    d.push(self, self.regs[reg], 32)?;
                }
            }
            0x61 => {
                for reg in [EDI, ESI, EBP] {
                    self.regs[reg] = d.pop(self, 32)?;
                }
                d.pop(self, 32)?;
                for reg in [EBX, EDX, ECX, EAX] {
                    self.regs[reg] = d.pop(self, 32)?;
                }
            }
            0x9e => {
                let ah = (self.regs[EAX] >> 8) & (SF | ZF | AF | PF | CF);
                self.eflags = (self.eflags & !(SF | ZF | AF | PF | CF)) | ah;
            }
            0x9f => {
                let flags = (self.eflags & (SF | ZF | AF | PF | CF)) | 2;
                self.regs[EAX] = (self.regs[EAX] & !0xff00) | (flags << 8);
            }
            0xc8 => {
                let size = u32::from(d.word()?);
                let level = d.byte()? & 31;
                d.push(self, self.regs[EBP], 32)?;
                let frame = self.regs[ESP];
                for _ in 1..level {
                    self.regs[EBP] = self.regs[EBP].wrapping_sub(4);
                    let value = d.read(self, Operand::Linear(self.regs[EBP]), 32)?;
                    d.push(self, value, 32)?;
                }
                if level > 0 {
                    d.push(self, frame, 32)?;
                }
                self.regs[EBP] = frame;
                self.regs[ESP] = self.regs[ESP].wrapping_sub(size);
            }
            0xd4 => {
                let base = u32::from(d.byte()?);
                if base == 0 {
                    return Err(CpuError::DivideError { eip: d.start });
                }
                let al = self.regs[EAX] & 0xff;
                let ax = ((al / base) << 8) | (al % base);
                self.regs[EAX] = (self.regs[EAX] & !0xffff) | ax;
                self.szp(ax, 8);
            }
            0xd5 => {
                let base = u32::from(d.byte()?);
                let ax = self.regs[EAX];
                let al = ((ax & 0xff) + ((ax >> 8) & 0xff) * base) & 0xff;
                self.regs[EAX] = (ax & !0xffff) | al;
                self.szp(al, 8);
            }
            0xd7 => {
                let address = self.regs[EBX].wrapping_add(self.regs[EAX] & 0xff);
                let value = d.read(self, Operand::Mem(address), 8)?;
                self.set_reg8(0, value as u8);
            }
            0xe0..=0xe3 => {
                let displacement = d.byte()? as i8 as i32 as u32;
                let taken = if opcode == 0xe3 {
                    self.regs[ECX] == 0
                } else {
                    self.regs[ECX] = self.regs[ECX].wrapping_sub(1);
                    let zero = self.eflags & ZF != 0;
                    self.regs[ECX] != 0
                        && match opcode {
                            0xe0 => !zero,
                            0xe1 => zero,
                            _ => true,
                        }
                };
                if taken {
                    next = Some(d.next.wrapping_add(displacement));
                }
            }
            0xf5 => self.eflags ^= CF,
            // IN and OUT, the port from an immediate byte or DX. Ring 0 has
            // full I/O permission; a port without a device stops the run.
            0xe4 | 0xe5 | 0xec | 0xed => {
                let port = if opcode & 8 == 0 {
                    u16::from(d.byte()?)
                } else {
                    self.regs[EDX] as u16
                };
                let size = if opcode & 1 == 0 { 1 } else { word_bits / 8 };
                let value = d
                    .memory
                    .port_read(port, size)
                    .map_err(|error| CpuError::Port {
                        eip: d.start,
                        error,
                    })?;
                d.write(self, Operand::Reg(0), size * 8, value)?;
            }
            0xe6 | 0xe7 | 0xee | 0xef => {
                let port = if opcode & 8 == 0 {
                    u16::from(d.byte()?)
                } else {
                    self.regs[EDX] as u16
                };
                let size = if opcode & 1 == 0 { 1 } else { word_bits / 8 };
                let value = self.regs[EAX] & mask(size * 8);
                d.memory
                    .port_write(port, size, value)
                    .map_err(|error| CpuError::Port {
                        eip: d.start,
                        error,
                    })?;
            }
            0x91..=0x97 => {
                let reg = opcode & 7;
                let value = d.read(self, Operand::Reg(reg), word_bits)?;
                d.write(self, Operand::Reg(reg), word_bits, self.regs[EAX])?;
                d.write(self, Operand::Reg(0), word_bits, value)?;
            }
            0x98 => {
                let value = if operand16 {
                    self.regs[EAX] as i8 as i16 as u16 as u32
                } else {
                    self.regs[EAX] as i16 as i32 as u32
                };
                d.write(self, Operand::Reg(0), word_bits, value)?;
            }
            0x99 => {
                let value = if self.regs[EAX] & (1 << (word_bits - 1)) != 0 {
                    mask(word_bits)
                } else {
                    0
                };
                d.write(self, Operand::Reg(EDX as u8), word_bits, value)?;
            }
            0x9b => self.check_x87_pending(d.start)?,
            0x9c => d.push(self, self.eflags & 0x00fc_ffff, word_bits)?,
            0x9d => {
                let value = d.pop(self, word_bits)?;
                // Flat Xbox bootstrap runs at CPL0. RF is cleared; VM/VIF/VIP
                // are not changed by POPFD. Descriptor/interrupt delivery is
                // outside this diagnostic CPU.
                let writable = 0x0024_7fd5 & mask(word_bits);
                self.eflags = ((self.eflags & !writable & !(1 << 16)) | (value & writable)) | 2;
            }
            0xa0..=0xa3 => {
                let address = d.dword()?;
                let bits = if opcode & 1 == 0 { 8 } else { word_bits };
                let (dst, src) = if opcode & 2 == 0 {
                    (Operand::Reg(0), Operand::Mem(address))
                } else {
                    (Operand::Mem(address), Operand::Reg(0))
                };
                let value = d.read(self, src, bits)?;
                d.write(self, dst, bits, value)?;
            }
            0xa4..=0xa7 | 0xaa..=0xaf => {
                // One iteration per step: a repeated instruction re-executes
                // itself until ECX (or the REPE/REPNE condition) ends it.
                if !repeat || self.regs[ECX] != 0 {
                    let bits = if opcode & 1 == 0 { 8 } else { word_bits };
                    let amount = if self.eflags & DF == 0 {
                        bits / 8
                    } else {
                        (bits / 8).wrapping_neg()
                    };
                    let (uses_esi, uses_edi) = match opcode {
                        0xa4..=0xa7 => (true, true),
                        0xaa | 0xab | 0xae | 0xaf => (false, true),
                        _ => (true, false),
                    };
                    match opcode {
                        0xa4 | 0xa5 => {
                            let value = d.read(self, Operand::Mem(self.regs[ESI]), bits)?;
                            d.write(self, Operand::Linear(self.regs[EDI]), bits, value)?;
                        }
                        0xaa | 0xab => {
                            let value = d.read(self, Operand::Reg(0), bits)?;
                            d.write(self, Operand::Linear(self.regs[EDI]), bits, value)?;
                        }
                        0xac | 0xad => {
                            let value = d.read(self, Operand::Mem(self.regs[ESI]), bits)?;
                            d.write(self, Operand::Reg(0), bits, value)?;
                        }
                        0xa6 | 0xa7 => {
                            let a = d.read(self, Operand::Mem(self.regs[ESI]), bits)?;
                            let b = d.read(self, Operand::Linear(self.regs[EDI]), bits)?;
                            self.alu(7, a, b, bits);
                        }
                        _ => {
                            let a = d.read(self, Operand::Reg(0), bits)?;
                            let b = d.read(self, Operand::Linear(self.regs[EDI]), bits)?;
                            self.alu(7, a, b, bits);
                        }
                    }
                    if uses_edi {
                        self.regs[EDI] = self.regs[EDI].wrapping_add(amount);
                    }
                    if uses_esi {
                        self.regs[ESI] = self.regs[ESI].wrapping_add(amount);
                    }
                    if repeat {
                        self.regs[ECX] = self.regs[ECX].wrapping_sub(1);
                        let compares = matches!(opcode, 0xa6 | 0xa7 | 0xae | 0xaf);
                        let zero = self.eflags & ZF != 0;
                        if self.regs[ECX] != 0 && (!compares || zero != repeat_ne) {
                            next = Some(d.start);
                        }
                    }
                }
            }
            0xa8 | 0xa9 => {
                let bits = if opcode == 0xa8 { 8 } else { word_bits };
                let immediate = d.immediate(bits)?;
                self.alu(4, d.read(self, Operand::Reg(0), bits)?, immediate, bits);
            }
            0xb0..=0xb7 => self.set_reg8(opcode & 7, d.byte()?),
            0xb8..=0xbf => {
                let value = d.immediate(word_bits)?;
                d.write(self, Operand::Reg(opcode & 7), word_bits, value)?;
            }
            0xc0 | 0xc1 | 0xd0 | 0xd1 | 0xd2 | 0xd3 => {
                let (operation, operand) = d.modrm(&self.regs)?;
                let bits = if opcode & 1 == 0 { 8 } else { word_bits };
                let count = match opcode {
                    0xc0 | 0xc1 => u32::from(d.byte()?),
                    0xd0 | 0xd1 => 1,
                    _ => self.regs[ECX] & 0xff,
                };
                let value = d.read(self, operand, bits)?;
                let result = match operation {
                    0..=3 => self.rotate(operation, value, count, bits),
                    // SAL (/6) is an alias of SHL (/4).
                    6 => self.shift(4, value, count, bits),
                    _ => self.shift(operation, value, count, bits),
                };
                if count & 31 != 0 {
                    d.write(self, operand, bits, result)?;
                }
            }
            0xc2 | 0xc3 => {
                let extra = if opcode == 0xc2 {
                    u32::from(d.word()?)
                } else {
                    0
                };
                next = Some(d.pop(self, 32)?);
                self.regs[ESP] = self.regs[ESP].wrapping_add(extra);
            }
            0xc6 | 0xc7 => {
                let (group, operand) = d.modrm(&self.regs)?;
                if group != 0 {
                    return Err(d.unsupported(opcode, Some(group)));
                }
                let bits = if opcode == 0xc6 { 8 } else { word_bits };
                let value = d.immediate(bits)?;
                d.write(self, operand, bits, value)?;
            }
            0xc9 => {
                self.regs[ESP] = self.regs[EBP];
                self.regs[EBP] = d.pop(self, 32)?;
            }
            0xcc => outcome = StepOutcome::Interrupt(3),
            0xcd => outcome = StepOutcome::Interrupt(d.byte()?),
            0xd8..=0xdf => self.extended(|cpu| cpu.execute_x87(&mut d, opcode))?,
            0xe8 | 0xe9 | 0xeb => {
                let displacement = if opcode == 0xeb {
                    d.byte()? as i8 as i32 as u32
                } else {
                    d.dword()?
                };
                if opcode == 0xe8 {
                    let address = d.next;
                    d.push(self, address, 32)?;
                }
                next = Some(d.next.wrapping_add(displacement));
            }
            0xf4 => outcome = StepOutcome::Halted,
            0xf6 | 0xf7 => {
                let (group, operand) = d.modrm(&self.regs)?;
                let bits = if opcode == 0xf6 { 8 } else { word_bits };
                let value = d.read(self, operand, bits)?;
                match group {
                    0 => {
                        let immediate = d.immediate(bits)?;
                        self.alu(4, value, immediate, bits);
                    }
                    2 => d.write(self, operand, bits, !value)?,
                    3 => {
                        let result = self.alu(5, 0, value, bits);
                        d.write(self, operand, bits, result)?;
                    }
                    4..=7 if bits != 32 => self.multiply_divide(group, value, bits, d.start)?,
                    4..=7 => {
                        if group == 4 || group == 5 {
                            let product = if group == 4 {
                                u64::from(self.regs[EAX]) * u64::from(value)
                            } else {
                                ((self.regs[EAX] as i32 as i64) * (value as i32 as i64)) as u64
                            };
                            self.regs[EAX] = product as u32;
                            self.regs[EDX] = (product >> 32) as u32;
                            let overflow = if group == 4 {
                                self.regs[EDX] != 0
                            } else {
                                product as i64 != product as i32 as i64
                            };
                            self.bit(CF | OF, overflow);
                        } else {
                            let dividend =
                                (u64::from(self.regs[EDX]) << 32) | u64::from(self.regs[EAX]);
                            if value == 0 {
                                return Err(CpuError::DivideError { eip: d.start });
                            }
                            let (quotient, remainder) = if group == 6 {
                                let quotient = dividend / u64::from(value);
                                if quotient > u64::from(u32::MAX) {
                                    return Err(CpuError::DivideError { eip: d.start });
                                }
                                (quotient as u32, (dividend % u64::from(value)) as u32)
                            } else {
                                let (Some(quotient), Some(remainder)) = (
                                    (dividend as i64).checked_div(value as i32 as i64),
                                    (dividend as i64).checked_rem(value as i32 as i64),
                                ) else {
                                    return Err(CpuError::DivideError { eip: d.start });
                                };
                                if quotient != quotient as i32 as i64 {
                                    return Err(CpuError::DivideError { eip: d.start });
                                }
                                (quotient as u32, remainder as u32)
                            };
                            self.regs[EAX] = quotient;
                            self.regs[EDX] = remainder;
                        }
                    }
                    _ => return Err(d.unsupported(opcode, Some(group))),
                }
            }
            0xf8 => self.bit(CF, false),
            0xf9 => self.bit(CF, true),
            0xfa => self.bit(IF, false),
            0xfb => self.bit(IF, true),
            0xfc => self.bit(DF, false),
            0xfd => self.bit(DF, true),
            0xfe | 0xff => {
                let (group, operand) = d.modrm(&self.regs)?;
                let bits = if opcode == 0xfe { 8 } else { word_bits };
                if operand16 && matches!(group, 2..=5) {
                    return Err(d.unsupported(0x66, Some(opcode)));
                }
                let value = d.read(self, operand, bits)?;
                match group {
                    0 | 1 => {
                        let cf = self.eflags & CF;
                        let result = self.alu(if group == 0 { 0 } else { 5 }, value, 1, bits);
                        self.eflags = (self.eflags & !CF) | cf;
                        d.write(self, operand, bits, result)?;
                    }
                    2 if bits == 32 => {
                        let address = d.next;
                        d.push(self, address, 32)?;
                        next = Some(value);
                    }
                    4 if bits == 32 => next = Some(value),
                    6 if bits != 8 => d.push(self, value, bits)?,
                    _ => return Err(d.unsupported(opcode, Some(group))),
                }
            }
            0x0f => {
                let second = d.byte()?;
                if is_sse(second) || (is_mmx(second) && !repeat) {
                    // 66 and F2 select SSE2 forms, which the Pentium III lacks.
                    if operand16 {
                        return Err(d.unsupported(0x66, Some(second)));
                    }
                    if is_sse(second) {
                        self.extended(|cpu| cpu.execute_sse(&mut d, second, repeat))?;
                    } else {
                        self.extended(|cpu| cpu.execute_mmx(&mut d, second))?;
                    }
                    self.eip = d.next;
                    return Ok(outcome);
                }
                // F3 is mandatory for the scalar SSE forms above, not a
                // generic modifier of other two-byte instructions.
                if repeat {
                    return Err(d.unsupported(0xf3, Some(second)));
                }
                if operand16 && matches!(second, 0x80..=0x8f | 0xc7) {
                    return Err(d.unsupported(0x66, Some(second)));
                }
                match second {
                    0x80..=0x8f => {
                        let displacement = d.dword()?;
                        if self.condition(second & 15) {
                            next = Some(d.next.wrapping_add(displacement));
                        }
                    }
                    0x90..=0x9f => {
                        let (_, operand) = d.modrm(&self.regs)?;
                        d.write(self, operand, 8, u32::from(self.condition(second & 15)))?;
                    }
                    0xaf => {
                        let (reg, operand) = d.modrm(&self.regs)?;
                        let product =
                            signed(d.read(self, Operand::Reg(reg), word_bits)?, word_bits)
                                * signed(d.read(self, operand, word_bits)?, word_bits);
                        d.write(self, Operand::Reg(reg), word_bits, product as u32)?;
                        self.bit(CF | OF, product != signed(product as u32, word_bits));
                    }
                    // INVD, WBINVD: no caches are modeled. PREFETCHh is a hint.
                    0x08 | 0x09 => {}
                    0x18 => {
                        let (hint, operand) = d.modrm(&self.regs)?;
                        if hint > 3 || matches!(operand, Operand::Reg(_)) {
                            return Err(d.unsupported(opcode, Some(second)));
                        }
                    }
                    0x0b => {
                        return Err(CpuError::Invalid {
                            eip: d.start,
                            reason: "UD2",
                        });
                    }
                    0x31 => {
                        self.regs[EAX] = self.tsc as u32;
                        self.regs[EDX] = (self.tsc >> 32) as u32;
                    }
                    0xa2 => self.cpuid(),
                    0x40..=0x4f => {
                        let (reg, operand) = d.modrm(&self.regs)?;
                        let value = d.read(self, operand, word_bits)?;
                        if self.condition(second & 15) {
                            d.write(self, Operand::Reg(reg), word_bits, value)?;
                        }
                    }
                    0xa3 | 0xab | 0xb3 | 0xbb | 0xba => {
                        let (field, operand) = d.modrm(&self.regs)?;
                        let (operation, offset) = if second == 0xba {
                            if field < 4 {
                                return Err(d.unsupported(opcode, Some(second)));
                            }
                            (field - 4, u32::from(d.byte()?) & (word_bits - 1))
                        } else {
                            (
                                (second >> 3) & 3,
                                d.read(self, Operand::Reg(field), word_bits)?,
                            )
                        };
                        // A register bit offset reaches beyond the addressed
                        // word in memory: it selects a word relative to it.
                        let (operand, bit) = match operand {
                            Operand::Mem(address) if second != 0xba => {
                                let index = signed(offset, word_bits) >> word_bits.trailing_zeros();
                                let step =
                                    (index as i32).wrapping_mul((word_bits / 8) as i32) as u32;
                                (
                                    Operand::Mem(address.wrapping_add(step)),
                                    offset & (word_bits - 1),
                                )
                            }
                            _ => (operand, offset & (word_bits - 1)),
                        };
                        let value = d.read(self, operand, word_bits)?;
                        self.bit(CF, value & (1 << bit) != 0);
                        let result = match operation {
                            0 => value,
                            1 => value | (1 << bit),
                            2 => value & !(1 << bit),
                            _ => value ^ (1 << bit),
                        };
                        if operation != 0 {
                            d.write(self, operand, word_bits, result)?;
                        }
                    }
                    0xbc | 0xbd => {
                        let (reg, operand) = d.modrm(&self.regs)?;
                        let value = d.read(self, operand, word_bits)?;
                        // A zero source leaves the destination unchanged.
                        self.bit(ZF, value == 0);
                        if value != 0 {
                            let index = if second == 0xbc {
                                value.trailing_zeros()
                            } else {
                                31 - value.leading_zeros()
                            };
                            d.write(self, Operand::Reg(reg), word_bits, index)?;
                        }
                    }
                    0xa4 | 0xa5 | 0xac | 0xad => {
                        let (reg, operand) = d.modrm(&self.regs)?;
                        let count = if second & 1 == 0 {
                            u32::from(d.byte()?)
                        } else {
                            self.regs[ECX] & 0xff
                        } & 31;
                        let value = d.read(self, operand, word_bits)?;
                        let fill = d.read(self, Operand::Reg(reg), word_bits)?;
                        if count != 0 {
                            if count > word_bits {
                                return Err(CpuError::Invalid {
                                    eip: d.start,
                                    reason: "16-bit double shift count above 16 is undefined",
                                });
                            }
                            let result =
                                self.double_shift(second < 0xac, value, fill, count, word_bits);
                            d.write(self, operand, word_bits, result)?;
                        }
                    }
                    0xb0 | 0xb1 => {
                        let (reg, operand) = d.modrm(&self.regs)?;
                        let bits = if second == 0xb0 { 8 } else { word_bits };
                        let value = d.read(self, operand, bits)?;
                        let accumulator = d.read(self, Operand::Reg(0), bits)?;
                        self.alu(7, accumulator, value, bits);
                        if accumulator == value {
                            let source = d.read(self, Operand::Reg(reg), bits)?;
                            d.write(self, operand, bits, source)?;
                        } else {
                            // The processor writes the old value back as well.
                            d.write(self, operand, bits, value)?;
                            d.write(self, Operand::Reg(0), bits, value)?;
                        }
                    }
                    0xc0 | 0xc1 => {
                        let (reg, operand) = d.modrm(&self.regs)?;
                        let bits = if second == 0xc0 { 8 } else { word_bits };
                        let value = d.read(self, operand, bits)?;
                        let source = d.read(self, Operand::Reg(reg), bits)?;
                        let sum = self.alu(0, value, source, bits);
                        d.write(self, Operand::Reg(reg), bits, value)?;
                        d.write(self, operand, bits, sum)?;
                    }
                    0xc7 => {
                        let (group, operand) = d.modrm(&self.regs)?;
                        if group != 1 || matches!(operand, Operand::Reg(_)) {
                            return Err(d.unsupported(opcode, Some(second)));
                        }
                        let value = d.read64(operand)?;
                        let expected =
                            (u64::from(self.regs[EDX]) << 32) | u64::from(self.regs[EAX]);
                        if value == expected {
                            let new = (u64::from(self.regs[ECX]) << 32) | u64::from(self.regs[EBX]);
                            d.write64(operand, new)?;
                            self.bit(ZF, true);
                        } else {
                            d.write64(operand, value)?;
                            self.regs[EAX] = value as u32;
                            self.regs[EDX] = (value >> 32) as u32;
                            self.bit(ZF, false);
                        }
                    }
                    0xc8..=0xcf => {
                        if operand16 {
                            return Err(d.unsupported(0x66, Some(second)));
                        }
                        let reg = (second & 7) as usize;
                        self.regs[reg] = self.regs[reg].swap_bytes();
                    }
                    0xb6 | 0xb7 | 0xbe | 0xbf => {
                        let (reg, operand) = d.modrm(&self.regs)?;
                        let value = d.read(self, operand, if second & 1 == 0 { 8 } else { 16 })?;
                        let result = match second {
                            0xbe => value as i8 as i32 as u32,
                            0xbf => value as i16 as i32 as u32,
                            _ => value,
                        };
                        d.write(self, Operand::Reg(reg), word_bits, result)?;
                    }
                    _ => return Err(d.unsupported(opcode, Some(second))),
                }
            }
            _ => return Err(d.unsupported(opcode, None)),
        }
        self.eip = next.unwrap_or(d.next);
        Ok(outcome)
    }
}

/// Two-byte opcodes of the SSE1 set (0F 18 PREFETCH is handled with the
/// integer set; 0F 5A/5B are SSE2).
/// MMX and the Pentium III's SSE integer additions on MMX registers.
fn is_mmx(second: u8) -> bool {
    matches!(
        second,
        0x60..=0x6b
            | 0x6e..=0x77
            | 0x7e
            | 0x7f
            | 0xc4
            | 0xc5
            | 0xd1..=0xd3
            | 0xd5
            | 0xd7..=0xe5
            | 0xe7..=0xef
            | 0xf1..=0xf3
            | 0xf5..=0xfa
            | 0xfc..=0xfe
    )
}

/// PSRL (kind 0), PSRA (1) and PSLL (2) of each lane; counts past the lane
/// width clear it, or fill it with the sign for PSRA.
fn mmx_shift(value: u64, count: u64, bits: u32, kind: u8) -> u64 {
    lanewise(value, 0, bits, |x, _| {
        let n = count.min(u64::from(bits)) as u32;
        match kind {
            0 if n >= bits => 0,
            0 => x >> n,
            1 => (sign_extend(x, bits) >> n.min(bits - 1)) as u64,
            _ if n >= bits => 0,
            _ => x << n,
        }
    })
}

/// Applies `op` to each `bits`-wide lane of two 64-bit values.
fn lanewise(a: u64, b: u64, bits: u32, op: impl Fn(u64, u64) -> u64) -> u64 {
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1 << bits) - 1
    };
    (0..64 / bits).fold(0, |acc, lane| {
        let shift = lane * bits;
        acc | ((op((a >> shift) & mask, (b >> shift) & mask) & mask) << shift)
    })
}

fn sign_extend(value: u64, bits: u32) -> i64 {
    ((value << (64 - bits)) as i64) >> (64 - bits)
}

fn saturate_signed(value: i64, bits: u32) -> u64 {
    let (low, high) = (-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1);
    value.clamp(low, high) as u64
}

fn saturate_unsigned(value: i64, bits: u32) -> u64 {
    value.clamp(0, (1i64 << bits) - 1) as u64
}

fn is_sse(second: u8) -> bool {
    matches!(second, 0x10..=0x17 | 0x28..=0x2f | 0x50..=0x59 | 0x5c..=0x5f | 0xae | 0xc2 | 0xc6)
}

fn mask(bits: u32) -> u32 {
    match bits {
        8 => 0xff,
        16 => 0xffff,
        _ => u32::MAX,
    }
}

/// Sign-extends the low `bits` (8, 16, 32 or 64 for a 32-bit pair) of a value.
fn signed(value: u32, bits: u32) -> i64 {
    match bits {
        8 => i64::from(value as i8),
        16 => i64::from(value as i16),
        _ => i64::from(value as i32),
    }
}

/// The linear address of a memory operand (not a register).
fn linear(d: &Decode, operand: Operand) -> u32 {
    match operand {
        Operand::Mem(offset) => offset.wrapping_add(d.segment_base),
        Operand::Linear(address) => address,
        Operand::Reg(_) => 0,
    }
}

fn fp_is_nan(value: Ext80) -> bool {
    value.sign_exponent & 0x7fff == 0x7fff && value.significand & 0x7fff_ffff_ffff_ffff != 0
}
