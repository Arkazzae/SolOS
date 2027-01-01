use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Running,
    Wait,
    Stop,
    Debug,
}

/// Registers of an uncached DSP56300. Memories belong to the caller so the
/// APU's MMIO, DMA controller and the CPU always see the same words.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Cpu {
    pub pc: u32,
    pub x: [u32; 2],
    pub y: [u32; 2],
    pub a: [i64; 2],
    pub r: [u32; 8],
    pub n: [u32; 8],
    pub m: [u32; 8],
    pub sr: u32,
    pub omr: u32,
    pub la: u32,
    pub lc: u32,
    pub sp: u32,
    pub ep: u32,
    pub vba: u32,
    pub sc: u32,
    pub sz: u32,
    pub instructions: u64,
    // Host-side decode cache. It never substitutes for a guest word fetch.
    #[serde(skip)]
    decoded: Vec<Option<(u32, u32, Insn)>>,
    stack: [(u32, u32); 16],
    repeat: Option<(u32, u32, u32)>,
    /// This instruction's results are limited to 48 bits (SR.SM is set and
    /// it is one of [`limits_to_48_bits`]'s).
    sm_limits: bool,
    /// An instruction not described for SR.SM produced a result outside 48
    /// bits, where the mode would have changed it.
    sm_stray: bool,
}

impl Default for Cpu {
    fn default() -> Self {
        Self {
            pc: 0,
            x: [0; 2],
            y: [0; 2],
            a: [0; 2],
            r: [0; 8],
            n: [0; 8],
            m: [MASK24; 8],
            sr: sr::CP0 | sr::CP1 | sr::I0 | sr::I1,
            omr: 0,
            la: 0,
            lc: 0,
            sp: 0,
            ep: 0,
            vba: 0,
            sc: 0,
            sz: 0,
            instructions: 0,
            decoded: Vec::new(),
            stack: [(0, 0); 16],
            repeat: None,
            sm_limits: false,
            sm_stray: false,
        }
    }
}

/// The three independent word-addressed memories. All words are 24-bit.
pub struct Memories<'a> {
    pub x: &'a mut [u32],
    pub y: &'a mut [u32],
    pub p: &'a mut [u32],
    pub mapping: Mapping,
}

/// The mapping of internal words onto the caller's backing arrays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mapping {
    #[default]
    Linear,
    /// Published MCPX GP captures identify X:$0C00..$0FFF as the mix
    /// buffers also visible at X:$1400..$17FF. Keep one backing copy at
    /// $1400. The $1000..$13FF gap is not general-purpose RAM.
    McpxGp,
}

impl Mapping {
    pub fn index(self, space: Space, address: u32) -> Option<usize> {
        match (self, space, address) {
            (Self::McpxGp, Space::X, 0xc00..=0xfff) => Some(address as usize + 0x800),
            (Self::McpxGp, Space::X, 0x1000..=0x13ff) => None,
            _ => Some(address as usize),
        }
    }
}

#[derive(Clone, Copy)]
enum Location {
    Reg(Reg),
    Mem(Space, u32),
    Imm(u32),
}

#[derive(Clone, Copy)]
enum PendingMove {
    Word(Location, u32),
    Accumulator(usize, i64),
}

fn signed56(v: i64) -> i64 {
    (v << 8) >> 8
}

impl Cpu {
    /// MCPX's known bootstrap mode pins and vector page, as observed by
    /// the public real-hardware difftest runner. Releasing DSP reset does
    /// not erase the hardware stack's backing slots.
    pub fn reset_mcpx(&mut self) {
        let stack = self.stack;
        *self = Self {
            omr: 0x30f,
            vba: 0xff0000,
            ..Self::default()
        };
        self.stack = stack;
    }

    pub fn mcpx() -> Self {
        let mut cpu = Self::default();
        cpu.reset_mcpx();
        cpu
    }
    fn unsupported(&self, opcode: u32, what: &'static str) -> Error {
        Error::Unimplemented {
            pc: self.pc,
            opcode,
            what,
        }
    }

    fn push(&mut self, high: u32, low: u32) -> Result<(), Error> {
        // With the stack extension on (OMR.SEN) the hardware stack behaves as
        // it does without it until 14 entries are in use; a push after that
        // copies the oldest entry out to memory at EP, which is not built.
        if self.omr & omr::SEN != 0 && self.sp >= 14 {
            return Err(self.unsupported(0, "stack extension spill to memory"));
        }
        if self.sp >= 15 {
            return Err(Error::StackOverflow { pc: self.pc });
        }
        self.sp += 1;
        self.sc = (self.sc + 1) & 0x1f;
        self.stack[self.sp as usize] = (high & MASK24, low & MASK24);
        Ok(())
    }

    fn pop(&mut self) -> Result<(u32, u32), Error> {
        if self.sp == 0 || self.sp > 15 {
            return Err(Error::StackUnderflow { pc: self.pc });
        }
        let value = self.stack[self.sp as usize];
        self.sp -= 1;
        self.sc = self.sc.wrapping_sub(1) & 0x1f;
        Ok(value)
    }

    fn scaled(&self, acc: usize) -> i64 {
        match self.sr & (sr::S0 | sr::S1) {
            sr::S0 => self.a[acc] >> 1,
            sr::S1 => self.a[acc] << 1,
            _ => self.a[acc],
        }
    }

    fn transfer_value(&mut self, acc: usize) -> i64 {
        // SR.S detects FFT data growth when the selected full accumulator
        // is sent to a data bus. It is independent of limiting
        // (DSP56300FM Rev. 5, SR's S[1:0] scaling-mode table and section 3.2.5).
        let growth_bit = match self.sr & (sr::S0 | sr::S1) {
            sr::S0 => 47,
            sr::S1 => 45,
            _ => 46,
        };
        if ((self.a[acc] >> growth_bit) ^ (self.a[acc] >> (growth_bit - 1))) & 1 != 0 {
            self.sr |= sr::S;
        }
        let v = self.scaled(acc);
        // Limit the complete 48-bit fixed-point value before selecting
        // its data-bus word(s) (manual 3.2.3 and 3.3.2).
        let v = if v > (1i64 << 47) - 1 {
            self.sr |= sr::L;
            (1i64 << 47) - 1
        } else if v < -(1i64 << 47) {
            self.sr |= sr::L;
            -(1i64 << 47)
        } else {
            v
        };
        v
    }

    fn transfer(&mut self, acc: usize) -> u32 {
        (self.transfer_value(acc) >> 24) as u32 & MASK24
    }

    fn read_reg(&mut self, reg: Reg) -> Result<u32, Error> {
        Ok(match reg {
            Reg::X0 => self.x[0],
            Reg::X1 => self.x[1],
            Reg::Y0 => self.y[0],
            Reg::Y1 => self.y[1],
            Reg::A | Reg::B => self.transfer(usize::from(reg == Reg::B)),
            Reg::A0 | Reg::B0 => self.a[usize::from(reg == Reg::B0)] as u32 & MASK24,
            Reg::A1 | Reg::B1 => (self.a[usize::from(reg == Reg::B1)] >> 24) as u32 & MASK24,
            Reg::A2 | Reg::B2 => (self.a[usize::from(reg == Reg::B2)] >> 48) as u32 & MASK24,
            Reg::R(n) => self.r[n as usize],
            Reg::N(n) => self.n[n as usize],
            Reg::M(n) => self.m[n as usize],
            Reg::Ep => self.ep,
            Reg::Vba => self.vba,
            Reg::Sc => self.sc,
            Reg::Sz => self.sz,
            Reg::Sr => self.sr,
            Reg::Omr => self.omr,
            Reg::Sp => self.sp,
            Reg::La => self.la,
            Reg::Lc => self.lc,
            Reg::Ssh => self.pop()?.0,
            Reg::Ssl => self.stack[(self.sp & 15) as usize].1,
        } & MASK24)
    }

    fn write_reg(&mut self, reg: Reg, value: u32) -> Result<(), Error> {
        let value = value & MASK24;
        match reg {
            Reg::X0 => self.x[0] = value,
            Reg::X1 => self.x[1] = value,
            Reg::Y0 => self.y[0] = value,
            Reg::Y1 => self.y[1] = value,
            Reg::A | Reg::B => self.a[usize::from(reg == Reg::B)] = (sext(value, 24) as i64) << 24,
            Reg::A0 | Reg::B0 | Reg::A1 | Reg::B1 | Reg::A2 | Reg::B2 => {
                let d = usize::from(matches!(reg, Reg::B0 | Reg::B1 | Reg::B2));
                let shift = match reg {
                    Reg::A0 | Reg::B0 => 0,
                    Reg::A1 | Reg::B1 => 24,
                    _ => 48,
                };
                let mask = if shift == 48 { 0xff } else { MASK24 } as i64;
                self.a[d] =
                    signed56((self.a[d] & !(mask << shift)) | ((value as i64 & mask) << shift));
            }
            Reg::R(n) => self.r[n as usize] = value,
            Reg::N(n) => self.n[n as usize] = value,
            Reg::M(n) => self.m[n as usize] = value,
            Reg::Ep => self.ep = value,
            Reg::Vba => self.vba = value,
            Reg::Sc => self.sc = value,
            Reg::Sz => self.sz = value,
            Reg::Sr => self.sr = value,
            Reg::Omr => self.omr = value,
            Reg::Sp => self.sp = value,
            Reg::La => self.la = value,
            Reg::Lc => self.lc = value,
            Reg::Ssh => {
                if self.sp >= 15 {
                    return Err(Error::StackOverflow { pc: self.pc });
                }
                let low = self.stack[self.sp as usize + 1].1;
                self.push(value, low)?;
            }
            Reg::Ssl => self.stack[(self.sp & 15) as usize].1 = value,
        }
        Ok(())
    }

    /// Whether an accumulator holds a value that needs its extension byte
    /// (is outside 48 bits).
    fn extension_in_use(&self) -> bool {
        self.a.iter().any(|&a| a != sext48(a))
    }

    fn offset(&self, n: u8, delta: i32) -> Result<u32, Error> {
        let index = n as usize;
        let address = self.r[index];
        let modifier = self.m[index];
        if modifier == MASK24 {
            return Ok(address.wrapping_add_signed(delta) & MASK24);
        }
        // Ordinary modulo addressing. Bit-reverse and multiple-wrap modes
        // have different rules and are diagnosed until implemented.
        if modifier == 0 || modifier >= 0x8000 {
            return Err(self.unsupported(0, "bit-reversed or multiple-wrap addressing"));
        }
        let size = modifier + 1;
        if delta.unsigned_abs() > size {
            return Err(self.unsupported(0, "modulo offset larger than the buffer"));
        }
        let base = address & !(size.next_power_of_two() - 1);
        let relative = i64::from(address - base) + i64::from(delta);
        Ok((base + relative.rem_euclid(i64::from(size)) as u32) & MASK24)
    }

    fn ea(&mut self, ea: Ea) -> Result<u32, Error> {
        let (n, delta, post) = match ea {
            Ea::Absolute(a) | Ea::Short(a) | Ea::Io(a) => return Ok(a),
            Ea::Immediate(_) => {
                return Err(self.unsupported(0, "immediate address as a destination"));
            }
            Ea::Plain(n) => return Ok(self.r[n as usize]),
            Ea::Disp(n, delta) => return Ok(self.r[n as usize].wrapping_add_signed(delta) & MASK24),
            Ea::IndexN(n) => return self.offset(n, sext(self.n[n as usize], 24)),
            Ea::PostDecN(n) => (n, -sext(self.n[n as usize], 24), true),
            Ea::PostIncN(n) => (n, sext(self.n[n as usize], 24), true),
            Ea::PostDec(n) => (n, -1, true),
            Ea::PostInc(n) => (n, 1, true),
            Ea::PreDec(n) => (n, -1, false),
        };
        let old = self.r[n as usize];
        let new = self.offset(n, delta)?;
        self.r[n as usize] = new;
        Ok(if post { old } else { new })
    }

    fn resolve(&mut self, op: Operand) -> Result<Location, Error> {
        Ok(match op {
            Operand::Reg(reg) => Location::Reg(reg),
            Operand::Imm(value) | Operand::Mem(_, Ea::Immediate(value)) => Location::Imm(value),
            Operand::Mem(space, ea) => Location::Mem(space, self.ea(ea)?),
        })
    }

    fn read(
        &mut self,
        at: Location,
        mem: &mut Memories<'_>,
        io: &mut dyn Peripherals,
    ) -> Result<u32, Error> {
        let (space, address) = match at {
            Location::Reg(reg) => return self.read_reg(reg),
            Location::Imm(v) => return Ok(v),
            Location::Mem(space, address) => (space, address),
        };
        let words: &[u32] = match space {
            Space::X => mem.x,
            Space::Y => mem.y,
            Space::P => mem.p,
        };
        if (space == Space::P || address < PERIPHERAL_BASE)
            && let Some(word) = mem
                .mapping
                .index(space, address)
                .and_then(|index| words.get(index))
        {
            return Ok(word & MASK24);
        }
        io.read(space, address)
            .map(|v| v & MASK24)
            .map_err(|error| Error::Bus {
                pc: self.pc,
                space,
                address,
                write: false,
                error,
            })
    }

    fn write(
        &mut self,
        at: Location,
        value: u32,
        mem: &mut Memories<'_>,
        io: &mut dyn Peripherals,
    ) -> Result<(), Error> {
        let value = value & MASK24;
        let (space, address) = match at {
            Location::Reg(reg) => return self.write_reg(reg, value),
            Location::Imm(_) => return Err(self.unsupported(0, "write to immediate operand")),
            Location::Mem(space, address) => (space, address),
        };
        let words: &mut [u32] = match space {
            Space::X => mem.x,
            Space::Y => mem.y,
            Space::P => mem.p,
        };
        if (space == Space::P || address < PERIPHERAL_BASE)
            && let Some(word) = mem
                .mapping
                .index(space, address)
                .and_then(|index| words.get_mut(index))
        {
            *word = value;
            return Ok(());
        }
        io.write(space, address, value).map_err(|error| Error::Bus {
            pc: self.pc,
            space,
            address,
            write: true,
            error,
        })
    }

    fn memory_move(
        &mut self,
        space: Space,
        ea: Ea,
        reg: Reg,
        load: bool,
        mem: &mut Memories<'_>,
        io: &mut dyn Peripherals,
    ) -> Result<PendingMove, Error> {
        if load {
            let src = self.resolve(Operand::Mem(space, ea))?;
            Ok(PendingMove::Word(
                Location::Reg(reg),
                self.read(src, mem, io)?,
            ))
        } else {
            // A source Rn must still contain its pre-update value.
            let value = self.read_reg(reg)?;
            let dst = self.resolve(Operand::Mem(space, ea))?;
            Ok(PendingMove::Word(dst, value))
        }
    }

    fn long_move(
        &mut self,
        ea: Ea,
        reg: LongReg,
        load: bool,
        mem: &mut Memories<'_>,
        io: &mut dyn Peripherals,
    ) -> Result<[Option<PendingMove>; 2], Error> {
        // L: uses one AGU update and the same address on both data buses.
        let address = self.ea(ea)?;
        let x_at = Location::Mem(Space::X, address);
        let y_at = Location::Mem(Space::Y, address);
        let acc = usize::from(matches!(reg, LongReg::B10 | LongReg::B | LongReg::Ba));
        if load {
            let x = self.read(x_at, mem, io)?;
            let y = self.read(y_at, mem, io)?;
            let pair = (i64::from(x) << 24) | i64::from(y);
            let (first, second) = match reg {
                LongReg::A10 | LongReg::B10 => (
                    PendingMove::Accumulator(
                        acc,
                        signed56((self.a[acc] & !((1 << 48) - 1)) | pair),
                    ),
                    None,
                ),
                LongReg::A | LongReg::B => {
                    (PendingMove::Accumulator(acc, (pair << 16) >> 16), None)
                }
                LongReg::X | LongReg::Y => {
                    let (high, low) = if reg == LongReg::X {
                        (Reg::X1, Reg::X0)
                    } else {
                        (Reg::Y1, Reg::Y0)
                    };
                    (
                        PendingMove::Word(Location::Reg(high), x),
                        Some(PendingMove::Word(Location::Reg(low), y)),
                    )
                }
                LongReg::Ab | LongReg::Ba => (
                    PendingMove::Accumulator(acc, i64::from(sext(x, 24)) << 24),
                    Some(PendingMove::Accumulator(
                        acc ^ 1,
                        i64::from(sext(y, 24)) << 24,
                    )),
                ),
            };
            Ok([Some(first), second])
        } else {
            // A/B go through the 48-bit scaler/limiter once. A10/B10
            // bypass it; AB/BA limit each independent 24-bit component.
            let (x, y) = match reg {
                LongReg::A10 | LongReg::B10 | LongReg::A | LongReg::B => {
                    let value = if matches!(reg, LongReg::A | LongReg::B) {
                        self.transfer_value(acc)
                    } else {
                        self.a[acc]
                    };
                    ((value >> 24) as u32, value as u32)
                }
                LongReg::X => (self.x[1], self.x[0]),
                LongReg::Y => (self.y[1], self.y[0]),
                LongReg::Ab | LongReg::Ba => (self.transfer(acc), self.transfer(acc ^ 1)),
            };
            Ok([
                Some(PendingMove::Word(x_at, x)),
                Some(PendingMove::Word(y_at, y)),
            ])
        }
    }

    fn parallel_move(
        &mut self,
        movement: PMove,
        mem: &mut Memories<'_>,
        io: &mut dyn Peripherals,
        opcode: u32,
    ) -> Result<[Option<PendingMove>; 2], Error> {
        let mut pair = [None; 2];
        pair[0] = match movement {
            PMove::None => None,
            PMove::Update(ea) => {
                self.ea(ea)?;
                None
            }
            PMove::Imm { value, dst } => {
                let fraction =
                    matches!(dst, Reg::X0 | Reg::X1 | Reg::Y0 | Reg::Y1 | Reg::A | Reg::B);
                Some(PendingMove::Word(
                    Location::Reg(dst),
                    if fraction { value << 16 } else { value },
                ))
            }
            PMove::Reg { src, dst } => {
                Some(PendingMove::Word(Location::Reg(dst), self.read_reg(src)?))
            }
            PMove::Mem {
                space,
                ea,
                reg,
                load,
            } => Some(self.memory_move(space, ea, reg, load, mem, io)?),
            PMove::Long { ea, reg, load } => return self.long_move(ea, reg, load, mem, io),
            PMove::XrI {
                ea,
                reg,
                load,
                s2,
                d2,
            } => {
                let second = self.transfer(s2 as usize);
                pair[1] = Some(PendingMove::Word(Location::Reg(d2), second));
                Some(self.memory_move(Space::X, ea, reg, load, mem, io)?)
            }
            PMove::RyI {
                s1,
                d1,
                ea,
                reg,
                load,
            } => {
                pair[1] = Some(self.memory_move(Space::Y, ea, reg, load, mem, io)?);
                Some(PendingMove::Word(
                    Location::Reg(d1),
                    self.transfer(s1 as usize),
                ))
            }
            PMove::XrII { ea, acc } | PMove::RyII { ea, acc } => {
                let (space, input) = if matches!(movement, PMove::XrII { .. }) {
                    (Space::X, self.x[0])
                } else {
                    (Space::Y, self.y[0])
                };
                let value = self.transfer(acc as usize);
                let address = self.ea(ea)?;
                pair[1] = Some(PendingMove::Accumulator(
                    acc as usize,
                    i64::from(sext(input, 24)) << 24,
                ));
                Some(PendingMove::Word(Location::Mem(space, address), value))
            }
            PMove::Xy {
                x_ea,
                x_reg,
                x_load,
                y_ea,
                y_reg,
                y_load,
            } => {
                if x_load && y_load && x_reg == y_reg {
                    return Err(Error::Undefined {
                        pc: self.pc,
                        opcode,
                        what: "duplicate parallel move destinations",
                    });
                }
                let x_address = self.ea(x_ea)?;
                let y_address = self.ea(y_ea)?;
                let first =
                    self.memory_move(Space::X, Ea::Absolute(x_address), x_reg, x_load, mem, io)?;
                // The X internal I/O module wins if both are selected
                // (DSP56300FM Rev. 5, X:Y description, page 13-129).
                if x_address < PERIPHERAL_BASE || y_address < PERIPHERAL_BASE {
                    pair[1] = Some(self.memory_move(
                        Space::Y,
                        Ea::Absolute(y_address),
                        y_reg,
                        y_load,
                        mem,
                        io,
                    )?);
                }
                Some(first)
            }
        };
        Ok(pair)
    }

    pub fn condition(&self, cc: u8) -> bool {
        let flag = |mask| self.sr & mask != 0;
        let less = flag(sr::N) ^ flag(sr::V);
        let normalized = flag(sr::Z) || (!flag(sr::U) && !flag(sr::E));
        let result = match cc & 7 {
            0 => !flag(sr::C),
            1 => !less,
            2 => !flag(sr::Z),
            3 => !flag(sr::N),
            4 => !normalized,
            5 => !flag(sr::E),
            6 => !flag(sr::L),
            _ => !flag(sr::Z) && !less,
        };
        result ^ (cc & 8 != 0)
    }

    /// Sets the flags of an arithmetic result and returns what the
    /// accumulator takes. In arithmetic saturation mode (SR.SM) a result the
    /// accumulator cannot hold without its extension byte is, for the
    /// instructions the mode is described for, limited to the largest or
    /// smallest 48-bit value by its true sign and sets V and L ("Selects
    /// automatic saturation on 48 bits for the results going to the
    /// accumulator"). Any other instruction keeps its result to 56 bits and
    /// marks the step, which then stops: the mode would have changed it.
    /// Otherwise a result outside 56 bits wraps and sets V and L.
    fn arithmetic_flags(&mut self, result: i64, carry: Option<bool>) -> i64 {
        let limit = 1i64 << 47;
        let (result, overflow) = if self.sr & sr::SM != 0 && (-limit..limit).contains(&result) {
            (result, false)
        } else if self.sr & sr::SM != 0 && self.sm_limits {
            if result >= limit {
                (limit - 1, true)
            } else {
                (-limit, true)
            }
        } else {
            self.sm_stray |= self.sr & sr::SM != 0;
            (signed56(result), result != signed56(result))
        };
        let shift = match self.sr & (sr::S0 | sr::S1) {
            sr::S0 => 48,
            sr::S1 => 46,
            _ => 47,
        };
        let extension = result >> shift;
        let unnormalized = (result >> shift & 1) == (result >> (shift - 1) & 1);
        self.sr &= !(sr::E | sr::U | sr::N | sr::Z | sr::V);
        if extension != 0 && extension != -1 {
            self.sr |= sr::E;
        }
        if unnormalized {
            self.sr |= sr::U;
        }
        if result < 0 {
            self.sr |= sr::N;
        }
        if result == 0 {
            self.sr |= sr::Z;
        }
        if overflow {
            self.sr |= sr::V | sr::L;
        }
        if let Some(carry) = carry {
            self.sr = (self.sr & !sr::C) | if carry { sr::C } else { 0 };
        }
        result
    }

    fn logical(&mut self, d: usize, value: u32) {
        let value = value & MASK24;
        self.a[d] = signed56((self.a[d] & !(i64::from(MASK24) << 24)) | (i64::from(value) << 24));
        self.logical_flags(value);
    }

    fn logical_flags(&mut self, value: u32) {
        let value = value & MASK24;
        self.sr &= !(sr::N | sr::Z | sr::V);
        if value == 0 {
            self.sr |= sr::Z;
        }
        if value & 0x80_0000 != 0 {
            self.sr |= sr::N;
        }
    }

    fn source(&self, src: Src, d: usize) -> i64 {
        match src {
            Src::Other => self.a[d ^ 1],
            Src::X => ((self.x[1] as i64) << 40) >> 16 | i64::from(self.x[0]),
            Src::Y => ((self.y[1] as i64) << 40) >> 16 | i64::from(self.y[0]),
            Src::X0 => i64::from(sext(self.x[0], 24)) << 24,
            Src::X1 => i64::from(sext(self.x[1], 24)) << 24,
            Src::Y0 => i64::from(sext(self.y[0], 24)) << 24,
            Src::Y1 => i64::from(sext(self.y[1], 24)) << 24,
        }
    }

    /// Quantizes the unscaled accumulator at the position selected by SR.
    /// Adding half a unit implements two's-complement rounding; for an
    /// exact tie, convergent rounding additionally clears the retained LSB.
    fn rounded(&self, value: i64) -> i64 {
        let bits = match self.sr & (sr::S0 | sr::S1) {
            sr::S0 => 25,
            sr::S1 => 23,
            _ => 24,
        };
        let unit = 1i64 << bits;
        let mask = unit - 1;
        let mut result = value + unit / 2;
        if self.sr & sr::RM == 0 && result & mask == 0 {
            result &= !unit;
        }
        result & !mask
    }

    fn product(&mut self, d: usize, value: i64, accumulate: bool, round: bool) {
        let value = value + if accumulate { self.a[d] } else { 0 };
        let value = if round { self.rounded(value) } else { value };
        self.a[d] = self.arithmetic_flags(value, None);
    }

    fn shift(
        &mut self,
        kind: ShiftKind,
        amount: u32,
        source: u8,
        dest: u8,
        opcode: u32,
    ) -> Result<(), Error> {
        let old = self.a[source as usize];
        let arithmetic = matches!(kind, ShiftKind::Asl | ShiftKind::Asr);
        if amount > if arithmetic { 55 } else { 24 } {
            return Err(Error::Undefined {
                pc: self.pc,
                opcode,
                what: "shift count outside the implemented defined range",
            });
        }
        let raw = old as u64 & MASK56;
        let d = dest as usize;
        match kind {
            ShiftKind::Asl => {
                // Retain the wide result for V: a sign change at any
                // intermediate shift counts, even if the final sign agrees.
                let exact = i128::from(old) << amount;
                let value = signed56(exact as i64);
                let carry = amount != 0 && (raw >> (56 - amount)) & 1 != 0;
                self.a[d] = self.arithmetic_flags(value, Some(carry));
                if exact != i128::from(value) {
                    self.sr |= sr::V | sr::L;
                }
            }
            ShiftKind::Asr => {
                let carry = amount != 0 && (raw >> (amount - 1)) & 1 != 0;
                self.a[d] = self.arithmetic_flags(old >> amount, Some(carry));
            }
            ShiftKind::Lsl | ShiftKind::Lsr => {
                let word = (raw >> 24) as u32 & MASK24;
                let (value, carry) = if kind == ShiftKind::Lsl {
                    (
                        ((u64::from(word) << amount) & u64::from(MASK24)) as u32,
                        amount != 0 && (word >> (24 - amount)) & 1 != 0,
                    )
                } else {
                    (
                        word >> amount,
                        amount != 0 && (word >> (amount - 1)) & 1 != 0,
                    )
                };
                self.logical(d, value);
                self.sr = (self.sr & !sr::C) | if carry { sr::C } else { 0 };
            }
        }
        Ok(())
    }

    fn rotate(&mut self, left: bool, d: usize) {
        let word = (self.a[d] >> 24) as u32 & MASK24;
        let previous = u32::from(self.sr & sr::C != 0);
        let (value, carry) = if left {
            ((word << 1) | previous, word >> 23)
        } else {
            ((word >> 1) | (previous << 23), word & 1)
        };
        self.logical(d, value);
        self.sr = (self.sr & !sr::C) | carry;
    }

    fn normalize(&mut self, amount: i32, d: u8, opcode: u32) -> Result<(), Error> {
        if !(-55..=56).contains(&amount) {
            return Err(Error::Undefined {
                pc: self.pc,
                opcode,
                what: "normalization count outside -55..56",
            });
        }
        if amount < 0 {
            let carry = self.sr & sr::C;
            self.shift(ShiftKind::Asl, amount.unsigned_abs(), d, d, opcode)?;
            self.sr = (self.sr & !sr::C) | carry;
        } else {
            let d = d as usize;
            // NORMF permits +56, one more than ASR. Its C flag never
            // changes; an arithmetic right shift cannot change bit 55.
            self.a[d] = self.arithmetic_flags(self.a[d] >> amount, None);
        }
        Ok(())
    }

    fn bit_field(
        &mut self,
        control: Control,
        max_width: u32,
        opcode: u32,
    ) -> Result<(u32, u32), Error> {
        let control = match control {
            Control::Reg(reg) => self.read_reg(reg)?,
            Control::Imm(word) => word,
        };
        let offset = control & 63;
        let width = (control >> 12) & 63;
        if width > max_width || offset + width > 56 {
            return Err(Error::Undefined {
                pc: self.pc,
                opcode,
                what: "bit field exceeds the instruction's width or accumulator boundary",
            });
        }
        Ok((offset, width))
    }

    fn alu(&mut self, alu: Alu, opcode: u32) -> Result<(), Error> {
        let d = alu.d as usize;
        let old = self.a[d];
        let uold = old as u64 & MASK56;
        match alu.op {
            AluOp::Move => {}
            AluOp::Clr => {
                self.a[d] = self.arithmetic_flags(0, None);
            }
            AluOp::Tst => {
                self.arithmetic_flags(old, None);
            }
            AluOp::Tfr(src) => {
                self.a[d] = self.source(src, d);
            }
            AluOp::Rnd => {
                self.a[d] = self.arithmetic_flags(self.rounded(old), None);
            }
            AluOp::Asl | AluOp::Asr | AluOp::Lsl | AluOp::Lsr => {
                let kind = match alu.op {
                    AluOp::Asl => ShiftKind::Asl,
                    AluOp::Asr => ShiftKind::Asr,
                    AluOp::Lsl => ShiftKind::Lsl,
                    _ => ShiftKind::Lsr,
                };
                self.shift(kind, 1, alu.d, alu.d, opcode)?;
            }
            AluOp::Rol | AluOp::Ror => self.rotate(alu.op == AluOp::Rol, d),
            AluOp::Addl | AluOp::Addr | AluOp::Subl | AluOp::Subr => {
                let left = matches!(alu.op, AluOp::Addl | AluOp::Subl);
                let subtract = matches!(alu.op, AluOp::Subl | AluOp::Subr);
                let shifted = if left { signed56(old << 1) } else { old >> 1 };
                let rhs = self.a[d ^ 1];
                let a = shifted as u64 & MASK56;
                let b = rhs as u64 & MASK56;
                // Published MCPX carry probes show that C comes from
                // the add/subtract stage alone; the left shift only
                // contributes to V/L (difftest b4 carry-edge captures).
                let (value, carry) = if subtract {
                    (shifted - rhs, a < b)
                } else {
                    (shifted + rhs, a + b > MASK56)
                };
                self.a[d] = self.arithmetic_flags(value, Some(carry));
                if left && (old < 0) != (shifted < 0) {
                    self.sr |= sr::V | sr::L;
                }
            }
            AluOp::Cmpm(src) => {
                let a = old.abs();
                let b = self.source(src, d).abs();
                self.arithmetic_flags(a - b, Some(a < b));
            }
            AluOp::Max | AluOp::Maxm => {
                let transfer = if alu.op == AluOp::Max {
                    self.a[0] >= self.a[1]
                } else {
                    self.a[0].abs() >= self.a[1].abs()
                };
                if transfer {
                    self.a[1] = self.a[0];
                }
                self.sr = (self.sr & !sr::C) | if transfer { 0 } else { sr::C };
            }
            AluOp::Mul {
                s1,
                s2,
                negate,
                accumulate,
                round,
            } => {
                // Multiplication of signed 1.23 fractions produces a
                // 1.47 fraction, hence the integer product's left shift.
                let value = (self.source(s1, d) >> 24) * (self.source(s2, d) >> 24) * 2;
                self.product(d, if negate { -value } else { value }, accumulate, round);
            }
            AluOp::Add(src)
            | AluOp::Sub(src)
            | AluOp::Cmp(src)
            | AluOp::Adc(src)
            | AluOp::Sbc(src) => {
                let rhs = self.source(src, d);
                let urhs = rhs as u64 & MASK56;
                let carry = u64::from(
                    matches!(alu.op, AluOp::Adc(_) | AluOp::Sbc(_)) && self.sr & sr::C != 0,
                );
                let subtract = matches!(alu.op, AluOp::Sub(_) | AluOp::Cmp(_) | AluOp::Sbc(_));
                let (v, c) = if subtract {
                    (old - rhs - carry as i64, uold < urhs + carry)
                } else {
                    (old + rhs + carry as i64, uold + urhs + carry > MASK56)
                };
                let v = self.arithmetic_flags(v, Some(c));
                if !matches!(alu.op, AluOp::Cmp(_)) {
                    self.a[d] = v;
                }
            }
            AluOp::And(src) | AluOp::Or(src) | AluOp::Eor(src) => {
                let rhs = (self.source(src, d) >> 24) as u32;
                let lhs = (old >> 24) as u32;
                let v = match alu.op {
                    AluOp::And(_) => lhs & rhs,
                    AluOp::Or(_) => lhs | rhs,
                    _ => lhs ^ rhs,
                };
                self.logical(d, v);
            }
            AluOp::Not => self.logical(d, !(old >> 24) as u32),
            AluOp::Neg | AluOp::Abs => {
                let v = if matches!(alu.op, AluOp::Neg) || old < 0 {
                    -old
                } else {
                    old
                };
                self.a[d] = self.arithmetic_flags(v, None);
            }
        }
        Ok(())
    }

    fn target(&mut self, target: Target, pc: u32) -> Result<u32, Error> {
        Ok(match target {
            Target::Abs(a) => a,
            Target::Ea(ea) => self.ea(ea)?,
            Target::Rel(d) => pc.wrapping_add_signed(d) & MASK24,
            Target::RelReg(r) => pc.wrapping_add(self.r[r as usize]) & MASK24,
        })
    }

    fn count(
        &mut self,
        count: Count,
        mem: &mut Memories<'_>,
        io: &mut dyn Peripherals,
    ) -> Result<u32, Error> {
        match count {
            Count::Imm(v) => Ok(v),
            Count::Forever => Ok(0),
            Count::Op(op) => {
                let at = self.resolve(op)?;
                self.read(at, mem, io)
            }
        }
    }

    fn end_loop(&mut self) -> Result<(), Error> {
        let (_, saved_sr) = self.pop()?;
        let (la, lc) = self.pop()?;
        self.la = la;
        self.lc = lc;
        self.sr = (self.sr & !(sr::LF | sr::FV)) | (saved_sr & (sr::LF | sr::FV));
        Ok(())
    }

    /// Both DSPs re-execute small programs every frame. DMA, MMIO or a
    /// P-space move can change either word between steps. Check both on a
    /// hit, and always perform the bus read for external program memory.
    fn instruction(
        &mut self,
        opcode: u32,
        mem: &mut Memories<'_>,
        io: &mut dyn Peripherals,
        bad: impl Fn(DecodeError) -> Error + Copy,
    ) -> Result<Insn, Error> {
        let pc = self.pc;
        let slot = pc as usize;
        let extension = pc.wrapping_add(1) & MASK24;
        if let Some(&Some((word, extra, insn))) = self.decoded.get(slot)
            && word == opcode
            && (insn.words == 1
                || mem.p.get(extension as usize).is_some_and(|w| w & MASK24 == extra))
        {
            return Ok(insn);
        }
        let mut insn = decode(opcode, 0).map_err(bad)?;
        let mut extra = 0;
        if insn.words == 2 {
            extra = self.read(Location::Mem(Space::P, extension), mem, io)?;
            insn = decode(opcode, extra).map_err(bad)?;
        }
        // MCPX P RAM has 4096 words. Keep the allocation bounded even for
        // standalone callers supplying a larger address space.
        if slot < mem.p.len().min(4096) {
            if slot >= self.decoded.len() {
                self.decoded.resize(mem.p.len().min(4096), None);
            }
            self.decoded[slot] = Some((opcode, extra, insn));
        }
        Ok(insn)
    }

    /// Executes one instruction; an unsupported operation is an explicit
    /// diagnostic. The caller runs device DMA after each successful step.
    pub fn step(
        &mut self,
        mem: &mut Memories<'_>,
        io: &mut dyn Peripherals,
    ) -> Result<Step, Error> {
        let pc = self.pc;
        let opcode = self.read(Location::Mem(Space::P, pc), mem, io)?;
        let bad = |e| match e {
            DecodeError::Reserved => Error::Reserved { pc, opcode },
            DecodeError::Unimplemented(what) => Error::Unimplemented { pc, opcode, what },
        };
        let insn = self.instruction(opcode, mem, io, bad)?;
        if self.sr & (sr::S0 | sr::S1) == sr::S0 | sr::S1 {
            return Err(Error::Undefined {
                pc,
                opcode,
                what: "reserved scaling mode S1:S0 = 11",
            });
        }
        if self.sr & (sr::SC | sr::SA | sr::DM) != 0 {
            return Err(self.unsupported(opcode, "compatibility or double-precision mode"));
        }
        self.sm_limits = self.sr & sr::SM != 0 && limits_to_48_bits(&insn.op);
        self.sm_stray = false;
        if self.sr & sr::SM != 0
            && !self.sm_limits
            && (matches!(insn.op, Op::Div { .. } | Op::Norm { .. } | Op::Normf { .. })
                || self.extension_in_use())
        {
            return Err(self.unsupported(opcode, SM_UNSUPPORTED));
        }
        let mut next_pc = pc.wrapping_add(insn.words) & MASK24;
        let mut result = Step::Running;
        match insn.op {
            Op::Nop => {}
            Op::Cache(_) => return Err(self.unsupported(opcode, "MCPX cache-control behavior")),
            Op::Move { src, dst } => {
                let src = self.resolve(src)?;
                let value = self.read(src, mem, io)?;
                let dst = self.resolve(dst)?;
                self.write(dst, value, mem, io)?;
            }
            Op::Parallel { alu, mv } => {
                // MAXM's low-byte d bit is part of its opcode, not its
                // destination. Both MAX variants always write B.
                let destination = if matches!(alu.op, AluOp::Max | AluOp::Maxm) {
                    1
                } else {
                    alu.d
                };
                if alu.op != AluOp::Move && mv.writes_acc(destination) {
                    return Err(Error::Undefined {
                        pc,
                        opcode,
                        what: "duplicate accumulator destinations",
                    });
                }
                // Capture the data bus sources before the ALU writes its
                // destination. Commit parallel move results afterwards.
                let movements = self.parallel_move(mv, mem, io, opcode)?;
                self.alu(alu, opcode)?;
                for movement in movements.into_iter().flatten() {
                    match movement {
                        PendingMove::Word(dst, value) => self.write(dst, value, mem, io)?,
                        PendingMove::Accumulator(acc, value) => self.a[acc] = value,
                    }
                }
            }
            Op::If { alu, cc, update } => {
                if self.condition(cc) {
                    let sr = self.sr;
                    self.alu(alu, opcode)?;
                    if !update {
                        self.sr = sr;
                    }
                }
            }
            Op::AluImm { op, value, d, .. } => {
                let old_x0 = self.x[0];
                self.x[0] = value;
                let alu = match op {
                    ImmOp::Add => AluOp::Add(Src::X0),
                    ImmOp::Sub => AluOp::Sub(Src::X0),
                    ImmOp::Cmp => AluOp::Cmp(Src::X0),
                    ImmOp::And => AluOp::And(Src::X0),
                    ImmOp::Or => AluOp::Or(Src::X0),
                    ImmOp::Eor => AluOp::Eor(Src::X0),
                };
                let executed = self.alu(Alu { op: alu, d }, opcode);
                self.x[0] = old_x0;
                executed?;
            }
            Op::MulImm {
                imm,
                s,
                d,
                negate,
                accumulate,
                round,
            } => {
                let value = i64::from(sext(imm, 24)) * (self.source(s, d as usize) >> 24) * 2;
                self.product(
                    d as usize,
                    if negate { -value } else { value },
                    accumulate,
                    round,
                );
            }
            Op::Div { s, d } => {
                let d = d as usize;
                let old = self.a[d];
                let divisor = self.source(s, d);
                let different_signs = (old < 0) != (divisor < 0);
                let carry = i64::from(self.sr & sr::C != 0);
                let shifted = signed56((old << 1) | carry);
                self.a[d] = signed56(shifted + if different_signs { divisor } else { -divisor });
                // DIV builds one quotient bit. V records the shift's
                // sign change only; E/U/N/Z and the sticky S survive.
                self.sr &= !(sr::C | sr::V);
                if self.a[d] >= 0 {
                    self.sr |= sr::C;
                }
                if (old < 0) != (shifted < 0) {
                    self.sr |= sr::V | sr::L;
                }
            }
            Op::Extract {
                unsigned,
                ctrl,
                s,
                d,
            } => {
                let (offset, width) = self.bit_field(ctrl, 56, opcode)?;
                if width == 0 && !unsigned && offset == 0 {
                    return Err(self.unsupported(opcode, "signed extraction with no sign-bit position"));
                }
                let field = (self.a[s as usize] as u64 >> offset) & ((1u64 << width) - 1);
                let value = if unsigned {
                    signed56(field as i64)
                } else if width == 0 {
                    // DSP56300FM EXTRACT: the sign bit is S2[offset + width - 1].
                    // An empty field at a nonzero offset therefore fills the destination
                    // with that preceding bit, as the MCPX b1 and b4 captures confirm.
                    -((self.a[s as usize] >> (offset - 1)) & 1)
                } else {
                    ((field << (64 - width)) as i64) >> (64 - width)
                };
                // BFU operations clear C/V, preserve S/L and derive
                // E/U/N/Z from the already truncated 56-bit result.
                self.a[d as usize] = self.arithmetic_flags(value, Some(false));
            }
            Op::Insert { ctrl, src, d } => {
                let (offset, width) = self.bit_field(ctrl, 24, opcode)?;
                let source = i64::from(self.read_reg(src)?);
                let d = d as usize;
                let bits = (1i64 << width) - 1;
                let mask = bits << offset;
                let value = signed56((self.a[d] & !mask) | ((source & bits) << offset));
                self.a[d] = self.arithmetic_flags(value, Some(false));
            }
            Op::Merge { src, d } => {
                let source = self.read_reg(src)?;
                let low = (self.a[d as usize] >> 24) as u32 & 0xfff;
                self.logical(d as usize, ((source & 0xfff) << 12) | low);
            }
            Op::Vsl { s, bit, ea } => {
                let value = self.a[s as usize];
                let address = self.ea(ea)?;
                // The raw middle word is unchanged; only the raw low
                // word is shifted, and its carry-out is discarded.
                self.write(
                    Location::Mem(Space::X, address),
                    (value >> 24) as u32,
                    mem,
                    io,
                )?;
                self.write(
                    Location::Mem(Space::Y, address),
                    ((value as u32 & MASK24) << 1) | bit,
                    mem,
                    io,
                )?;
            }
            Op::ShiftImm { kind, amount, s, d } => self.shift(kind, amount, s, d, opcode)?,
            Op::ShiftReg { kind, ctrl, s, d } => {
                let value = self.read_reg(ctrl)?;
                let amount = if matches!(kind, ShiftKind::Asl | ShiftKind::Asr) {
                    value & 63
                } else {
                    value
                };
                self.shift(kind, amount, s, d, opcode)?;
            }
            Op::Clb { s, d } => {
                let value = self.a[s as usize];
                let bits = value as u64 & MASK56;
                let same_sign = if value < 0 { !bits & MASK56 } else { bits };
                let count = if value == 0 {
                    0
                } else {
                    9 - (same_sign.leading_zeros() as i32 - 8)
                };
                self.a[d as usize] = i64::from(count) << 24;
                self.logical_flags(count as u32);
            }
            Op::Normf { ctrl, d } => {
                let amount = sext(self.read_reg(ctrl)?, 24);
                self.normalize(amount, d, opcode)?;
            }
            Op::Norm { r, d } => {
                let amount = if self.sr & sr::E != 0 {
                    1
                } else if self.sr & (sr::U | sr::Z) == sr::U {
                    -1
                } else {
                    0
                };
                // Even a no-shift iteration refreshes arithmetic flags.
                // MCPX b1/norm_iterations starts with stale Z=1: the
                // first NORM refreshes it and only the next two shift.
                self.normalize(amount, d, opcode)?;
                if amount != 0 {
                    self.r[r as usize] = self.r[r as usize].wrapping_add_signed(amount) & MASK24;
                }
            }
            Op::Cmpu { s, d } => {
                const MASK48: u64 = (1 << 48) - 1;
                let a = self.a[d as usize] as u64 & MASK48;
                let b = self.source(s, d as usize) as u64 & MASK48;
                let result = a.wrapping_sub(b) & MASK48;
                self.sr &= !(sr::C | sr::V | sr::N | sr::Z);
                if a < b {
                    self.sr |= sr::C;
                }
                if result & (1 << 47) != 0 {
                    self.sr |= sr::N;
                }
                if result == 0 {
                    self.sr |= sr::Z;
                }
            }
            Op::MulShift {
                s,
                n,
                d,
                negate,
                accumulate,
                round,
            } => {
                // MCPX hardware probes give a zero product for counts
                // outside 1..23 (difftest bank b11, mulshift probes).
                let value = if (1..=23).contains(&n) {
                    (self.source(s, d as usize) >> 24) << (24 - n)
                } else {
                    0
                };
                self.product(
                    d as usize,
                    if negate { -value } else { value },
                    accumulate,
                    round,
                );
            }
            Op::MulMixed {
                s1,
                s2,
                d,
                negate,
                accumulate,
                shift,
                signs,
            } => {
                let d = d as usize;
                let left = self.source(s1, d) >> 24;
                let right = self.source(s2, d) >> 24;
                let left = if signs == Signs::Uu {
                    left & i64::from(MASK24)
                } else {
                    left
                };
                let right = if signs == Signs::Ss {
                    right
                } else {
                    right & i64::from(MASK24)
                };
                let product = left * right * 2;
                let old = if accumulate {
                    if shift { self.a[d] >> 24 } else { self.a[d] }
                } else {
                    0
                };
                let result = old + if negate { -product } else { product };
                self.a[d] = self.arithmetic_flags(result, None);
            }
            Op::Inc(d) | Op::Dec(d) => {
                let old = self.a[d as usize];
                let decrement = matches!(insn.op, Op::Dec(_));
                let c = if decrement { old == 0 } else { old == -1 };
                self.a[d as usize] =
                    self.arithmetic_flags(old + if decrement { -1 } else { 1 }, Some(c));
            }
            Op::LogicImm { or, imm, target } => {
                let (reg, shift) = match target {
                    0 => (Reg::Sr, 8),
                    1 => (Reg::Sr, 0),
                    2 => (Reg::Omr, 0),
                    _ => (Reg::Omr, 8),
                };
                let old = self.read_reg(reg)?;
                let mask = 0xff << shift;
                let byte = if or {
                    (old & mask) | (imm << shift)
                } else {
                    old & (imm << shift)
                };
                self.write_reg(reg, (old & !mask) | byte)?;
            }
            Op::Bit { op, bit, target } => {
                if bit >= 24 {
                    return Err(Error::Reserved { pc, opcode });
                }
                let at = self.resolve(target)?;
                let value = self.read(at, mem, io)?;
                self.sr = (self.sr & !sr::C) | if value & (1 << bit) != 0 { sr::C } else { 0 };
                let new = match op {
                    BitOp::Clr => value & !(1 << bit),
                    BitOp::Set => value | (1 << bit),
                    BitOp::Chg => value ^ (1 << bit),
                    BitOp::Tst => value,
                };
                if op != BitOp::Tst {
                    self.write(at, new, mem, io)?;
                }
            }
            Op::JumpBit {
                set,
                sub,
                bit,
                target,
                ..
            }
            | Op::BranchBit {
                set,
                sub,
                bit,
                target,
                ..
            } => {
                if bit >= 24 {
                    return Err(Error::Reserved { pc, opcode });
                }
                let at = self.resolve(target)?;
                let value = self.read(at, mem, io)?;
                if (value & (1 << bit) != 0) == set {
                    if sub {
                        self.push(next_pc, self.sr)?;
                    }
                    next_pc = match insn.op {
                        Op::JumpBit { dest, .. } => dest,
                        Op::BranchBit { disp, .. } => pc.wrapping_add_signed(disp) & MASK24,
                        _ => unreachable!(),
                    };
                }
            }
            Op::Jump { cc, sub, target } => {
                if cc.is_none_or(|cc| self.condition(cc)) {
                    let dest = self.target(target, pc)?;
                    if sub {
                        self.push(next_pc, self.sr)?;
                    }
                    next_pc = dest;
                }
            }
            Op::Rts => next_pc = self.pop()?.0,
            Op::Rti => {
                let (pc, sr) = self.pop()?;
                next_pc = pc;
                self.sr = sr;
            }
            Op::Rep { count } => {
                let count = self.count(count, mem, io)?;
                let saved = self.lc;
                self.lc = count;
                if count == 0 {
                    let word = self.read(Location::Mem(Space::P, next_pc), mem, io)?;
                    next_pc = (next_pc + decode(word, 0).map_err(bad)?.words) & MASK24;
                    self.lc = saved;
                } else {
                    self.repeat = Some((next_pc, count, saved));
                }
            }
            Op::Do { count, end } => {
                let end = self.target(end, pc)?;
                let forever = count == Count::Forever;
                let count = self.count(count, mem, io)?;
                if count == 0 && !forever {
                    next_pc = end.wrapping_add(1) & MASK24;
                } else {
                    if self.sp > 13 {
                        return Err(Error::StackOverflow { pc });
                    }
                    self.push(self.la, self.lc)?;
                    self.push(next_pc, self.sr)?;
                    self.la = end;
                    self.lc = count;
                    self.sr = (self.sr & !sr::FV) | sr::LF | if forever { sr::FV } else { 0 };
                }
            }
            Op::Enddo => self.end_loop()?,
            Op::Brk(cc) => {
                if self.condition(cc) {
                    next_pc = (self.la + 1) & MASK24;
                    self.end_loop()?;
                }
            }
            Op::Wait => result = Step::Wait,
            Op::Stop => result = Step::Stop,
            Op::Debug => result = Step::Debug,
            Op::DebugCc(cc) => {
                if self.condition(cc) {
                    result = Step::Debug;
                }
            }
            Op::Illegal | Op::Trap => {
                return Err(Error::Exception {
                    pc,
                    opcode,
                    what: "ILLEGAL or TRAP",
                });
            }
            Op::TrapCc(cc) => {
                if self.condition(cc) {
                    return Err(Error::Exception {
                        pc,
                        opcode,
                        what: "TRAPcc",
                    });
                }
            }
            Op::Tcc { cc, alu, agu } => {
                // The condition is taken from CCR as it stands; the transfers
                // are TFR S1,D1 and an address register copy, and CCR is not
                // changed.
                if self.condition(cc) {
                    if let Some((src, d)) = alu {
                        let d = usize::from(d);
                        self.a[d] = self.source(src, d);
                    }
                    if let Some((from, to)) = agu {
                        self.r[to as usize] = self.r[from as usize];
                    }
                }
            }
            Op::LuaDisp { r, disp, dst } => {
                // (Rn+aa) is linear and leaves Rn alone, as in a memory access.
                let address = self.r[r as usize].wrapping_add_signed(disp) & MASK24;
                self.write_reg(dst, address)?;
            }
            Op::Lua { ea, dst } => {
                // The address the mode would leave in Rn, which keeps its value.
                let address = match ea {
                    Ea::PostIncN(n) => self.offset(n, sext(self.n[n as usize], 24))?,
                    Ea::PostDecN(n) => self.offset(n, -sext(self.n[n as usize], 24))?,
                    Ea::PostInc(n) => self.offset(n, 1)?,
                    Ea::PostDec(n) => self.offset(n, -1)?,
                    _ => return Err(self.unsupported(opcode, "LUA with this address mode")),
                };
                self.write_reg(dst, address)?;
            }
            _ => return Err(self.unsupported(opcode, "instruction")),
        }
        if self.sm_stray {
            return Err(self.unsupported(opcode, SM_UNSUPPORTED));
        }
        if let Some((start, left, saved)) = self.repeat
            && start == pc
        {
            if left > 1 {
                self.repeat = Some((start, left - 1, saved));
                self.lc = left - 1;
                next_pc = start;
            } else {
                self.repeat = None;
                self.lc = saved;
            }
        }
        if self.sr & sr::LF != 0 && (pc + insn.words - 1) & MASK24 == self.la {
            if self.sr & sr::FV != 0 || self.lc != 1 {
                self.lc = self.lc.wrapping_sub(1) & MASK24;
                next_pc = self.stack[(self.sp & 15) as usize].0;
            } else {
                self.end_loop()?;
            }
        }
        self.pc = next_pc;
        self.instructions += 1;
        Ok(result)
    }
}

const SM_UNSUPPORTED: &str =
    "arithmetic saturation mode with a result of this operation outside 48 bits";

fn sext48(value: i64) -> i64 {
    (value << 16) >> 16
}

/// Whether arithmetic saturation mode limits an instruction's result to 48
/// bits: adds, subtracts and the multiplies and accumulates that go through
/// the MAC unit, CLR, the logical operations (which write no extension) and
/// everything that leaves the accumulators alone. Shifts, negation, rounding,
/// comparison, increment, bit-field operations and the like run as they do
/// without the mode while their results fit in 48 bits, and stop the run when
/// they do not, because no rule is published for them; so do DIV, NORM and
/// NORMF whenever the mode is on.
fn limits_to_48_bits(op: &Op) -> bool {
    let alu = |alu: &Alu| {
        matches!(
            alu.op,
            AluOp::Move
                | AluOp::Clr
                | AluOp::Add(_)
                | AluOp::Sub(_)
                | AluOp::Mul { .. }
                | AluOp::And(_)
                | AluOp::Or(_)
                | AluOp::Eor(_)
                | AluOp::Not
        )
    };
    match op {
        Op::Parallel { alu: a, .. } | Op::If { alu: a, .. } => alu(a),
        Op::AluImm { op, .. } => !matches!(op, ImmOp::Cmp),
        Op::MulImm { .. } | Op::MulShift { .. } | Op::MulMixed { .. } => true,
        Op::Div { .. }
        | Op::Extract { .. }
        | Op::Insert { .. }
        | Op::Merge { .. }
        | Op::Vsl { .. }
        | Op::ShiftImm { .. }
        | Op::ShiftReg { .. }
        | Op::Clb { .. }
        | Op::Normf { .. }
        | Op::Norm { .. }
        | Op::Cmpu { .. }
        | Op::Tcc { .. }
        | Op::Inc(_)
        | Op::Dec(_) => false,
        _ => true,
    }
}
