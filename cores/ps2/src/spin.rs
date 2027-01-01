//! Fast-forward fixed points in short EE polling loops. The scheduler has
//! ruled out device events, DMA and other writers for the current interval.
//! Recheck the live code and operands on every entry, including after an IRQ.
use crate::{Cpu, Memory, memory};

/// Return complete iterations only. The caller charges COP0 and device time.
/// A successful iteration leaves all registers and the branch pipeline as
/// they were. A partial iteration runs through the normal interpreter.
pub(crate) fn skip(cpu: &Cpu, mem: &Memory, remaining: u64) -> u64 {
    let start = cpu.pc;
    if cpu.in_delay_slot()
        || cpu.system_mode()
        || start & 3 != 0
        || cpu.next_pc != start.wrapping_add(4)
        || cpu.r[0] != 0
    {
        return 0;
    }
    let mut values = [0u64; 32];
    let mut changed = 0u32;
    let mut delay = false;
    for offset in 0..12u32 {
        let pc = start.wrapping_add(offset * 4);
        let Some(word) = mem.ram_word(pc) else {
            return 0;
        };
        let op = word >> 26;
        let rs = (word >> 21 & 31) as usize;
        let rt = (word >> 16 & 31) as usize;
        let reg = |i: usize| {
            if changed & (1 << i) != 0 {
                values[i]
            } else {
                cpu.r[i] as u64
            }
        };
        let imm = word as u16;
        let a = reg(rs);
        let value = match op {
            0 if word == 0 => 0,
            4 | 5 if !delay && i32::from(imm as i16) == -(offset as i32 + 1) => {
                if (a == reg(rt)) != (op == 4) {
                    return 0;
                }
                delay = true;
                continue;
            }
            9 => (a as i32).wrapping_add(imm as i16 as i32) as i64 as u64,
            12 => a & u64::from(imm),
            13 => a | u64::from(imm),
            15 if rs == 0 => ((imm as i32) << 16) as i64 as u64,
            35 => {
                let address = (a as u32).wrapping_add_signed(imm as i16 as i32);
                if address & 3 != 0 {
                    return 0;
                }
                let data = if address == 0x1000_f000 {
                    // INTC_STAT reads have no acknowledgement side effect.
                    mem.hardware.intc_stat
                } else if let Some(at) = memory::ram_offset(address, 4) {
                    // A cached read can fill a line or see dirty data.
                    if cpu.cop0.r[16] & (1 << 16) != 0
                        && address & 0x7fff_ffff < memory::RAM_SIZE as u32
                    {
                        return 0;
                    }
                    mem.ram_word(at as u32).unwrap()
                } else {
                    return 0;
                };
                data as i32 as i64 as u64
            }
            _ => return 0,
        };
        if rt != 0 {
            values[rt] = value;
            changed |= 1 << rt;
        }
        if delay {
            while changed != 0 {
                let index = changed.trailing_zeros() as usize;
                if values[index] != cpu.r[index] as u64 {
                    return 0;
                }
                changed &= changed - 1;
            }
            let period = u64::from(offset + 1);
            return remaining - remaining % period;
        }
    }
    0
}
