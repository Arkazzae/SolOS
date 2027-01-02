//! ARM11 user mode. Common ARM and Thumb opcodes run in the public interpreter
//! shared with the DS. Decode ARMv6K instructions before falling back to it.
//! In particular an ARM SVC has its number in the low byte on Horizon.

use crate::loader::ENTRY;
use crate::memory::{Memory, STACK, TLS};
use crate::vfp::Vfp;
use nds::cpu::{Bus, Core, Cpu, Q, Trap, USER};
use savestate::state;

pub struct Arm11 {
    pub core: Cpu,
    vfp: Vfp,
    exclusive: Option<(u32, u32)>,
}
state!(Arm11 {
    core,
    vfp,
    exclusive
});

impl Arm11 {
    pub fn new() -> Self {
        let mut core = Cpu::new(Core::Arm9, ENTRY, STACK);
        core.set_cpsr(USER);
        Self {
            core,
            vfp: Vfp::default(),
            exclusive: None,
        }
    }

    pub fn valid(&self) -> bool {
        self.core.core() == Core::Arm9 && self.core.mode() == USER && !self.core.halted
    }

    pub fn step(&mut self, mem: &mut Memory) -> Result<Option<u8>, String> {
        let pc = self.core.r[15];
        if !(ENTRY..mem.program.code_end).contains(&pc) {
            return Err(format!("ARM11 fetch outside code at {pc:#010x}"));
        }
        let thumb = self.core.thumb();
        let op = if thumb {
            mem.read16(pc) as u32
        } else {
            mem.word(pc)
        };
        let next = pc + if thumb { 2 } else { 4 };
        if thumb {
            if op & 0xff00 == 0xb200 || op & 0xff00 == 0xba00 {
                let v = self.core.r[(op >> 3 & 7) as usize];
                self.core.r[(op & 7) as usize] = match (op >> 8, op >> 6 & 3) {
                    (0xb2, 0) => v as i16 as u32,
                    (0xb2, 1) => v as i8 as u32,
                    (0xb2, 2) => v & 0xffff,
                    (0xb2, 3) => v & 255,
                    (0xba, 0) => v.swap_bytes(),
                    (0xba, 1) => v.swap_bytes().rotate_left(16),
                    (0xba, 3) => (v as u16).swap_bytes() as i16 as u32,
                    _ => return Err(format!("undefined Thumb opcode {op:#06x} at {pc:#010x}")),
                };
                self.core.r[15] = next;
                return Ok(None);
            }
        } else if op == 0xf57f_f01f {
            self.exclusive = None;
            self.core.r[15] = next;
            return Ok(None);
        } else if op >> 28 != 15 && self.core.condition(op >> 28) {
            let ins = op & 0x0fff_ffff;
            if ins >> 24 == 15 {
                self.core.r[15] = next;
                self.exclusive = None;
                return Ok(Some(op as u8));
            }
            if ins & 0x0c00_0e00 == 0x0c00_0a00 {
                if !self.vfp.execute(&mut self.core, mem, ins) {
                    return Err(format!("unsupported VFP opcode {op:#010x} at {pc:#010x}"));
                }
                self.core.r[15] = next;
                return Ok(None);
            }
            if self.v6(mem, ins)? {
                self.core.r[15] = next;
                return Ok(None);
            }
        }

        match self.core.run_opcode(mem, pc, op, thumb).trap {
            None => Ok(None),
            Some(Trap::Swi(n)) => {
                self.exclusive = None;
                Ok(Some(n))
            }
            Some(Trap::Undefined { .. }) => {
                Err(format!("unsupported ARM11 opcode {op:#010x} at {pc:#010x}"))
            }
        }
    }

    fn v6(&mut self, mem: &mut Memory, op: u32) -> Result<bool, String> {
        let r = &mut self.core.r;
        let rn = (op >> 16 & 15) as usize;
        let rd = (op >> 12 & 15) as usize;
        let m = r[(op & 15) as usize];
        let value = match op & 0x0fff_0ff0 {
            0x06bf_0f30 => m.swap_bytes(),                        // REV
            0x06bf_0fb0 => m.swap_bytes().rotate_left(16),        // REV16
            0x06ff_0fb0 => (m as u16).swap_bytes() as i16 as u32, // REVSH
            _ if op & 0x0f80_03f0 == 0x0680_0070 => {
                let x = m.rotate_right((op >> 10 & 3) * 8);
                let base = if rn == 15 { 0 } else { r[rn] };
                let pair = |signed: bool| {
                    let extend = |v: u32| {
                        if signed {
                            v as i8 as u16
                        } else {
                            v as u8 as u16
                        }
                    };
                    let lo = (base as u16).wrapping_add(extend(x));
                    let hi = ((base >> 16) as u16).wrapping_add(extend(x >> 16));
                    lo as u32 | ((hi as u32) << 16)
                };
                match op >> 20 & 7 {
                    0 => pair(true),
                    2 => base.wrapping_add(x as i8 as u32),
                    3 => base.wrapping_add(x as i16 as u32),
                    4 => pair(false),
                    6 => base.wrapping_add(x as u8 as u32),
                    7 => base.wrapping_add(x as u16 as u32),
                    _ => return Ok(false),
                }
            }
            _ if op & 0x0fa0_0030 == 0x06a0_0010 => {
                // SSAT / USAT apply an optional shift before clipping.
                let amount = op >> 7 & 31;
                let x = if op & 0x40 == 0 {
                    (m << amount) as i32
                } else {
                    (m as i32) >> if amount == 0 { 31 } else { amount }
                };
                let limit = 1i64 << (op >> 16 & 31);
                let min = if op & (1 << 22) == 0 { -limit } else { 0 };
                let y = i64::from(x).clamp(min, limit - 1);
                if y != i64::from(x) {
                    self.core.cpsr |= Q;
                }
                y as u32
            }
            _ if op & 0x0ff0_0030 == 0x0680_0010 => {
                let amount = op >> 7 & 31;
                if op & 0x40 == 0 {
                    (r[rn] & 0xffff) | ((m << amount) & 0xffff_0000)
                } else {
                    let lo = (m as i32) >> if amount == 0 { 31 } else { amount };
                    (r[rn] & 0xffff_0000) | (lo as u32 & 0xffff)
                }
            }
            _ if op & 0x0f90_0fff == 0x0190_0f9f => {
                // LDREX / LDREXD / LDREXB / LDREXH. The reservation includes
                // the width. Service calls and CLREX clear the monitor.
                let a = r[rn];
                let kind = op >> 21 & 3;
                self.exclusive = Some((a, kind));
                match kind {
                    0 => mem.word(a),
                    1 if rd < 14 && rd & 1 == 0 => {
                        r[rd + 1] = mem.word(a.wrapping_add(4));
                        mem.word(a)
                    }
                    2 => mem.byte(a) as u32,
                    3 => mem.read16(a) as u32,
                    _ => return Err("invalid LDREXD register pair".into()),
                }
            }
            _ if op & 0x0f90_0ff0 == 0x0180_0f90 => {
                let a = r[rn];
                let kind = op >> 21 & 3;
                if self.exclusive.take() == Some((a, kind)) {
                    match kind {
                        0 => mem.write32(a, m),
                        1 if (op & 15) < 14 && op & 1 == 0 => {
                            mem.write32(a, m);
                            mem.write32(a.wrapping_add(4), r[(op as usize & 15) + 1]);
                        }
                        2 => mem.write8(a, m as u8),
                        3 => mem.write16(a, m as u16),
                        _ => return Err("invalid STREXD register pair".into()),
                    }
                    0
                } else {
                    1
                }
            }
            _ if op & 0x0f00_0f10 == 0x0e00_0f10 => {
                match op & !0xf000 {
                    0x0e1d_0f70 => TLS, // MRC p15,0,Rd,c13,c0,3
                    0x0e07_0f9a | 0x0e07_0fba | 0x0e07_0f95 => return Ok(true), // barriers
                    _ => return Err(format!("unsupported ARM11 CP15 access at {:#010x}", r[15])),
                }
            }
            _ if op & 0x0fff_fff0 == 0x0320_f000 => return Ok(true), // hints
            _ => return Ok(false),
        };
        r[rd] = value;
        Ok(true)
    }
}
