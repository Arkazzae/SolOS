//! ARM instructions shared by the ARM7TDMI and ARM946E-S.

use super::{Bus, C, Exec, T, multiply_cycles, shift_by_immediate, shift_by_register};

impl<B: Bus> Exec<'_, B> {
    pub(super) fn execute_arm(&mut self, op: u32) {
        if op & 0x0ff0_00f0 == 0x0120_0070 {
            // No attached debugger: surface BKPT to the host as a trap.
            return self.undefined();
        }
        // ARMv5TE's miscellaneous instructions occupy holes in the ARMv4
        // data-processing encoding and must be decoded before it.
        if op & 0x0fff_fff0 == 0x012f_ff30 {
            if !self.cpu.arm9 {
                return self.undefined();
            }
            let target = self.cpu.r[op as usize & 15];
            self.cpu.r[14] = self.address.wrapping_add(4);
            self.cpu.set_flag(T, target & 1 != 0);
            return self.jump(target);
        }
        if op & 0x0fff_0ff0 == 0x016f_0f10 {
            if !self.cpu.arm9 {
                return self.undefined();
            }
            self.cpu.r[(op >> 12 & 15) as usize] = self.cpu.r[op as usize & 15].leading_zeros();
            return;
        }
        if op & 0x0f90_0ff0 == 0x0100_0050 {
            if !self.cpu.arm9 {
                return self.undefined();
            }
            return self.arm_saturating(op);
        }
        if op & 0x0f90_0090 == 0x0100_0080 {
            if !self.cpu.arm9 {
                return self.undefined();
            }
            return self.arm_dsp_multiply(op);
        }
        match op >> 25 & 7 {
            0 if op & 0x0fff_fff0 == 0x012f_ff10 => self.arm_bx(op),
            0 if op & 0x90 == 0x90 => match (op >> 5 & 3, op >> 23 & 3) {
                (0, 0) if op & 1 << 22 == 0 => self.arm_multiply(op),
                (0, 1) => self.arm_multiply_long(op),
                (0, 2) if op & 0x0030_0f00 == 0 => self.arm_swap(op),
                (0, _) => self.undefined(),
                _ => self.arm_halfword_transfer(op),
            },
            0 | 1 if op >> 23 & 3 == 2 && op & 1 << 20 == 0 => match (op >> 21 & 1, op >> 25 & 1) {
                (0, 0) if op & 0xfff == 0 => self.arm_mrs(op),
                (1, _) => self.arm_msr(op),
                _ => self.undefined(),
            },
            0 | 1 => self.arm_data_processing(op),
            3 if op & 0x10 != 0 => self.undefined(),
            2 | 3 => self.arm_single_transfer(op),
            4 => self.arm_block_transfer(op),
            5 => self.arm_branch(op),
            7 if op & 0x0100_0010 == 0x10 => self.arm_coprocessor(op),
            7 if op & 1 << 24 != 0 => self.swi(op >> 16 & 0xff),
            _ => self.undefined(),
        }
    }

    fn arm_bx(&mut self, op: u32) {
        let target = self.cpu.r[op as usize & 15];
        self.cpu.set_flag(T, target & 1 != 0);
        self.jump(target);
    }

    fn arm_branch(&mut self, op: u32) {
        let offset = ((op << 8) as i32 >> 6) as u32;
        let pc = self.cpu.r[15];
        if op & 1 << 24 != 0 {
            self.cpu.r[14] = pc.wrapping_sub(4);
            return self.jump(pc.wrapping_add(offset));
        }
        self.jump(pc.wrapping_add(offset));
        if offset as i32 <= -8 {
            self.loop_branch();
        }
    }

    fn arm_data_processing(&mut self, op: u32) {
        let flags = op & 1 << 20 != 0;
        let (rn, rd) = ((op >> 16 & 15) as usize, (op >> 12 & 15) as usize);
        let carry = self.cpu.flag(C);
        let mut a = self.cpu.r[rn];
        let (b, shifter_carry) = if op & 1 << 25 != 0 {
            let rotate = op >> 7 & 0x1e;
            let value = (op & 0xff).rotate_right(rotate);
            (value, if rotate == 0 { carry } else { value >> 31 != 0 })
        } else if op & 0x10 == 0 {
            shift_by_immediate(
                op >> 5 & 3,
                op >> 7 & 31,
                self.cpu.r[op as usize & 15],
                carry,
            )
        } else {
            // Shifting by a register takes a cycle more, by which r15 has
            // moved on another word.
            self.idle(1);
            let amount = self.cpu.r[(op >> 8 & 15) as usize] & 0xff;
            let rm = op as usize & 15;
            let value = if rm == 15 {
                self.cpu.r[15].wrapping_add(4)
            } else {
                self.cpu.r[rm]
            };
            if rn == 15 {
                a = a.wrapping_add(4);
            }
            shift_by_register(op >> 5 & 3, amount, value, carry)
        };
        // Flags are set when asked, except when the result goes to r15:
        // then the CPSR comes back from the SPSR.
        let set = flags && rd != 15;
        let logical = |gba: &mut Exec<'_, B>, result: u32| {
            if set {
                gba.cpu.set_nz(result);
                gba.cpu.set_flag(C, shifter_carry);
            }
            result
        };
        let result = match op >> 21 & 15 {
            0x0 => logical(self, a & b),
            0x1 => logical(self, a ^ b),
            0x2 => self.cpu.sub(a, b, true, set),
            0x3 => self.cpu.sub(b, a, true, set),
            0x4 => self.cpu.add(a, b, false, set),
            0x5 => self.cpu.add(a, b, carry, set),
            0x6 => self.cpu.sub(a, b, carry, set),
            0x7 => self.cpu.sub(b, a, carry, set),
            0x8 => {
                logical(self, a & b);
                return self.restore_on_r15(flags, rd);
            }
            0x9 => {
                logical(self, a ^ b);
                return self.restore_on_r15(flags, rd);
            }
            0xa => {
                self.cpu.sub(a, b, true, set);
                return self.restore_on_r15(flags, rd);
            }
            0xb => {
                self.cpu.add(a, b, false, set);
                return self.restore_on_r15(flags, rd);
            }
            0xc => logical(self, a | b),
            0xd => logical(self, b),
            0xe => logical(self, a & !b),
            _ => logical(self, !b),
        };
        if rd == 15 {
            if flags {
                self.cpu.set_cpsr(self.cpu.spsr());
            }
            self.jump(result);
        } else {
            self.cpu.r[rd] = result;
        }
    }

    /// A comparison with S and r15 as its destination puts the SPSR back
    /// in the CPSR (an old way to return from an exception).
    fn restore_on_r15(&mut self, flags: bool, rd: usize) {
        if flags && rd == 15 {
            self.cpu.set_cpsr(self.cpu.spsr());
        }
    }

    fn arm_mrs(&mut self, op: u32) {
        self.cpu.psr_op(op);
    }

    fn arm_msr(&mut self, op: u32) {
        self.cpu.psr_op(op);
    }

    fn arm_multiply(&mut self, op: u32) {
        let (rd, rn) = ((op >> 16 & 15) as usize, (op >> 12 & 15) as usize);
        let (rs, rm) = (
            self.cpu.r[(op >> 8 & 15) as usize],
            self.cpu.r[op as usize & 15],
        );
        let mut result = rm.wrapping_mul(rs);
        let mut cycles = multiply_cycles(rs, true);
        if op & 1 << 21 != 0 {
            result = result.wrapping_add(self.cpu.r[rn]);
            cycles += 1;
        }
        self.idle(cycles);
        if op & 1 << 20 != 0 {
            self.cpu.set_nz(result);
        }
        self.set_reg(rd, result);
    }

    fn arm_multiply_long(&mut self, op: u32) {
        let (hi, lo) = ((op >> 16 & 15) as usize, (op >> 12 & 15) as usize);
        let (rs, rm) = (
            self.cpu.r[(op >> 8 & 15) as usize],
            self.cpu.r[op as usize & 15],
        );
        let signed = op & 1 << 22 != 0;
        let mut result = if signed {
            (i64::from(rm as i32) * i64::from(rs as i32)) as u64
        } else {
            u64::from(rm) * u64::from(rs)
        };
        let mut cycles = multiply_cycles(rs, signed) + 1;
        if op & 1 << 21 != 0 {
            result =
                result.wrapping_add(u64::from(self.cpu.r[hi]) << 32 | u64::from(self.cpu.r[lo]));
            cycles += 1;
        }
        self.idle(cycles);
        if op & 1 << 20 != 0 {
            self.cpu.set_flag(super::N, result >> 63 != 0);
            self.cpu.set_flag(super::Z, result == 0);
        }
        self.set_reg(lo, result as u32);
        self.set_reg(hi, (result >> 32) as u32);
    }

    /// LDR, STR, LDRB and STRB: an offset from the opcode or a shifted
    /// register, added or taken off before or after the access.
    fn arm_single_transfer(&mut self, op: u32) {
        let (rn, rd) = ((op >> 16 & 15) as usize, (op >> 12 & 15) as usize);
        let offset = if op & 1 << 25 == 0 {
            op & 0xfff
        } else {
            shift_by_immediate(
                op >> 5 & 3,
                op >> 7 & 31,
                self.cpu.r[op as usize & 15],
                self.cpu.flag(C),
            )
            .0
        };
        let (pre, up, byte, load) = (
            op & 1 << 24 != 0,
            op & 1 << 23 != 0,
            op & 1 << 22 != 0,
            op & 1 << 20 != 0,
        );
        let base = self.cpu.r[rn];
        let moved = if up {
            base.wrapping_add(offset)
        } else {
            base.wrapping_sub(offset)
        };
        let addr = if pre { moved } else { base };
        // Post-indexing always writes the base back.
        let writeback = !pre || op & 1 << 21 != 0;
        if load {
            let value = if byte {
                u32::from(self.read8(addr, false))
            } else {
                self.read32_rotated(addr, false)
            };
            if writeback {
                self.cpu.r[rn] = moved;
            }
            self.idle(1);
            self.load_reg(rd, value);
        } else {
            // r15 is stored 12 ahead.
            let value = if rd == 15 {
                self.cpu.r[15].wrapping_add(4)
            } else {
                self.cpu.r[rd]
            };
            if byte {
                self.write8(addr, value as u8, false);
            } else {
                self.write32(addr, value, false);
            }
            self.cpu.seq = false;
            if writeback {
                self.set_reg(rn, moved);
            }
        }
    }

    /// LDRH, STRH, LDRSB and LDRSH.
    fn arm_halfword_transfer(&mut self, op: u32) {
        let (rn, rd) = ((op >> 16 & 15) as usize, (op >> 12 & 15) as usize);
        let offset = if op & 1 << 22 != 0 {
            op >> 4 & 0xf0 | op & 0xf
        } else {
            self.cpu.r[op as usize & 15]
        };
        let (pre, up, load) = (op & 1 << 24 != 0, op & 1 << 23 != 0, op & 1 << 20 != 0);
        let base = self.cpu.r[rn];
        let moved = if up {
            base.wrapping_add(offset)
        } else {
            base.wrapping_sub(offset)
        };
        let addr = if pre { moved } else { base };
        let writeback = !pre || op & 1 << 21 != 0;
        if load {
            let value = match op >> 5 & 3 {
                1 => self.read16_rotated(addr, false),
                2 => self.read8(addr, false) as i8 as u32,
                _ => self.read16_signed(addr, false),
            };
            if writeback {
                self.cpu.r[rn] = moved;
            }
            self.idle(1);
            self.load_reg(rd, value);
        } else {
            let kind = op >> 5 & 3;
            if kind == 1 {
                let value = if rd == 15 {
                    self.cpu.r[15].wrapping_add(4)
                } else {
                    self.cpu.r[rd]
                };
                self.write16(addr, value as u16, false);
            } else if self.cpu.arm9 && rd & 1 == 0 && rd < 14 {
                if kind == 2 {
                    // LDRD uses L=0 with S=1, H=0.
                    let lo = self.read32(addr, false);
                    let hi = self.read32(addr.wrapping_add(4), true);
                    self.cpu.r[rd] = lo;
                    self.cpu.r[rd + 1] = hi;
                    self.idle(1);
                } else {
                    self.write32(addr, self.cpu.r[rd], false);
                    self.write32(addr.wrapping_add(4), self.cpu.r[rd + 1], true);
                }
            } else {
                return self.undefined();
            }
            self.cpu.seq = false;
            if writeback {
                self.set_reg(rn, moved);
            }
        }
    }

    /// SWP and SWPB: a load and a store in one, holding the bus.
    fn arm_swap(&mut self, op: u32) {
        let addr = self.cpu.r[(op >> 16 & 15) as usize];
        let (rd, rm) = ((op >> 12 & 15) as usize, self.cpu.r[op as usize & 15]);
        let value = if op & 1 << 22 != 0 {
            let value = self.read8(addr, false);
            self.write8(addr, rm as u8, false);
            u32::from(value)
        } else {
            let value = self.read32_rotated(addr, false);
            self.write32(addr, rm, false);
            value
        };
        self.idle(1);
        self.set_reg(rd, value);
    }

    /// LDM and STM: the listed registers, lowest at the lowest address. An
    /// empty list moves r15 alone, and the base by 64 bytes.
    fn arm_block_transfer(&mut self, op: u32) {
        let rn = (op >> 16 & 15) as usize;
        let list = op & 0xffff;
        let (pre, up, user, writeback, load) = (
            op & 1 << 24 != 0,
            op & 1 << 23 != 0,
            op & 1 << 22 != 0,
            op & 1 << 21 != 0,
            op & 1 << 20 != 0,
        );
        let (list, bytes) = if list == 0 {
            (1 << 15, 64)
        } else {
            (list, 4 * list.count_ones())
        };
        let base = self.cpu.r[rn];
        let end = if up {
            base.wrapping_add(bytes)
        } else {
            base.wrapping_sub(bytes)
        };
        // Lowest address first, whichever way the base moves.
        let addr = match (pre, up) {
            (false, true) => base,
            (true, true) => base.wrapping_add(4),
            (false, false) => end.wrapping_add(4),
            (true, false) => end,
        };
        // With ^, user mode's registers, unless it is LDM of r15 (which
        // puts the SPSR back instead).
        let user_bank = user && !(load && list & 1 << 15 != 0);
        let mut buffer = [0; 16];
        let count = list.count_ones();
        let words = &mut buffer[..count as usize];
        self.cycles += count;
        let mut registers = list;
        if load {
            if writeback {
                self.cpu.r[rn] = end;
            }
            self.bus.read_words(addr & !3, words);
            for &value in words.iter() {
                let n = registers.trailing_zeros() as usize;
                registers &= registers - 1;
                if n == 15 {
                    if user {
                        self.cpu.set_cpsr(self.cpu.spsr());
                    } else if self.cpu.arm9 {
                        self.cpu.set_flag(T, value & 1 != 0);
                    }
                    self.idle(1);
                    self.jump(value);
                    return;
                } else if user_bank {
                    self.cpu.set_user_reg(n, value);
                } else {
                    self.cpu.r[n] = value;
                }
            }
            self.idle(1);
        } else {
            // The base goes back after the first store: a base listed first
            // is stored as it was, one listed later as written back.
            for (i, word) in words.iter_mut().enumerate() {
                let n = registers.trailing_zeros() as usize;
                registers &= registers - 1;
                *word = match n {
                    15 => self.cpu.r[15].wrapping_add(4),
                    _ if user_bank => self.cpu.user_reg(n),
                    _ => self.cpu.r[n],
                };
                if i == 0 && writeback {
                    self.cpu.r[rn] = end;
                }
            }
            self.bus.write_words(addr & !3, words);
            self.cpu.seq = false;
        }
    }

    fn arm_saturating(&mut self, op: u32) {
        let a = i64::from(self.cpu.r[op as usize & 15] as i32);
        let mut b = i64::from(self.cpu.r[(op >> 16 & 15) as usize] as i32);
        let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
        if op & 1 << 22 != 0 {
            let doubled = b * 2;
            b = clamp(doubled);
            if b != doubled {
                self.cpu.cpsr |= super::Q;
            }
        }
        let value = if op & 1 << 21 != 0 { a - b } else { a + b };
        let result = clamp(value);
        if result != value {
            self.cpu.cpsr |= super::Q;
        }
        self.cpu.r[(op >> 12 & 15) as usize] = result as u32;
    }

    fn arm_dsp_multiply(&mut self, op: u32) {
        let rm = self.cpu.r[op as usize & 15];
        let rs = self.cpu.r[(op >> 8 & 15) as usize];
        let half = |v: u32, top: bool| i64::from((v >> if top { 16 } else { 0 }) as i16);
        let x = op & 1 << 5 != 0;
        let y = op & 1 << 6 != 0;
        let rd = (op >> 16 & 15) as usize;
        let rn = (op >> 12 & 15) as usize;
        let kind = op >> 21 & 3;
        let product = if kind == 1 {
            (i64::from(rm as i32) * half(rs, y)) >> 16
        } else {
            half(rm, x) * half(rs, y)
        };
        match kind {
            0 => {
                let sum = product + i64::from(self.cpu.r[rn] as i32);
                self.cpu.r[rd] = sum as u32;
                if sum != i64::from(sum as i32) {
                    self.cpu.cpsr |= super::Q;
                }
            }
            1 => {
                let sum = if x {
                    product
                } else {
                    product + i64::from(self.cpu.r[rn] as i32)
                };
                self.cpu.r[rd] = sum as u32;
                if !x && sum != i64::from(sum as i32) {
                    self.cpu.cpsr |= super::Q;
                }
            }
            2 => {
                let accumulator = (u64::from(self.cpu.r[rd]) << 32) | u64::from(self.cpu.r[rn]);
                let sum = accumulator.wrapping_add(product as u64);
                self.cpu.r[rn] = sum as u32;
                self.cpu.r[rd] = (sum >> 32) as u32;
            }
            _ => self.cpu.r[rd] = product as u32,
        }
        self.idle(1);
    }

    fn arm_coprocessor(&mut self, op: u32) {
        if !self.cpu.arm9 || op >> 8 & 15 != 15 {
            return self.undefined();
        }
        let (crn, crm, opc2) = (
            (op >> 16 & 15) as usize,
            (op & 15) as usize,
            (op >> 5 & 7) as usize,
        );
        let rd = (op >> 12 & 15) as usize;
        if op >> 21 & 7 != 0 {
            return self.undefined();
        }
        if op & 1 << 20 != 0 {
            let value = match (crn, crm, opc2) {
                (0, 0, 0) => 0x4105_9461, // ARM946E-S identification.
                (0, 0, 1) => 0x0f0d_2112, // 4 KiB D-cache, 8 KiB I-cache.
                (0, 0, 2) => 0x0014_0180, // 16 KiB DTCM, 32 KiB ITCM.
                (1, 0, 0) => self.cpu.cp15_control,
                (9, 1, 0) => self.cpu.dtcm_control,
                (9, 1, 1) => self.cpu.itcm_control,
                (6, 0..=7, 0) => self.cpu.cp15_regions[crm],
                _ => self.cpu.cp15[crn * 8 + opc2],
            };
            if rd == 15 {
                self.cpu.cpsr = self.cpu.cpsr & 0x0fff_ffff | value & 0xf000_0000;
            } else {
                self.cpu.r[rd] = value;
            }
        } else {
            let value = self.cpu.r[rd];
            self.cpu.cp15_writes = self.cpu.cp15_writes.wrapping_add(1);
            match (crn, crm, opc2) {
                (1, 0, 0) => self.cpu.cp15_control = value,
                (9, 1, 0) => self.cpu.dtcm_control = value,
                (9, 1, 1) => self.cpu.itcm_control = value,
                (6, 0..=7, 0) => self.cpu.cp15_regions[crm] = value,
                (7, 0, 4) | (7, 8, 2) => self.cpu.halted = true,
                // Cache and write-buffer maintenance is a no-op with an
                // interpreter that accesses coherent memory directly.
                (7, _, _) | (8, _, _) => {}
                _ => self.cpu.cp15[crn * 8 + opc2] = value,
            }
        }
    }
}
