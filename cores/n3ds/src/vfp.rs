//! Scalar VFPv2 subset. D0-D15 alias S0-S31 in pairs. A saved register
//! always contains its raw bits, including the payload of a loaded NaN.

use crate::memory::Memory;
use nds::cpu::{Bus, C, Cpu, N, V, Z};
use savestate::state;

#[derive(Default)]
pub struct Vfp {
    regs: [u32; 32],
    fpscr: u32,
}
state!(Vfp { regs, fpscr });

impl Vfp {
    fn number(&self, i: usize, double: bool) -> f64 {
        if double {
            f64::from_bits(self.regs[i] as u64 | (self.regs[i + 1] as u64) << 32)
        } else {
            f32::from_bits(self.regs[i]) as f64
        }
    }

    fn set(&mut self, i: usize, double: bool, v: f64) {
        // Canonicalize arithmetic NaNs for deterministic native/wasm results.
        if double {
            let bits = if v.is_nan() {
                0x7ff8_0000_0000_0000
            } else {
                v.to_bits()
            };
            self.regs[i] = bits as u32;
            self.regs[i + 1] = (bits >> 32) as u32;
        } else {
            self.regs[i] = if v.is_nan() {
                0x7fc0_0000
            } else {
                (v as f32).to_bits()
            };
        }
    }

    pub fn execute(&mut self, cpu: &mut Cpu, mem: &mut Memory, op: u32) -> bool {
        let load = op & (1 << 20) != 0;
        let double = op & 0x100 != 0;
        let rn = (op >> 16 & 15) as usize;
        let rd = (op >> 12 & 15) as usize;
        let rm = (op & 15) as usize;
        let extra = |bit: u32| (op >> bit & 1) as usize;
        let sn = rn * 2 + extra(7);
        let sd = rd * 2 + extra(22);
        let sm = rm * 2 + extra(5);
        let (n, d, m) = if double {
            (rn * 2, rd * 2, rm * 2)
        } else {
            (sn, sd, sm)
        };

        if op & 0x0fe0_00d0 == 0x0c40_0010 {
            // VMOV between a pair of ARM registers and one D or two S.
            if m >= 31 || rn == 15 || rd == 15 || (double && extra(5) != 0) {
                return false;
            }
            if load {
                cpu.r[rd] = self.regs[m];
                cpu.r[rn] = self.regs[m + 1];
            } else {
                self.regs[m] = cpu.r[rd];
                self.regs[m + 1] = cpu.r[rn];
            }
            return true;
        }

        if op & 0x0e00_0000 == 0x0c00_0000 {
            // VLDR/VSTR use a signed offset, VLDM/VSTM a count of words.
            let up = op & (1 << 23) != 0;
            let pre = op & (1 << 24) != 0;
            let writeback = op & (1 << 21) != 0;
            let single = pre && !writeback;
            let offset = (op & 255) * 4;
            let base = if rn == 15 { cpu.r[15] + 8 } else { cpu.r[rn] };
            let end = if up {
                base.wrapping_add(offset)
            } else {
                base.wrapping_sub(offset)
            };
            let start = if pre { end } else { base };
            let count = if single {
                1 + usize::from(double)
            } else {
                op as usize & 255
            };
            if count == 0
                || d + count > 32
                || (double && (count & 1 != 0 || extra(22) != 0))
                || (!single && (up == pre || rn == 15))
            {
                return false;
            }
            for i in 0..count {
                let addr = start.wrapping_add(4 * i as u32);
                if load {
                    self.regs[d + i] = mem.word(addr);
                } else {
                    mem.write32(addr, self.regs[d + i]);
                }
            }
            if writeback {
                cpu.r[rn] = end;
            }
            return true;
        }

        if op & 0x10 != 0 {
            return match op & 0x0fef_0fff {
                0x0ee1_0a10 => {
                    // VMRS APSR_nzcv, FPSCR transfers comparison flags.
                    if load && rd == 15 {
                        cpu.cpsr = (cpu.cpsr & 0x0fff_ffff) | (self.fpscr & 0xf000_0000);
                    } else if load {
                        cpu.r[rd] = self.fpscr;
                    } else {
                        self.fpscr = cpu.r[rd];
                    }
                    true
                }
                _ if op & 0x0fe0_0f7f == 0x0e00_0a10 && rd != 15 => {
                    if load {
                        cpu.r[rd] = self.regs[sn];
                    } else {
                        self.regs[sn] = cpu.r[rd];
                    }
                    true
                }
                _ => false,
            };
        }

        let op1 = op >> 20 & 11;
        let neg = op & 0x40 != 0;
        let a = self.number(n, double);
        let b = self.number(m, double);
        let dst = self.number(d, double);
        let result = match op1 {
            0..=2 => {
                let prod = if double {
                    a * b
                } else {
                    ((a as f32) * (b as f32)) as f64
                };
                let delta = if neg { -prod } else { prod };
                match op1 {
                    0 => dst + delta,
                    1 => -(dst + delta),
                    _ => delta,
                }
            }
            3 if neg => a - b,
            3 => a + b,
            8 if !neg => a / b,
            11 if neg => match (rn, extra(7)) {
                (0, _) | (1, 0) => {
                    // VMOV, VABS and VNEG preserve all non-sign bits.
                    self.regs[d] = self.regs[m];
                    if double {
                        self.regs[d + 1] = self.regs[m + 1];
                    }
                    let sign = &mut self.regs[d + usize::from(double)];
                    if rn == 1 {
                        *sign ^= 1 << 31;
                    } else if extra(7) != 0 {
                        *sign &= !(1 << 31);
                    }
                    return true;
                }
                (1, 1) => b.sqrt(),
                (4 | 5, _) => {
                    let right = if rn == 5 { 0.0 } else { b };
                    let flags = if dst < right {
                        N
                    } else if dst == right {
                        Z | C
                    } else if dst > right {
                        C
                    } else {
                        C | V
                    };
                    self.fpscr = self.fpscr & 0x0fff_ffff | flags;
                    return true;
                }
                (7, 1) => {
                    let target = if double { sd } else { rd * 2 };
                    self.set(target, !double, b);
                    return true;
                }
                (8, 0) => self.regs[sm] as f64,
                (8, 1) => self.regs[sm] as i32 as f64,
                (12 | 13, round) => {
                    let x = if round == 1 {
                        b.trunc()
                    } else {
                        b.round_ties_even()
                    };
                    self.regs[sd] = if rn == 13 { x as i32 as u32 } else { x as u32 };
                    return true;
                }
                _ => return false,
            },
            _ => return false,
        };
        self.set(d, double, result);
        true
    }
}
