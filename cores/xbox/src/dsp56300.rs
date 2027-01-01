//! Motorola DSP56300 core: an instruction-level interpreter and a
//! diagnostic instruction listing that shares its decoder with execution.
//!
//! Decoder written from the Motorola DSP56300 Family Manual (Rev. 2.0, 1999):
//! chapter 3 (data ALU), chapter 4 (address generation), chapter 5 (program
//! control), chapter 12 (instruction encodings) and chapter 13 (instruction
//! set). Arithmetic and rounding are checked against Freescale's Rev. 5
//! (2005), chapters 3, 5 and 13. The MCPX audio unit of the original Xbox
//! has two of these cores.
//!
//! The core is pure: X, Y and P memories are caller-owned slices, and every access
//! outside them, as well as all of X and Y space at $FFFF80..$FFFFFF (the
//! on-chip peripheral I/O space), goes to a caller-supplied [`Peripherals`].
//!
//! Execution currently covers the bootstrap's single-bus moves, integer
//! addition, subtraction, compares, logic, bit operations, calls, conditional
//! branches, REP and nested DO loops, with linear and ordinary modulo AGU
//! updates. Fractional MPY/MAC, their rounded, immediate and power-of-two
//! forms, mixed signedness multiplies, DMAC and RND execute with integer
//! arithmetic; rounding follows SR's precision and tie mode. Arithmetic
//! and logical shifts support single-bit, immediate and register counts;
//! rotates operate through carry on the middle word. Parallel X/Y, X:R,
//! R:Y and 48-bit L: moves capture their sources before ALU writes, with
//! the register-specific sign extension, scaling and limiting rules.
//! Shifted accumulator addition/subtraction, magnitude/unsigned comparisons,
//! MAX/MAXM, CLB, iterative NORM and signed-count NORMF also execute.
//! DIV and bit-field instructions stop explicitly on execution, as do shift
//! and normalization counts beyond the documented ranges.
//!
//! Not modelled: the instruction cache (cache-control instructions stop
//! explicitly; published MCPX probes hang on them), interrupts and exceptions
//! (TRAP, TRAPcc and ILLEGAL return an error; WAIT, STOP and DEBUG return a
//! [`Step`] outcome for the caller), the stack extension in data memory, the
//! Sixteen-bit Compatibility, Sixteen-bit Arithmetic and Double-Precision
//! Multiply modes (an error when their SR bit is set), and pipeline timing.
//! Encodings that are reserved or not implemented are errors, never no-ops.

use std::fmt;

mod execute;
pub use execute::{Cpu, Mapping, Memories, Step};

/// The first address of the on-chip peripheral I/O space in X and Y.
pub const PERIPHERAL_BASE: u32 = 0xff_ff80;

const MASK24: u32 = 0xff_ffff;
const MASK56: u64 = (1 << 56) - 1;

/// SR bits (manual figure 5-5).
pub mod sr {
    pub const C: u32 = 1 << 0;
    pub const V: u32 = 1 << 1;
    pub const Z: u32 = 1 << 2;
    pub const N: u32 = 1 << 3;
    pub const U: u32 = 1 << 4;
    pub const E: u32 = 1 << 5;
    pub const L: u32 = 1 << 6;
    pub const S: u32 = 1 << 7;
    pub const I0: u32 = 1 << 8;
    pub const I1: u32 = 1 << 9;
    pub const S0: u32 = 1 << 10;
    pub const S1: u32 = 1 << 11;
    /// Sixteen-bit Compatibility mode.
    pub const SC: u32 = 1 << 13;
    /// Double-Precision Multiply mode.
    pub const DM: u32 = 1 << 14;
    /// DO loop flag.
    pub const LF: u32 = 1 << 15;
    /// DO FOREVER flag.
    pub const FV: u32 = 1 << 16;
    /// Sixteen-bit Arithmetic mode.
    pub const SA: u32 = 1 << 17;
    /// Instruction cache enable.
    pub const CE: u32 = 1 << 19;
    /// Arithmetic Saturation mode.
    pub const SM: u32 = 1 << 20;
    /// Rounding mode: set selects two's-complement rounding.
    pub const RM: u32 = 1 << 21;
    pub const CP0: u32 = 1 << 22;
    pub const CP1: u32 = 1 << 23;
}

/// OMR bits used by the core.
pub mod omr {
    /// Stack extension enable.
    pub const SEN: u32 = 1 << 20;
}

/// A memory space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Space {
    X,
    Y,
    P,
}

impl Space {
    fn letter(self) -> &'static str {
        match self {
            Space::X => "x",
            Space::Y => "y",
            Space::P => "p",
        }
    }
}

/// Why the caller's [`Peripherals`] refused an access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeripheralError {
    /// Nothing is mapped at the address.
    Unmapped,
    /// The device rejected the access.
    Failed(String),
}

/// Accesses outside the internal memories and to the peripheral I/O space.
pub trait Peripherals {
    fn read(&mut self, space: Space, address: u32) -> Result<u32, PeripheralError>;
    fn write(&mut self, space: Space, address: u32, value: u32) -> Result<(), PeripheralError>;
}

/// Peripherals that map nothing: every access is [`PeripheralError::Unmapped`].
pub struct NoPeripherals;

impl Peripherals for NoPeripherals {
    fn read(&mut self, _space: Space, _address: u32) -> Result<u32, PeripheralError> {
        Err(PeripheralError::Unmapped)
    }

    fn write(&mut self, _space: Space, _address: u32, _value: u32) -> Result<(), PeripheralError> {
        Err(PeripheralError::Unmapped)
    }
}

/// An instruction that could not execute. `pc` is the instruction's address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// An encoding the manual leaves reserved, or an invalid operand.
    Reserved { pc: u32, opcode: u32 },
    /// A defined instruction, operand or mode this core does not implement.
    Unimplemented {
        pc: u32,
        opcode: u32,
        what: &'static str,
    },
    /// An access neither the internal memories nor the peripherals served.
    Bus {
        pc: u32,
        space: Space,
        address: u32,
        write: bool,
        error: PeripheralError,
    },
    /// A push onto the full 15-entry system stack (a stack error exception).
    StackOverflow { pc: u32 },
    /// A pull from the empty system stack (a stack error exception).
    StackUnderflow { pc: u32 },
    /// An operation the manual leaves undefined or unpredictable.
    Undefined {
        pc: u32,
        opcode: u32,
        what: &'static str,
    },
    /// TRAP, a taken TRAPcc or ILLEGAL: an exception, and this core has no
    /// interrupt controller to take it.
    Exception {
        pc: u32,
        opcode: u32,
        what: &'static str,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Reserved { pc, opcode } => {
                write!(f, "DSP P:${pc:06x}: reserved encoding ${opcode:06x}")
            }
            Error::Unimplemented { pc, opcode, what } => {
                write!(
                    f,
                    "DSP P:${pc:06x}: ${opcode:06x}: {what} is not implemented"
                )
            }
            Error::Bus {
                pc,
                space,
                address,
                write,
                error,
            } => write!(
                f,
                "DSP P:${pc:06x}: {} of {}:${address:06x} failed: {error:?}",
                if *write { "write" } else { "read" },
                space.letter().to_uppercase()
            ),
            Error::StackOverflow { pc } => write!(f, "DSP P:${pc:06x}: system stack overflow"),
            Error::StackUnderflow { pc } => write!(f, "DSP P:${pc:06x}: system stack underflow"),
            Error::Undefined { pc, opcode, what } => {
                write!(
                    f,
                    "DSP P:${pc:06x}: ${opcode:06x}: undefined operation: {what}"
                )
            }
            Error::Exception { pc, opcode, what } => {
                write!(
                    f,
                    "DSP P:${pc:06x}: ${opcode:06x}: {what} (no interrupt controller)"
                )
            }
        }
    }
}

impl std::error::Error for Error {}

/// A decoding failure, before the address is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Reserved,
    Unimplemented(&'static str),
}

// ---------------------------------------------------------------------------
// Operands
// ---------------------------------------------------------------------------

/// A register as the six-bit DDDDDD field names it (manual table 12-14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reg {
    X0,
    X1,
    Y0,
    Y1,
    A0,
    B0,
    A2,
    B2,
    A1,
    B1,
    A,
    B,
    R(u8),
    N(u8),
    M(u8),
    Ep,
    Vba,
    Sc,
    Sz,
    Sr,
    Omr,
    Sp,
    Ssh,
    Ssl,
    La,
    Lc,
}

impl Reg {
    /// The six-bit register field (manual tables 12-13 and 12-14).
    pub fn from_code6(code: u32) -> Option<Reg> {
        let low = (code & 7) as u8;
        Some(match code & 0x3f {
            0x04 => Reg::X0,
            0x05 => Reg::X1,
            0x06 => Reg::Y0,
            0x07 => Reg::Y1,
            0x08 => Reg::A0,
            0x09 => Reg::B0,
            0x0a => Reg::A2,
            0x0b => Reg::B2,
            0x0c => Reg::A1,
            0x0d => Reg::B1,
            0x0e => Reg::A,
            0x0f => Reg::B,
            0x10..=0x17 => Reg::R(low),
            0x18..=0x1f => Reg::N(low),
            0x20..=0x27 => Reg::M(low),
            0x2a => Reg::Ep,
            0x30 => Reg::Vba,
            0x31 => Reg::Sc,
            0x38 => Reg::Sz,
            0x39 => Reg::Sr,
            0x3a => Reg::Omr,
            0x3b => Reg::Sp,
            0x3c => Reg::Ssh,
            0x3d => Reg::Ssl,
            0x3e => Reg::La,
            0x3f => Reg::Lc,
            _ => return None,
        })
    }

    /// Five-bit register encoding 1: data ALU, address and offset registers.
    fn from_code5(code: u32) -> Option<Reg> {
        Reg::from_code6(code & 0x1f)
    }

    /// Five-bit register encoding 2: MOVEC's program controller registers.
    fn from_code5_control(code: u32) -> Option<Reg> {
        Reg::from_code6((code & 0x1f) | 0x20)
    }

    /// Four-bit DDDD encoding: data ALU registers only.
    fn from_code4(code: u32) -> Option<Reg> {
        match code & 0xf {
            0..=3 => None,
            c => Reg::from_code6(c),
        }
    }

    fn name(self) -> String {
        match self {
            Reg::X0 => "x0".into(),
            Reg::X1 => "x1".into(),
            Reg::Y0 => "y0".into(),
            Reg::Y1 => "y1".into(),
            Reg::A0 => "a0".into(),
            Reg::B0 => "b0".into(),
            Reg::A2 => "a2".into(),
            Reg::B2 => "b2".into(),
            Reg::A1 => "a1".into(),
            Reg::B1 => "b1".into(),
            Reg::A => "a".into(),
            Reg::B => "b".into(),
            Reg::R(n) => format!("r{n}"),
            Reg::N(n) => format!("n{n}"),
            Reg::M(n) => format!("m{n}"),
            Reg::Ep => "ep".into(),
            Reg::Vba => "vba".into(),
            Reg::Sc => "sc".into(),
            Reg::Sz => "sz".into(),
            Reg::Sr => "sr".into(),
            Reg::Omr => "omr".into(),
            Reg::Sp => "sp".into(),
            Reg::Ssh => "ssh".into(),
            Reg::Ssl => "ssl".into(),
            Reg::La => "la".into(),
            Reg::Lc => "lc".into(),
        }
    }

    /// Whether the register is part of accumulator `acc` (0 = A, 1 = B).
    fn in_acc(self, acc: u8) -> bool {
        match self {
            Reg::A | Reg::A0 | Reg::A1 | Reg::A2 => acc == 0,
            Reg::B | Reg::B0 | Reg::B1 | Reg::B2 => acc == 1,
            _ => false,
        }
    }
}

/// An effective address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ea {
    /// (Rn)-Nn
    PostDecN(u8),
    /// (Rn)+Nn
    PostIncN(u8),
    /// (Rn)-
    PostDec(u8),
    /// (Rn)+
    PostInc(u8),
    /// (Rn)
    Plain(u8),
    /// (Rn+Nn)
    IndexN(u8),
    /// -(Rn)
    PreDec(u8),
    /// A long absolute address in the extension word.
    Absolute(u32),
    /// Long immediate data in the extension word.
    Immediate(u32),
    /// Absolute short address aa (0..63).
    Short(u32),
    /// I/O short address pp ($FFFFC0..) or qq ($FFFF80..), as a full address.
    Io(u32),
    /// (Rn + displacement), displacement short (7-bit) or long (24-bit).
    Disp(u8, i32),
}

impl Ea {
    /// The six-bit MMMRRR field; `next` is the extension word.
    fn decode6(field: u32, next: u32) -> Option<(Ea, u32)> {
        let r = (field & 7) as u8;
        Some(match (field >> 3) & 7 {
            0 => (Ea::PostDecN(r), 0),
            1 => (Ea::PostIncN(r), 0),
            2 => (Ea::PostDec(r), 0),
            3 => (Ea::PostInc(r), 0),
            4 => (Ea::Plain(r), 0),
            5 => (Ea::IndexN(r), 0),
            7 => (Ea::PreDec(r), 0),
            _ => match r {
                0 => (Ea::Absolute(next & MASK24), 1),
                4 => (Ea::Immediate(next & MASK24), 1),
                _ => return None,
            },
        })
    }

    /// The five-bit MMRRR field of effective addressing mode encoding 4
    /// (U, LUA): (Rn)-Nn, (Rn)+Nn, (Rn)-, (Rn)+.
    fn decode5(field: u32) -> Ea {
        let r = (field & 7) as u8;
        match (field >> 3) & 3 {
            0 => Ea::PostDecN(r),
            1 => Ea::PostIncN(r),
            2 => Ea::PostDec(r),
            _ => Ea::PostInc(r),
        }
    }

    /// The X:Y: move modes: MM selects (Rn), (Rn)+Nn, (Rn)-, (Rn)+.
    fn decode_xy(mode: u32, r: u8) -> Ea {
        match mode & 3 {
            0 => Ea::Plain(r),
            1 => Ea::PostIncN(r),
            2 => Ea::PostDec(r),
            _ => Ea::PostInc(r),
        }
    }

    fn uses_extension(self) -> bool {
        matches!(self, Ea::Absolute(_) | Ea::Immediate(_))
    }

    fn text(self) -> String {
        match self {
            Ea::PostDecN(r) => format!("(r{r})-n{r}"),
            Ea::PostIncN(r) => format!("(r{r})+n{r}"),
            Ea::PostDec(r) => format!("(r{r})-"),
            Ea::PostInc(r) => format!("(r{r})+"),
            Ea::Plain(r) => format!("(r{r})"),
            Ea::IndexN(r) => format!("(r{r}+n{r})"),
            Ea::PreDec(r) => format!("-(r{r})"),
            Ea::Absolute(a) => format!(">${a:x}"),
            Ea::Immediate(v) => format!("#>${v:x}"),
            Ea::Short(a) => format!("<${a:x}"),
            Ea::Io(a) => format!("<<${a:x}"),
            Ea::Disp(r, d) => {
                if d < 0 {
                    format!("(r{r}-${:x})", -d)
                } else {
                    format!("(r{r}+${d:x})")
                }
            }
        }
    }
}

/// A non-parallel instruction operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    Reg(Reg),
    Mem(Space, Ea),
    /// Immediate data, already positioned as the instruction defines it.
    Imm(u32),
}

impl Operand {
    fn text(self) -> String {
        match self {
            Operand::Reg(r) => r.name(),
            Operand::Mem(space, Ea::Immediate(v)) if space != Space::P => format!("#>${v:x}"),
            Operand::Mem(space, ea) => format!("{}:{}", space.letter(), ea.text()),
            Operand::Imm(v) => format!("#${v:x}"),
        }
    }
}

/// A data ALU source operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    /// The accumulator that is not the destination.
    Other,
    /// X1:X0 as a 48-bit long word.
    X,
    /// Y1:Y0 as a 48-bit long word.
    Y,
    X0,
    Y0,
    X1,
    Y1,
}

impl Src {
    fn text(self, d: u8) -> &'static str {
        match self {
            Src::Other => {
                if d == 0 {
                    "b"
                } else {
                    "a"
                }
            }
            Src::X => "x",
            Src::Y => "y",
            Src::X0 => "x0",
            Src::Y0 => "y0",
            Src::X1 => "x1",
            Src::Y1 => "y1",
        }
    }

    /// The three-bit JJJ/ggg field: 000 the other accumulator, 1xx X0, Y0, X1, Y1.
    fn from_jjj(field: u32) -> Option<Src> {
        Some(match field & 7 {
            0 => Src::Other,
            4 => Src::X0,
            5 => Src::Y0,
            6 => Src::X1,
            7 => Src::Y1,
            _ => return None,
        })
    }

    /// The two-bit JJ field: X0, Y0, X1, Y1.
    fn from_jj(field: u32) -> Src {
        match field & 3 {
            0 => Src::X0,
            1 => Src::Y0,
            2 => Src::X1,
            _ => Src::Y1,
        }
    }
}

/// A data ALU operation that can carry a parallel move (the low byte).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AluOp {
    Move,
    Tfr(Src),
    Addr,
    Tst,
    Cmp(Src),
    Subr,
    Cmpm(Src),
    Add(Src),
    Rnd,
    Addl,
    Clr,
    Sub(Src),
    Max,
    Maxm,
    Subl,
    Not,
    Asr,
    Lsr,
    Abs,
    Ror,
    Asl,
    Lsl,
    Neg,
    Rol,
    Adc(Src),
    Sbc(Src),
    Or(Src),
    Eor(Src),
    And(Src),
    /// MPY, MPYR, MAC, MACR.
    Mul {
        s1: Src,
        s2: Src,
        negate: bool,
        accumulate: bool,
        round: bool,
    },
}

/// The data ALU part of a parallel instruction; `d` is the destination
/// accumulator (0 = A, 1 = B).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alu {
    pub op: AluOp,
    pub d: u8,
}

impl Alu {
    /// Decodes the low byte (manual 12.5.2).
    fn decode(byte: u32) -> Option<Alu> {
        let d = ((byte >> 3) & 1) as u8;
        if byte & 0x80 != 0 {
            let (s1, s2) = match (byte >> 4) & 7 {
                0 => (Src::X0, Src::X0),
                1 => (Src::Y0, Src::Y0),
                2 => (Src::X1, Src::X0),
                3 => (Src::Y1, Src::Y0),
                4 => (Src::X0, Src::Y1),
                5 => (Src::Y0, Src::X0),
                6 => (Src::X1, Src::Y0),
                _ => (Src::Y1, Src::X1),
            };
            let op = AluOp::Mul {
                s1,
                s2,
                negate: byte & 4 != 0,
                accumulate: byte & 2 != 0,
                round: byte & 1 != 0,
            };
            return Some(Alu { op, d });
        }
        let jjj = (byte >> 4) & 7;
        let kkk = byte & 7;
        let op = match jjj {
            0 => match kkk {
                0 if d == 0 => AluOp::Move,
                1 => AluOp::Tfr(Src::Other),
                2 => AluOp::Addr,
                3 => AluOp::Tst,
                5 => AluOp::Cmp(Src::Other),
                6 => AluOp::Subr,
                7 => AluOp::Cmpm(Src::Other),
                _ => return None,
            },
            1 => match kkk {
                0 => AluOp::Add(Src::Other),
                1 => AluOp::Rnd,
                2 => AluOp::Addl,
                3 => AluOp::Clr,
                4 => AluOp::Sub(Src::Other),
                5 => {
                    if d == 1 {
                        AluOp::Max
                    } else {
                        AluOp::Maxm
                    }
                }
                6 => AluOp::Subl,
                _ => AluOp::Not,
            },
            2 | 3 => {
                let long = if jjj == 2 { Src::X } else { Src::Y };
                match (kkk, jjj) {
                    (0, _) => AluOp::Add(long),
                    (1, _) => AluOp::Adc(long),
                    (4, _) => AluOp::Sub(long),
                    (5, _) => AluOp::Sbc(long),
                    (2, 2) => AluOp::Asr,
                    (3, 2) => AluOp::Lsr,
                    (6, 2) => AluOp::Abs,
                    (7, 2) => AluOp::Ror,
                    (2, _) => AluOp::Asl,
                    (3, _) => AluOp::Lsl,
                    (6, _) => AluOp::Neg,
                    _ => AluOp::Rol,
                }
            }
            _ => {
                let s = match jjj {
                    4 => Src::X0,
                    5 => Src::Y0,
                    6 => Src::X1,
                    _ => Src::Y1,
                };
                match kkk {
                    0 => AluOp::Add(s),
                    1 => AluOp::Tfr(s),
                    2 => AluOp::Or(s),
                    3 => AluOp::Eor(s),
                    4 => AluOp::Sub(s),
                    5 => AluOp::Cmp(s),
                    6 => AluOp::And(s),
                    _ => AluOp::Cmpm(s),
                }
            }
        };
        Some(Alu { op, d })
    }

    fn text(self) -> String {
        let d = self.d;
        let acc = if d == 0 { "a" } else { "b" };
        let other = if d == 0 { "b" } else { "a" };
        let two = |m: &str, s: Src| format!("{m} {},{acc}", s.text(d));
        match self.op {
            AluOp::Move => "move".into(),
            AluOp::Tfr(s) => two("tfr", s),
            AluOp::Addr => format!("addr {other},{acc}"),
            AluOp::Tst => format!("tst {acc}"),
            AluOp::Cmp(s) => two("cmp", s),
            AluOp::Subr => format!("subr {other},{acc}"),
            AluOp::Cmpm(s) => two("cmpm", s),
            AluOp::Add(s) => two("add", s),
            AluOp::Rnd => format!("rnd {acc}"),
            AluOp::Addl => format!("addl {other},{acc}"),
            AluOp::Clr => format!("clr {acc}"),
            AluOp::Sub(s) => two("sub", s),
            AluOp::Max => "max a,b".into(),
            AluOp::Maxm => "maxm a,b".into(),
            AluOp::Subl => format!("subl {other},{acc}"),
            AluOp::Not => format!("not {acc}"),
            AluOp::Asr => format!("asr {acc}"),
            AluOp::Lsr => format!("lsr {acc}"),
            AluOp::Abs => format!("abs {acc}"),
            AluOp::Ror => format!("ror {acc}"),
            AluOp::Asl => format!("asl {acc}"),
            AluOp::Lsl => format!("lsl {acc}"),
            AluOp::Neg => format!("neg {acc}"),
            AluOp::Rol => format!("rol {acc}"),
            AluOp::Adc(s) => two("adc", s),
            AluOp::Sbc(s) => two("sbc", s),
            AluOp::Or(s) => two("or", s),
            AluOp::Eor(s) => two("eor", s),
            AluOp::And(s) => two("and", s),
            AluOp::Mul {
                s1,
                s2,
                negate,
                accumulate,
                round,
            } => {
                let m = match (accumulate, round) {
                    (false, false) => "mpy",
                    (false, true) => "mpyr",
                    (true, false) => "mac",
                    (true, true) => "macr",
                };
                let sign = if negate { "-" } else { "" };
                format!("{m} {sign}{},{},{acc}", s1.text(d), s2.text(d))
            }
        }
    }
}

/// A long (48-bit) register pair for L: moves (manual table 12-15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LongReg {
    A10,
    B10,
    X,
    Y,
    A,
    B,
    Ab,
    Ba,
}

impl LongReg {
    fn from_code(code: u32) -> LongReg {
        match code & 7 {
            0 => LongReg::A10,
            1 => LongReg::B10,
            2 => LongReg::X,
            3 => LongReg::Y,
            4 => LongReg::A,
            5 => LongReg::B,
            6 => LongReg::Ab,
            _ => LongReg::Ba,
        }
    }

    fn name(self) -> &'static str {
        match self {
            LongReg::A10 => "a10",
            LongReg::B10 => "b10",
            LongReg::X => "x",
            LongReg::Y => "y",
            LongReg::A => "a",
            LongReg::B => "b",
            LongReg::Ab => "ab",
            LongReg::Ba => "ba",
        }
    }

    fn writes_acc(self, acc: u8) -> bool {
        match self {
            LongReg::A10 | LongReg::A => acc == 0,
            LongReg::B10 | LongReg::B => acc == 1,
            LongReg::Ab | LongReg::Ba => true,
            LongReg::X | LongReg::Y => false,
        }
    }
}

/// The parallel data move field (manual 13, "parallel move descriptions").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PMove {
    None,
    /// #xx,D
    Imm {
        value: u32,
        dst: Reg,
    },
    /// S,D
    Reg {
        src: Reg,
        dst: Reg,
    },
    /// Address register update.
    Update(Ea),
    /// X: or Y: memory; `load` moves memory (or immediate data) to the register.
    Mem {
        space: Space,
        ea: Ea,
        reg: Reg,
        load: bool,
    },
    /// L: memory.
    Long {
        ea: Ea,
        reg: LongReg,
        load: bool,
    },
    /// X:R class I: X:ea <-> `reg`, and accumulator `s2` to `d2` (Y0/Y1).
    XrI {
        ea: Ea,
        reg: Reg,
        load: bool,
        s2: u8,
        d2: Reg,
    },
    /// R:Y class I: accumulator `s1` to `d1` (X0/X1), and `reg` <-> Y:ea.
    RyI {
        s1: u8,
        d1: Reg,
        ea: Ea,
        reg: Reg,
        load: bool,
    },
    /// X:R class II: accumulator to X:ea, X0 to the accumulator.
    XrII {
        ea: Ea,
        acc: u8,
    },
    /// R:Y class II: Y0 to the accumulator, accumulator to Y:ea.
    RyII {
        ea: Ea,
        acc: u8,
    },
    /// X: Y: dual move.
    Xy {
        x_ea: Ea,
        x_reg: Reg,
        x_load: bool,
        y_ea: Ea,
        y_reg: Reg,
        y_load: bool,
    },
}

impl PMove {
    fn text(self) -> String {
        let acc = |a: u8| if a == 0 { "a" } else { "b" };
        let mem = |space: Space, ea: Ea| match ea {
            Ea::Immediate(v) => format!("#>${v:x}"),
            _ => format!("{}:{}", space.letter(), ea.text()),
        };
        let pair = |m: String, r: Reg, load: bool| {
            if load {
                format!("{m},{}", r.name())
            } else {
                format!("{},{m}", r.name())
            }
        };
        match self {
            PMove::None => String::new(),
            PMove::Imm { value, dst } => format!("#${value:x},{}", dst.name()),
            PMove::Reg { src, dst } => format!("{},{}", src.name(), dst.name()),
            PMove::Update(ea) => ea.text(),
            PMove::Mem {
                space,
                ea,
                reg,
                load,
            } => pair(mem(space, ea), reg, load),
            PMove::Long { ea, reg, load } => {
                let m = format!("l:{}", ea.text());
                if load {
                    format!("{m},{}", reg.name())
                } else {
                    format!("{},{m}", reg.name())
                }
            }
            PMove::XrI {
                ea,
                reg,
                load,
                s2,
                d2,
            } => format!(
                "{} {},{}",
                pair(mem(Space::X, ea), reg, load),
                acc(s2),
                d2.name()
            ),
            PMove::RyI {
                s1,
                d1,
                ea,
                reg,
                load,
            } => format!(
                "{},{} {}",
                acc(s1),
                d1.name(),
                pair(mem(Space::Y, ea), reg, load)
            ),
            PMove::XrII { ea, acc: a } => format!("{},x:{} x0,{}", acc(a), ea.text(), acc(a)),
            PMove::RyII { ea, acc: a } => format!("y0,{} {},y:{}", acc(a), acc(a), ea.text()),
            PMove::Xy {
                x_ea,
                x_reg,
                x_load,
                y_ea,
                y_reg,
                y_load,
            } => format!(
                "{} {}",
                pair(mem(Space::X, x_ea), x_reg, x_load),
                pair(mem(Space::Y, y_ea), y_reg, y_load)
            ),
        }
    }

    /// Whether the move writes any part of accumulator `acc`.
    fn writes_acc(self, acc: u8) -> bool {
        match self {
            PMove::None | PMove::Update(_) => false,
            PMove::Imm { dst, .. } | PMove::Reg { dst, .. } => dst.in_acc(acc),
            PMove::Mem { reg, load, .. } => load && reg.in_acc(acc),
            PMove::Long { reg, load, .. } => load && reg.writes_acc(acc),
            PMove::XrI { reg, load, .. } => load && reg.in_acc(acc),
            PMove::RyI { reg, load, .. } => load && reg.in_acc(acc),
            PMove::XrII { acc: a, .. } | PMove::RyII { acc: a, .. } => a == acc,
            PMove::Xy {
                x_reg,
                x_load,
                y_reg,
                y_load,
                ..
            } => (x_load && x_reg.in_acc(acc)) || (y_load && y_reg.in_acc(acc)),
        }
    }
}

/// The shift instructions with a count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShiftKind {
    Asl,
    Asr,
    Lsl,
    Lsr,
}

/// The bit manipulation instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitOp {
    Clr,
    Set,
    Chg,
    Tst,
}

/// The ALU instructions with immediate data and no parallel move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImmOp {
    Add,
    Sub,
    Cmp,
    And,
    Or,
    Eor,
}

/// Signedness of a mixed multiply's operands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signs {
    /// Both signed.
    Ss,
    /// First signed, second unsigned.
    Su,
    /// Both unsigned.
    Uu,
}

/// The control operand of EXTRACT, EXTRACTU and INSERT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Reg(Reg),
    Imm(u32),
}

/// Where a jump goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// An absolute address (short, long or the ea's absolute word).
    Abs(u32),
    /// The effective address an addressing mode computes.
    Ea(Ea),
    /// PC-relative displacement.
    Rel(i32),
    /// PC + Rn.
    RelReg(u8),
}

/// The loop count of DO, DOR and REP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    Imm(u32),
    Op(Operand),
    Forever,
}

/// Program cache control instructions (MCPX execution is not modelled).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheOp {
    Pflush,
    Pflushun,
    Pfree,
    Plock(Ea),
    Punlock(Ea),
    Plockr(i32),
    Punlockr(i32),
}

/// A decoded instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// A data ALU operation with a parallel move.
    Parallel {
        alu: Alu,
        mv: PMove,
    },
    /// IFcc / IFcc.U: the ALU operation runs if the condition holds.
    If {
        alu: Alu,
        cc: u8,
        update: bool,
    },
    /// ADD/SUB/CMP/AND/OR/EOR with short (#xx) or long (#xxxx) data.
    AluImm {
        op: ImmOp,
        value: u32,
        d: u8,
        long: bool,
    },
    /// MPY/MPYR/MAC/MACR (+-)S,#n,D.
    MulShift {
        s: Src,
        n: u32,
        d: u8,
        negate: bool,
        accumulate: bool,
        round: bool,
    },
    /// MPYI/MPYRI/MACI/MACRI (+-)#xxxx,S,D.
    MulImm {
        imm: u32,
        s: Src,
        d: u8,
        negate: bool,
        accumulate: bool,
        round: bool,
    },
    /// MPYsu/uu, MACsu/uu, DMACss/su/uu.
    MulMixed {
        s1: Src,
        s2: Src,
        d: u8,
        negate: bool,
        accumulate: bool,
        shift: bool,
        signs: Signs,
    },
    Div {
        s: Src,
        d: u8,
    },
    Norm {
        r: u8,
        d: u8,
    },
    /// ASL/ASR #ii,S2,D, LSL/LSR #ii,D.
    ShiftImm {
        kind: ShiftKind,
        amount: u32,
        s: u8,
        d: u8,
    },
    /// ASL/ASR S1,S2,D, LSL/LSR S,D.
    ShiftReg {
        kind: ShiftKind,
        ctrl: Reg,
        s: u8,
        d: u8,
    },
    Clb {
        s: u8,
        d: u8,
    },
    Normf {
        ctrl: Reg,
        d: u8,
    },
    Cmpu {
        s: Src,
        d: u8,
    },
    Extract {
        unsigned: bool,
        ctrl: Control,
        s: u8,
        d: u8,
    },
    Insert {
        ctrl: Control,
        src: Reg,
        d: u8,
    },
    Merge {
        src: Reg,
        d: u8,
    },
    Inc(u8),
    Dec(u8),
    /// Tcc: optional data ALU transfer and optional address register transfer.
    Tcc {
        cc: u8,
        alu: Option<(Src, u8)>,
        agu: Option<(u8, u8)>,
    },
    /// ANDI/ORI on MR (0), CCR (1), COM (2), EOM (3).
    LogicImm {
        or: bool,
        imm: u32,
        target: u8,
    },
    /// MOVE, MOVEC, MOVEM, MOVEP without a data ALU operation.
    Move {
        src: Operand,
        dst: Operand,
    },
    Bit {
        op: BitOp,
        bit: u32,
        target: Operand,
    },
    /// JCLR/JSET/JSCLR/JSSET.
    JumpBit {
        set: bool,
        sub: bool,
        bit: u32,
        target: Operand,
        dest: u32,
    },
    /// BRCLR/BRSET/BSCLR/BSSET.
    BranchBit {
        set: bool,
        sub: bool,
        bit: u32,
        target: Operand,
        disp: i32,
    },
    /// JMP/Jcc/JSR/JScc/BRA/Bcc/BSR/BScc.
    Jump {
        cc: Option<u8>,
        sub: bool,
        target: Target,
    },
    /// DO/DOR/DO FOREVER/DOR FOREVER; `end` is LA (absolute) or LA - PC.
    Do {
        count: Count,
        end: Target,
    },
    Rep {
        count: Count,
    },
    Enddo,
    Brk(u8),
    Rts,
    Rti,
    Nop,
    Illegal,
    Trap,
    TrapCc(u8),
    Debug,
    DebugCc(u8),
    Wait,
    Stop,
    Reset,
    Cache(CacheOp),
    /// LUA ea,D: the updated address without updating Rn.
    Lua {
        ea: Ea,
        dst: Reg,
    },
    /// LUA (Rn+aa),D.
    LuaDisp {
        r: u8,
        disp: i32,
        dst: Reg,
    },
    /// LRA Rn,D or LRA xxxx,D.
    Lra {
        target: Target,
        dst: Reg,
    },
    /// VSL S,i,L:ea.
    Vsl {
        s: u8,
        bit: u32,
        ea: Ea,
    },
}

/// A decoded instruction and its length in words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insn {
    pub op: Op,
    pub words: u32,
}

impl fmt::Display for Insn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.op {
            Op::Parallel { alu, mv } => {
                let movement = mv.text();
                write!(
                    f,
                    "{}{}{}",
                    alu.text(),
                    if movement.is_empty() { "" } else { "  " },
                    movement
                )
            }
            Op::Move { src, dst } => write!(f, "move {},{}", src.text(), dst.text()),
            Op::Nop => write!(f, "nop"),
            Op::Rts => write!(f, "rts"),
            Op::Rti => write!(f, "rti"),
            Op::Stop => write!(f, "stop"),
            Op::Wait => write!(f, "wait"),
            // Less common encodings keep their typed operands in the
            // diagnostic listing rather than inventing assembler syntax.
            op => write!(f, "{op:?}"),
        }
    }
}

pub const CONDITIONS: [&str; 16] = [
    "cc", "ge", "ne", "pl", "nn", "ec", "lc", "gt", "cs", "lt", "eq", "mi", "nr", "es", "ls", "le",
];

fn bits(word: u32, hi: u32, lo: u32) -> u32 {
    (word >> lo) & ((1 << (hi - lo + 1)) - 1)
}

fn sext(value: u32, width: u32) -> i32 {
    let shift = 32 - width;
    ((value << shift) as i32) >> shift
}

fn space_bit(bit: u32) -> Space {
    if bit == 0 { Space::X } else { Space::Y }
}

const RESERVED: DecodeError = DecodeError::Reserved;

/// Decodes the instruction `word`; `next` is the word after it (used only
/// when the instruction has an extension word).
pub fn decode(word: u32, next: u32) -> Result<Insn, DecodeError> {
    let word = word & MASK24;
    let next = next & MASK24;
    let one = |op| Ok(Insn { op, words: 1 });
    let two = |op| Ok(Insn { op, words: 2 });
    if word >= 0x10_0000 || bits(word, 23, 17) == 0b0000100 && word & 0x4000 == 0 {
        return decode_parallel(word, next);
    }
    let top = word >> 16;
    let mid = bits(word, 15, 8);
    let low = word & 0xff;
    match top {
        0x00 => {
            if low & 0xfc == 0xb8 || low & 0xfc == 0xf8 {
                return one(Op::LogicImm {
                    or: low & 0x40 != 0,
                    imm: mid,
                    target: (low & 3) as u8,
                });
            }
            if mid & 0x80 != 0 {
                // MOVEP P:ea <-> [X or Y]:qq.
                if low & 0x80 != 0 {
                    return Err(RESERVED);
                }
                let (ea, ext) = Ea::decode6(bits(word, 13, 8), next).ok_or(RESERVED)?;
                let io = Operand::Mem(
                    space_bit(bits(word, 6, 6)),
                    Ea::Io(0xff_ff80 + (low & 0x3f)),
                );
                let p = Operand::Mem(Space::P, ea);
                let (src, dst) = if word & 0x4000 != 0 { (p, io) } else { (io, p) };
                return Ok(Insn {
                    op: Op::Move { src, dst },
                    words: 1 + ext,
                });
            }
            let cc = (low & 0xf) as u8;
            match (mid, low) {
                (0x00, 0x00) => one(Op::Nop),
                (0x00, 0x01) => one(Op::Cache(CacheOp::Pflushun)),
                (0x00, 0x02) => one(Op::Cache(CacheOp::Pfree)),
                (0x00, 0x03) => one(Op::Cache(CacheOp::Pflush)),
                (0x00, 0x04) => one(Op::Rti),
                (0x00, 0x05) => one(Op::Illegal),
                (0x00, 0x06) => one(Op::Trap),
                (0x00, 0x08 | 0x09) => one(Op::Inc((low & 1) as u8)),
                (0x00, 0x0a | 0x0b) => one(Op::Dec((low & 1) as u8)),
                (0x00, 0x0c) => one(Op::Rts),
                (0x00, 0x0e) => two(Op::Cache(CacheOp::Punlockr(sext(next, 24)))),
                (0x00, 0x0f) => two(Op::Cache(CacheOp::Plockr(sext(next, 24)))),
                (0x00, 0x10..=0x1f) => one(Op::TrapCc(cc)),
                (0x00, 0x84) => one(Op::Reset),
                (0x00, 0x86) => one(Op::Wait),
                (0x00, 0x87) => one(Op::Stop),
                (0x00, 0x8c) => one(Op::Enddo),
                (0x02, 0x00) => one(Op::Debug),
                (0x02, 0x02) => two(Op::Do {
                    count: Count::Forever,
                    end: Target::Rel(sext(next, 24)),
                }),
                (0x02, 0x03) => two(Op::Do {
                    count: Count::Forever,
                    end: Target::Abs(next),
                }),
                (0x02, 0x10..=0x1f) => one(Op::Brk(cc)),
                (0x03, 0x00..=0x0f) => one(Op::DebugCc(cc)),
                _ => Err(RESERVED),
            }
        }
        0x01 => decode_01(word, next),
        0x02 | 0x03 => {
            if low & 0x80 != 0 {
                // MOVE X/Y:(Rn+xxx) <-> DDDD.
                let disp = sext((bits(word, 16, 11) << 1) | bits(word, 6, 6), 7);
                let r = bits(word, 10, 8) as u8;
                let reg = Reg::from_code4(low & 0xf).ok_or(RESERVED)?;
                let mem = Operand::Mem(space_bit(bits(word, 5, 5)), Ea::Disp(r, disp));
                let (src, dst) = if word & 0x10 != 0 {
                    (mem, Operand::Reg(reg))
                } else {
                    (Operand::Reg(reg), mem)
                };
                return one(Op::Move { src, dst });
            }
            let cc = bits(word, 15, 12) as u8;
            let ttt = bits(word, 10, 8) as u8;
            let tt2 = (low & 7) as u8;
            if top == 0x03 {
                if word & 0x800 != 0 || low & 0x80 != 0 {
                    return Err(RESERVED);
                }
                let s = Src::from_jjj(bits(word, 6, 4)).ok_or(RESERVED)?;
                return one(Op::Tcc {
                    cc,
                    alu: Some((s, bits(word, 3, 3) as u8)),
                    agu: Some((ttt, tt2)),
                });
            }
            if word & 0x800 != 0 {
                if low & 0xf8 != 0 {
                    return Err(RESERVED);
                }
                return one(Op::Tcc {
                    cc,
                    alu: None,
                    agu: Some((ttt, tt2)),
                });
            }
            if ttt != 0 || low & 0x87 != 0 {
                return Err(RESERVED);
            }
            let s = Src::from_jjj(bits(word, 6, 4)).ok_or(RESERVED)?;
            one(Op::Tcc {
                cc,
                alu: Some((s, bits(word, 3, 3) as u8)),
                agu: None,
            })
        }
        0x04 => decode_04(word, next),
        0x05 => {
            if low & 0x20 != 0 {
                let dst = Reg::from_code5_control(low).ok_or(RESERVED)?;
                if low & 0x80 != 0 {
                    if low & 0x40 != 0 {
                        return Err(RESERVED);
                    }
                    return one(Op::Move {
                        src: Operand::Imm(mid),
                        dst: Operand::Reg(dst),
                    });
                }
                let space = space_bit(bits(word, 6, 6));
                let (ea, ext) = if word & 0x4000 != 0 {
                    Ea::decode6(bits(word, 13, 8), next).ok_or(RESERVED)?
                } else {
                    (Ea::Short(bits(word, 13, 8)), 0)
                };
                let mem = Operand::Mem(space, ea);
                let (src, dst) = if word & 0x8000 != 0 {
                    (mem, Operand::Reg(dst))
                } else {
                    if matches!(ea, Ea::Immediate(_)) {
                        return Err(RESERVED);
                    }
                    (Operand::Reg(dst), mem)
                };
                return Ok(Insn {
                    op: Op::Move { src, dst },
                    words: 1 + ext,
                });
            }
            let disp = sext((bits(word, 9, 6) << 5) | bits(word, 4, 0), 9);
            let sub = word & 0x400 == 0;
            if word & 0x800 != 0 {
                if bits(word, 15, 12) != 0 {
                    return Err(RESERVED);
                }
                one(Op::Jump {
                    cc: None,
                    sub,
                    target: Target::Rel(disp),
                })
            } else {
                one(Op::Jump {
                    cc: Some(bits(word, 15, 12) as u8),
                    sub,
                    target: Target::Rel(disp),
                })
            }
        }
        0x06 => {
            let kind = bits(word, 5, 4);
            let count = if low & 0x80 != 0 {
                if low & 0x40 != 0 {
                    return Err(RESERVED);
                }
                Count::Imm((bits(word, 3, 0) << 8) | mid)
            } else {
                if low & 0xf != 0 {
                    return Err(RESERVED);
                }
                let space = space_bit(bits(word, 6, 6));
                match bits(word, 15, 14) {
                    0 => Count::Op(Operand::Mem(space, Ea::Short(bits(word, 13, 8)))),
                    1 => {
                        let (ea, _) = Ea::decode6(bits(word, 13, 8), 0).ok_or(RESERVED)?;
                        if ea.uses_extension() {
                            return Err(RESERVED);
                        }
                        Count::Op(Operand::Mem(space, ea))
                    }
                    3 => {
                        if low & 0x40 != 0 {
                            return Err(RESERVED);
                        }
                        Count::Op(Operand::Reg(
                            Reg::from_code6(bits(word, 13, 8)).ok_or(RESERVED)?,
                        ))
                    }
                    _ => return Err(RESERVED),
                }
            };
            match kind {
                0 => two(Op::Do {
                    count,
                    end: Target::Abs(next),
                }),
                1 => two(Op::Do {
                    count,
                    end: Target::Rel(sext(next, 24)),
                }),
                2 => one(Op::Rep { count }),
                _ => Err(RESERVED),
            }
        }
        0x07 => {
            let load = word & 0x8000 != 0;
            if word & 0x4000 != 0 {
                let (ea, ext) = Ea::decode6(bits(word, 13, 8), next).ok_or(RESERVED)?;
                if low & 0x80 != 0 {
                    // MOVEM ea.
                    if low & 0x40 != 0 {
                        return Err(RESERVED);
                    }
                    let reg = Reg::from_code6(low & 0x3f).ok_or(RESERVED)?;
                    if matches!(ea, Ea::Immediate(_)) {
                        return Err(RESERVED);
                    }
                    let mem = Operand::Mem(Space::P, ea);
                    let (src, dst) = if load {
                        (mem, Operand::Reg(reg))
                    } else {
                        (Operand::Reg(reg), mem)
                    };
                    return Ok(Insn {
                        op: Op::Move { src, dst },
                        words: 1 + ext,
                    });
                }
                // MOVEP X:qq <-> [X or Y]:ea.
                let io = Operand::Mem(Space::X, Ea::Io(0xff_ff80 + (low & 0x3f)));
                return movep_ea(io, space_bit(bits(word, 6, 6)), ea, ext, load);
            }
            if low & 0x80 != 0 {
                // MOVEP Y:qq <-> [X or Y]:ea.
                let (ea, ext) = Ea::decode6(bits(word, 13, 8), next).ok_or(RESERVED)?;
                let io = Operand::Mem(Space::Y, Ea::Io(0xff_ff80 + (low & 0x3f)));
                return movep_ea(io, space_bit(bits(word, 6, 6)), ea, ext, load);
            }
            if low & 0x40 != 0 {
                return Err(RESERVED);
            }
            let reg = Reg::from_code6(low & 0x3f).ok_or(RESERVED)?;
            let mem = Operand::Mem(Space::P, Ea::Short(bits(word, 13, 8)));
            let (src, dst) = if load {
                (mem, Operand::Reg(reg))
            } else {
                (Operand::Reg(reg), mem)
            };
            one(Op::Move { src, dst })
        }
        0x08 | 0x09 => {
            // MOVEP [X or Y]:pp (bit 14 set; clear is the class II parallel move).
            let io = Operand::Mem(space_bit(top & 1), Ea::Io(0xff_ffc0 + (low & 0x3f)));
            let load = word & 0x8000 != 0;
            match bits(word, 7, 6) {
                0 => {
                    let reg = Operand::Reg(Reg::from_code6(bits(word, 13, 8)).ok_or(RESERVED)?);
                    let (src, dst) = if load { (reg, io) } else { (io, reg) };
                    one(Op::Move { src, dst })
                }
                1 => {
                    let (ea, ext) = Ea::decode6(bits(word, 13, 8), next).ok_or(RESERVED)?;
                    movep_ea(io, Space::P, ea, ext, load)
                }
                s => {
                    let (ea, ext) = Ea::decode6(bits(word, 13, 8), next).ok_or(RESERVED)?;
                    movep_ea(io, space_bit(s & 1), ea, ext, load)
                }
            }
        }
        0x0a | 0x0b => decode_0a(word, next),
        0x0c => decode_0c(word, next),
        0x0d => {
            if bits(word, 15, 12) == 0 {
                return one(Op::Jump {
                    cc: None,
                    sub: true,
                    target: Target::Abs(word & 0xfff),
                });
            }
            if mid == 0x10 || mid & 0xf8 == 0x18 {
                let target = if mid == 0x10 {
                    Target::Rel(sext(next, 24))
                } else {
                    Target::RelReg((mid & 7) as u8)
                };
                let words = if mid == 0x10 { 2 } else { 1 };
                let cc = (low & 0xf) as u8;
                let op = match low & 0xf0 {
                    0x40 => Op::Jump {
                        cc: Some(cc),
                        sub: false,
                        target,
                    },
                    0x00 => Op::Jump {
                        cc: Some(cc),
                        sub: true,
                        target,
                    },
                    0xc0 if cc == 0 => Op::Jump {
                        cc: None,
                        sub: false,
                        target,
                    },
                    0x80 if cc == 0 => Op::Jump {
                        cc: None,
                        sub: true,
                        target,
                    },
                    _ => return Err(RESERVED),
                };
                return Ok(Insn { op, words });
            }
            decode_branch_bit(word, next, true)
        }
        0x0e | 0x0f => one(Op::Jump {
            cc: Some(bits(word, 15, 12) as u8),
            sub: top == 0x0f,
            target: Target::Abs(word & 0xfff),
        }),
        _ => Err(RESERVED),
    }
}

fn movep_ea(
    io: Operand,
    space: Space,
    ea: Ea,
    ext: u32,
    load_io: bool,
) -> Result<Insn, DecodeError> {
    // W set: the peripheral is written (ea -> pp/qq); clear: it is read.
    let mem = Operand::Mem(space, ea);
    let (src, dst) = if load_io {
        (mem, io)
    } else {
        if matches!(ea, Ea::Immediate(_)) {
            return Err(RESERVED);
        }
        (io, mem)
    };
    Ok(Insn {
        op: Op::Move { src, dst },
        words: 1 + ext,
    })
}

fn decode_parallel(word: u32, next: u32) -> Result<Insn, DecodeError> {
    let alu = Alu::decode(word & 0xff).ok_or(RESERVED)?;
    let mut words = 1;
    let mut ea6 = |field: u32| -> Result<Ea, DecodeError> {
        let (ea, ext) = Ea::decode6(field, next).ok_or(RESERVED)?;
        words += ext;
        Ok(ea)
    };
    let load = word & 0x8000 != 0;
    let mv = if word & 0x80_0000 != 0 {
        // X: Y: 1wmmeeff WrrMMRRR.
        let x_r = bits(word, 10, 8) as u8;
        let y_r = (bits(word, 14, 13) as u8) | if x_r >= 4 { 0 } else { 4 };
        let x_reg = [Reg::X0, Reg::X1, Reg::A, Reg::B][bits(word, 19, 18) as usize];
        let y_reg = [Reg::Y0, Reg::Y1, Reg::A, Reg::B][bits(word, 17, 16) as usize];
        PMove::Xy {
            x_ea: Ea::decode_xy(bits(word, 12, 11), x_r),
            x_reg,
            x_load: load,
            y_ea: Ea::decode_xy(bits(word, 21, 20), y_r),
            y_reg,
            y_load: word & 0x40_0000 != 0,
        }
    } else if word >> 20 == 1 {
        let ea = ea6(bits(word, 13, 8))?;
        if !load && matches!(ea, Ea::Immediate(_)) {
            return Err(RESERVED);
        }
        if word & 0x4000 == 0 {
            // X:R class I: 0001ffdF W0MMMRRR.
            PMove::XrI {
                ea,
                reg: [Reg::X0, Reg::X1, Reg::A, Reg::B][bits(word, 19, 18) as usize],
                load,
                s2: bits(word, 17, 17) as u8,
                d2: if word & 0x1_0000 != 0 {
                    Reg::Y1
                } else {
                    Reg::Y0
                },
            }
        } else {
            // R:Y class I: 0001deff W1MMMRRR.
            PMove::RyI {
                s1: bits(word, 19, 19) as u8,
                d1: if word & 0x4_0000 != 0 {
                    Reg::X1
                } else {
                    Reg::X0
                },
                ea,
                reg: [Reg::Y0, Reg::Y1, Reg::A, Reg::B][bits(word, 17, 16) as usize],
                load,
            }
        }
    } else if word >> 21 == 1 {
        if bits(word, 20, 18) == 0 {
            let e = bits(word, 17, 13);
            let d = bits(word, 12, 8);
            match e {
                0 if d == 0 => PMove::None,
                1 => {
                    return Ok(Insn {
                        op: Op::If {
                            alu,
                            cc: (d & 0xf) as u8,
                            update: d & 0x10 != 0,
                        },
                        words: 1,
                    });
                }
                2 => {
                    if d & 0x20 != 0 {
                        return Err(RESERVED);
                    }
                    PMove::Update(Ea::decode5(d))
                }
                _ => PMove::Reg {
                    src: Reg::from_code5(e).ok_or(RESERVED)?,
                    dst: Reg::from_code5(d).ok_or(RESERVED)?,
                },
            }
        } else {
            PMove::Imm {
                value: bits(word, 15, 8),
                dst: Reg::from_code5(bits(word, 20, 16)).ok_or(RESERVED)?,
            }
        }
    } else if word >> 22 == 1 {
        if bits(word, 21, 20) == 0 && word & 0x4_0000 == 0 {
            // L: 0100L0LL W?MMMRRR / aa.
            let reg = LongReg::from_code((bits(word, 19, 19) << 2) | bits(word, 17, 16));
            let ea = if word & 0x4000 != 0 {
                let ea = ea6(bits(word, 13, 8))?;
                if matches!(ea, Ea::Immediate(_)) {
                    return Err(RESERVED);
                }
                ea
            } else {
                Ea::Short(bits(word, 13, 8))
            };
            PMove::Long { ea, reg, load }
        } else {
            let code = (bits(word, 21, 20) << 3) | bits(word, 18, 16);
            let reg = Reg::from_code5(code).ok_or(RESERVED)?;
            let ea = if word & 0x4000 != 0 {
                let ea = ea6(bits(word, 13, 8))?;
                if !load && matches!(ea, Ea::Immediate(_)) {
                    return Err(RESERVED);
                }
                ea
            } else {
                Ea::Short(bits(word, 13, 8))
            };
            PMove::Mem {
                space: space_bit(bits(word, 19, 19)),
                ea,
                reg,
                load,
            }
        }
    } else {
        // Class II: 0000100d x0MMMRRR, short modes only.
        let (ea, ext) = Ea::decode6(bits(word, 13, 8), 0).ok_or(RESERVED)?;
        if ext != 0 {
            return Err(RESERVED);
        }
        let acc = bits(word, 16, 16) as u8;
        if load {
            PMove::RyII { ea, acc }
        } else {
            PMove::XrII { ea, acc }
        }
    };
    Ok(Insn {
        op: Op::Parallel { alu, mv },
        words,
    })
}

fn decode_01(word: u32, next: u32) -> Result<Insn, DecodeError> {
    let mid = bits(word, 15, 8);
    let low = word & 0xff;
    let d = bits(word, 3, 3) as u8;
    if low & 0x80 == 0 {
        if mid & 0x80 == 0 {
            // BCLR/BSET (bit 14 clear) and BCHG/BTST (set) on qq.
            let op = match (mid & 0x40 != 0, low & 0x20 != 0) {
                (false, false) => BitOp::Clr,
                (false, true) => BitOp::Set,
                (true, false) => BitOp::Chg,
                (true, true) => BitOp::Tst,
            };
            let target = Operand::Mem(
                space_bit(bits(word, 6, 6)),
                Ea::Io(0xff_ff80 + (mid & 0x3f)),
            );
            return Ok(Insn {
                op: Op::Bit {
                    op,
                    bit: low & 0x1f,
                    target,
                },
                words: 1,
            });
        }
        if mid == 0x80 && low & 0xc7 == 0x40 {
            return Ok(Insn {
                op: Op::Div {
                    s: Src::from_jj(bits(word, 5, 4)),
                    d,
                },
                words: 1,
            });
        }
        if mid & 0xf8 == 0xd8 && low & 0xf7 == 0x15 {
            return Ok(Insn {
                op: Op::Norm {
                    r: (mid & 7) as u8,
                    d,
                },
                words: 1,
            });
        }
        return Err(RESERVED);
    }
    if mid & 0x80 != 0 {
        // JCLR/JSET (bit 14 clear) and JSCLR/JSSET (set) on qq.
        let target = Operand::Mem(
            space_bit(bits(word, 6, 6)),
            Ea::Io(0xff_ff80 + (mid & 0x3f)),
        );
        return Ok(Insn {
            op: Op::JumpBit {
                set: low & 0x20 != 0,
                sub: mid & 0x40 != 0,
                bit: low & 0x1f,
                target,
                dest: next,
            },
            words: 2,
        });
    }
    let negate = low & 4 != 0;
    let accumulate = low & 2 != 0;
    let round = low & 1 != 0;
    let qq = |f: u32| [Src::X0, Src::Y0, Src::X1, Src::Y1][(f & 3) as usize];
    if mid & 0x40 != 0 {
        let imm_op = |k: u32| match k {
            0 => Some(ImmOp::Add),
            4 => Some(ImmOp::Sub),
            5 => Some(ImmOp::Cmp),
            6 => Some(ImmOp::And),
            2 => Some(ImmOp::Or),
            3 => Some(ImmOp::Eor),
            _ => None,
        };
        if mid == 0x40 && low & 0xf0 == 0xc0 {
            let op = imm_op(low & 7).ok_or(RESERVED)?;
            return Ok(Insn {
                op: Op::AluImm {
                    op,
                    value: next,
                    d,
                    long: true,
                },
                words: 2,
            });
        }
        if mid == 0x41 && low & 0xc0 == 0xc0 {
            return Ok(Insn {
                op: Op::MulImm {
                    imm: next,
                    s: qq(bits(word, 5, 4)),
                    d,
                    negate,
                    accumulate,
                    round,
                },
                words: 2,
            });
        }
        if low & 0xf0 == 0x80 {
            let op = imm_op(low & 7).ok_or(RESERVED)?;
            return Ok(Insn {
                op: Op::AluImm {
                    op,
                    value: mid & 0x3f,
                    d,
                    long: false,
                },
                words: 1,
            });
        }
        return Err(RESERVED);
    }
    if mid & 0xe0 == 0 && low & 0xc0 == 0xc0 {
        // MPY/MPYR/MAC/MACR (+-)S,#n,D: QQ is Y1, X0, Y0, X1.
        let s = [Src::Y1, Src::X0, Src::Y0, Src::X1][bits(word, 5, 4) as usize];
        let n = mid & 0x1f;
        return Ok(Insn {
            op: Op::MulShift {
                s,
                n,
                d,
                negate,
                accumulate,
                round,
            },
            words: 1,
        });
    }
    let quad = |f: u32| -> (Src, Src) {
        let s = [Src::X0, Src::Y0, Src::X1, Src::Y1];
        let pairs = [
            (0, 0),
            (1, 1),
            (2, 0),
            (3, 1),
            (0, 3),
            (1, 0),
            (2, 1),
            (3, 2),
            (2, 2),
            (3, 3),
            (0, 2),
            (1, 3),
            (3, 0),
            (0, 1),
            (1, 2),
            (2, 3),
        ];
        let (a, b) = pairs[(f & 15) as usize];
        (s[a], s[b])
    };
    let (s1, s2) = quad(low);
    let negate = low & 0x10 != 0;
    let d = bits(word, 5, 5) as u8;
    match mid {
        0x24 | 0x25 => {
            let signs = match ((mid & 1) << 1) | bits(word, 6, 6) {
                0 => Signs::Ss,
                2 => Signs::Su,
                3 => Signs::Uu,
                _ => return Err(RESERVED),
            };
            Ok(Insn {
                op: Op::MulMixed {
                    s1,
                    s2,
                    d,
                    negate,
                    accumulate: true,
                    shift: true,
                    signs,
                },
                words: 1,
            })
        }
        0x26 | 0x27 => Ok(Insn {
            op: Op::MulMixed {
                s1,
                s2,
                d,
                negate,
                accumulate: mid == 0x26,
                shift: false,
                signs: if low & 0x40 != 0 {
                    Signs::Uu
                } else {
                    Signs::Su
                },
            },
            words: 1,
        }),
        _ => Err(RESERVED),
    }
}

fn decode_04(word: u32, next: u32) -> Result<Insn, DecodeError> {
    let mid = bits(word, 15, 8);
    let low = word & 0xff;
    let one = |op| Ok(Insn { op, words: 1 });
    match mid >> 6 {
        0 => {
            // LUA (Rn+aa),D: 00aaaRRR aaaadddd.
            let disp = sext((bits(word, 13, 11) << 4) | bits(word, 7, 4), 7);
            let n = (low & 7) as u8;
            let dst = if low & 8 != 0 { Reg::N(n) } else { Reg::R(n) };
            one(Op::LuaDisp {
                r: bits(word, 10, 8) as u8,
                disp,
                dst,
            })
        }
        2 => decode_branch_bit_qq(word, next),
        w => {
            let load = w == 3;
            match low >> 5 {
                0 => {
                    let dst = Reg::from_code5(low).ok_or(RESERVED)?;
                    if load {
                        if mid & 0x38 != 0 {
                            return Err(RESERVED);
                        }
                        one(Op::Lra {
                            target: Target::RelReg((mid & 7) as u8),
                            dst,
                        })
                    } else {
                        if mid & 0x20 != 0 {
                            return Err(RESERVED);
                        }
                        one(Op::Lua {
                            ea: Ea::decode5(mid),
                            dst,
                        })
                    }
                }
                2 if !load => {
                    if mid != 0x40 {
                        return Err(RESERVED);
                    }
                    let dst = Reg::from_code5(low).ok_or(RESERVED)?;
                    Ok(Insn {
                        op: Op::Lra {
                            target: Target::Rel(sext(next, 24)),
                            dst,
                        },
                        words: 2,
                    })
                }
                5 => {
                    // MOVEC S1,D2 / S2,D1: W set writes the control register.
                    let control = Operand::Reg(Reg::from_code5_control(low).ok_or(RESERVED)?);
                    let other = Operand::Reg(Reg::from_code6(mid).ok_or(RESERVED)?);
                    let (src, dst) = if load {
                        (other, control)
                    } else {
                        (control, other)
                    };
                    one(Op::Move { src, dst })
                }
                1 | 3 | 4 | 6 => {
                    // MOVEP X:qq (1q0qqqqq) or Y:qq (0q1qqqqq) <-> register.
                    let space = if low & 0x80 != 0 { Space::X } else { Space::Y };
                    let qq = (bits(word, 6, 6) << 5) | (low & 0x1f);
                    let io = Operand::Mem(space, Ea::Io(0xff_ff80 + qq));
                    let reg = Operand::Reg(Reg::from_code6(mid).ok_or(RESERVED)?);
                    let (src, dst) = if load { (reg, io) } else { (io, reg) };
                    one(Op::Move { src, dst })
                }
                _ => Err(RESERVED),
            }
        }
    }
}

fn decode_branch_bit_qq(word: u32, next: u32) -> Result<Insn, DecodeError> {
    let low = word & 0xff;
    let target = Operand::Mem(
        space_bit(bits(word, 6, 6)),
        Ea::Io(0xff_ff80 + bits(word, 13, 8)),
    );
    Ok(Insn {
        op: Op::BranchBit {
            set: low & 0x20 != 0,
            sub: low & 0x80 != 0,
            bit: low & 0x1f,
            target,
            disp: sext(next, 24),
        },
        words: 2,
    })
}

/// BRCLR/BRSET (0x0C) and BSCLR/BSSET (0x0D) on ea, aa, pp and registers.
fn decode_branch_bit(word: u32, next: u32, sub: bool) -> Result<Insn, DecodeError> {
    let low = word & 0xff;
    let space = space_bit(bits(word, 6, 6));
    let field = bits(word, 13, 8);
    let target = match (bits(word, 15, 14), low & 0x80 != 0) {
        (2, false) => {
            let (ea, ext) = Ea::decode6(field, 0).ok_or(RESERVED)?;
            if ext != 0 {
                return Err(RESERVED);
            }
            Operand::Mem(space, ea)
        }
        (2, true) => Operand::Mem(space, Ea::Short(field)),
        (3, false) => Operand::Mem(space, Ea::Io(0xff_ffc0 + field)),
        (3, true) => {
            if low & 0x40 != 0 {
                return Err(RESERVED);
            }
            Operand::Reg(Reg::from_code6(field).ok_or(RESERVED)?)
        }
        _ => return Err(RESERVED),
    };
    Ok(Insn {
        op: Op::BranchBit {
            set: low & 0x20 != 0,
            sub,
            bit: low & 0x1f,
            target,
            disp: sext(next, 24),
        },
        words: 2,
    })
}

fn decode_0a(word: u32, next: u32) -> Result<Insn, DecodeError> {
    let top = word >> 16;
    let mid = bits(word, 15, 8);
    let low = word & 0xff;
    let field = mid & 0x3f;
    let space = space_bit(bits(word, 6, 6));
    let chg_group = top == 0x0b;
    let bit_op = |set: bool| match (chg_group, set) {
        (false, false) => BitOp::Clr,
        (false, true) => BitOp::Set,
        (true, false) => BitOp::Chg,
        (true, true) => BitOp::Tst,
    };
    let finish = |target: Operand, ext: u32| -> Result<Insn, DecodeError> {
        if low & 0x80 == 0 {
            if let Operand::Mem(_, Ea::Immediate(_)) = target {
                return Err(RESERVED);
            }
            Ok(Insn {
                op: Op::Bit {
                    op: bit_op(low & 0x20 != 0),
                    bit: low & 0x1f,
                    target,
                },
                words: 1 + ext,
            })
        } else {
            if ext != 0 {
                return Err(RESERVED);
            }
            Ok(Insn {
                op: Op::JumpBit {
                    set: low & 0x20 != 0,
                    sub: chg_group,
                    bit: low & 0x1f,
                    target,
                    dest: next,
                },
                words: 2,
            })
        }
    };
    match mid >> 6 {
        0 => finish(Operand::Mem(space, Ea::Short(field)), 0),
        1 => {
            if field & 0x38 == 0x30 && low & 0x80 != 0 {
                // MOVE X/Y:(Rn+xxxx) <-> DDDDDD: 0111 0RRR 1WDDDDDD. These codes
                // would be JCLR & co. with an absolute or immediate ea, which
                // cannot exist: the jump address takes the extension word.
                let mem = Operand::Mem(
                    space_bit(top & 1),
                    Ea::Disp((field & 7) as u8, sext(next, 24)),
                );
                let reg = Operand::Reg(Reg::from_code6(low & 0x3f).ok_or(RESERVED)?);
                let (src, dst) = if low & 0x40 != 0 {
                    (mem, reg)
                } else {
                    (reg, mem)
                };
                return Ok(Insn {
                    op: Op::Move { src, dst },
                    words: 2,
                });
            }
            let (ea, ext) = Ea::decode6(field, next).ok_or(RESERVED)?;
            finish(Operand::Mem(space, ea), ext)
        }
        2 => finish(Operand::Mem(space, Ea::Io(0xff_ffc0 + field)), 0),
        _ => {
            if low & 0x80 == 0 {
                let reg = Operand::Reg(Reg::from_code6(field).ok_or(RESERVED)?);
                return match low >> 5 {
                    2 | 3 => Ok(Insn {
                        op: Op::Bit {
                            op: bit_op(low & 0x20 != 0),
                            bit: low & 0x1f,
                            target: reg,
                        },
                        words: 1,
                    }),
                    _ => Ok(Insn {
                        op: Op::JumpBit {
                            set: low & 0x20 != 0,
                            sub: chg_group,
                            bit: low & 0x1f,
                            target: reg,
                            dest: next,
                        },
                        words: 2,
                    }),
                };
            }
            if low & 0xe0 == 0xc0 && low & 0x0f == 0 {
                let (ea, ext) = Ea::decode6(field, next).ok_or(RESERVED)?;
                if matches!(ea, Ea::Immediate(_)) {
                    return Err(RESERVED);
                }
                return Ok(Insn {
                    op: Op::Vsl {
                        s: (top & 1) as u8,
                        bit: bits(word, 4, 4),
                        ea,
                    },
                    words: 1 + ext,
                });
            }
            let (ea, ext) = Ea::decode6(field, next).ok_or(RESERVED)?;
            let target = match ea {
                Ea::Absolute(a) => Target::Abs(a),
                Ea::Immediate(_) => return Err(RESERVED),
                _ => Target::Ea(ea),
            };
            let op = match low {
                0x80 => Op::Jump {
                    cc: None,
                    sub: chg_group,
                    target,
                },
                0x81 => {
                    if chg_group {
                        Op::Cache(CacheOp::Plock(ea))
                    } else {
                        Op::Cache(CacheOp::Punlock(ea))
                    }
                }
                0xa0..=0xaf => Op::Jump {
                    cc: Some((low & 0xf) as u8),
                    sub: chg_group,
                    target,
                },
                _ => return Err(RESERVED),
            };
            Ok(Insn { op, words: 1 + ext })
        }
    }
}

fn decode_0c(word: u32, next: u32) -> Result<Insn, DecodeError> {
    let mid = bits(word, 15, 8);
    let low = word & 0xff;
    let one = |op| Ok(Insn { op, words: 1 });
    if bits(word, 15, 12) == 0 {
        return one(Op::Jump {
            cc: None,
            sub: false,
            target: Target::Abs(word & 0xfff),
        });
    }
    if mid & 0x80 != 0 {
        return decode_branch_bit(word, next, false);
    }
    let d = (low & 1) as u8;
    let ctrl = sss_reg;
    match mid {
        0x1c | 0x1d => one(Op::ShiftImm {
            kind: if mid == 0x1d {
                ShiftKind::Asl
            } else {
                ShiftKind::Asr
            },
            amount: bits(word, 6, 1),
            s: bits(word, 7, 7) as u8,
            d,
        }),
        0x1e => match low >> 5 {
            2 | 3 => one(Op::ShiftReg {
                kind: if low >> 5 == 2 {
                    ShiftKind::Asl
                } else {
                    ShiftKind::Asr
                },
                ctrl: ctrl(bits(word, 3, 1)).ok_or(RESERVED)?,
                s: bits(word, 4, 4) as u8,
                d,
            }),
            4 | 5 => one(Op::ShiftImm {
                kind: ShiftKind::Lsl,
                amount: bits(word, 5, 1),
                s: d,
                d,
            }),
            6 | 7 => one(Op::ShiftImm {
                kind: ShiftKind::Lsr,
                amount: bits(word, 5, 1),
                s: d,
                d,
            }),
            _ => match low >> 4 {
                1 | 3 => one(Op::ShiftReg {
                    kind: if low >> 4 == 1 {
                        ShiftKind::Lsl
                    } else {
                        ShiftKind::Lsr
                    },
                    ctrl: ctrl(bits(word, 3, 1)).ok_or(RESERVED)?,
                    s: d,
                    d,
                }),
                2 => one(Op::Normf {
                    ctrl: ctrl(bits(word, 3, 1)).ok_or(RESERVED)?,
                    d,
                }),
                _ => {
                    if low & 0xfc != 0 {
                        return Err(RESERVED);
                    }
                    one(Op::Clb {
                        s: bits(word, 1, 1) as u8,
                        d,
                    })
                }
            },
        },
        0x1f => {
            if low & 0xf0 != 0xf0 {
                return Err(RESERVED);
            }
            one(Op::Cmpu {
                s: Src::from_jjj(bits(word, 3, 1)).ok_or(RESERVED)?,
                d,
            })
        }
        0x18 => {
            if low & 0x6e != 0 {
                return Err(RESERVED);
            }
            Ok(Insn {
                op: Op::Extract {
                    unsigned: low & 0x80 != 0,
                    ctrl: Control::Imm(next),
                    s: bits(word, 4, 4) as u8,
                    d,
                },
                words: 2,
            })
        }
        0x1a => {
            if low & 0x60 != 0 {
                return Err(RESERVED);
            }
            one(Op::Extract {
                unsigned: low & 0x80 != 0,
                ctrl: Control::Reg(ctrl(bits(word, 3, 1)).ok_or(RESERVED)?),
                s: bits(word, 4, 4) as u8,
                d,
            })
        }
        0x19 => {
            if low & 0x8e != 0 {
                return Err(RESERVED);
            }
            Ok(Insn {
                op: Op::Insert {
                    ctrl: Control::Imm(next),
                    src: qqq_reg(bits(word, 6, 4)).ok_or(RESERVED)?,
                    d,
                },
                words: 2,
            })
        }
        0x1b => {
            if low & 0x80 != 0 {
                if low & 0x70 != 0 {
                    return Err(RESERVED);
                }
                return one(Op::Merge {
                    src: ctrl(bits(word, 3, 1)).ok_or(RESERVED)?,
                    d,
                });
            }
            one(Op::Insert {
                ctrl: Control::Reg(ctrl(bits(word, 3, 1)).ok_or(RESERVED)?),
                src: qqq_reg(bits(word, 6, 4)).ok_or(RESERVED)?,
                d,
            })
        }
        _ => Err(RESERVED),
    }
}

/// The SSS/sss field (manual table 12-13): A1, B1, X0, Y0, X1, Y1.
fn sss_reg(f: u32) -> Option<Reg> {
    Some(match f & 7 {
        2 => Reg::A1,
        3 => Reg::B1,
        4 => Reg::X0,
        5 => Reg::Y0,
        6 => Reg::X1,
        7 => Reg::Y1,
        _ => return None,
    })
}

/// The qqq field (manual table 12-13): A0, B0, X0, Y0, X1, Y1.
fn qqq_reg(f: u32) -> Option<Reg> {
    Some(match f & 7 {
        2 => Reg::A0,
        3 => Reg::B0,
        4 => Reg::X0,
        5 => Reg::Y0,
        6 => Reg::X1,
        7 => Reg::Y1,
        _ => return None,
    })
}
