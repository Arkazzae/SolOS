//! Native IOP interrupt manager. It manages real controller state and returns
//! typed callbacks; the runtime, rather than this module, executes guest code.
//!
//! Retail INTRMAN suspends through the read-disable I_CTRL port. Its INTRMANP
//! variant instead uses CP0 syscalls; those exception-context operations are
//! exposed separately below. DMA callbacks acknowledge one W1C flag and retain
//! the independently programmed completion and tag-IQE controls.
//! Independent implementation using these primary ABI/implementation sources:
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/intrman/src/intrman.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/intrman/include/intrman.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/kernel/include/kerr.h>

use crate::{
    Memory, MemoryError,
    iop::{Bus, Iop},
};
use std::fmt;

const I_STAT: u32 = 0x1f80_1070;
const I_MASK: u32 = 0x1f80_1074;
const I_CTRL: u32 = 0x1f80_1078;
const DICR: u32 = 0x1f80_10f4;
const DICR2: u32 = 0x1f80_1574;
const DMA_PARENT: u32 = 3;
const DMA_BUS_ERROR: u32 = 0x27;

/// A runtime-owned native callback. A token never implies callback execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NativeToken(pub u32);
impl NativeToken {
    /// The built-in manager implements this token by demultiplexing DICR flags.
    pub const DMA_DEMULTIPLEXER: Self = Self(u32::MAX);
    pub const VBLANK_START: Self = Self(u32::MAX - 1);
    pub const VBLANK_END: Self = Self(u32::MAX - 2);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Handler {
    Guest { pc: u32, gp: u32 },
    Native(NativeToken),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Registration {
    pub handler: Handler,
    pub argument: u32,
    /// Register preservation mode. DMA children are called by the demultiplexer
    /// and do not encode a low-bit preservation mode in their handler address.
    pub mode: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Invocation {
    pub irq: u32,
    pub registration: Registration,
    sequence: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    IllegalContext,
    IllegalIrq(u32),
    AlreadyRegistered(u32),
    NotRegistered(u32),
    Disabled(u32),
    InvalidHandler(u32),
    StaleInvocation,
    Bus(MemoryError),
}
impl Error {
    /// PS2SDK kerr ABI value. Runtime misuse and bus failures remain explicit
    /// typed errors even though their generic ABI fallback is KE_ERROR.
    pub fn code(self) -> i32 {
        match self {
            Self::IllegalContext => -100,
            Self::IllegalIrq(_) => -101,
            Self::Disabled(_) => -103,
            Self::AlreadyRegistered(_) => -104,
            Self::NotRegistered(_) => -105,
            Self::InvalidHandler(_) => -402,
            Self::StaleInvocation | Self::Bus(_) => -1,
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IOP Intrman {self:?}")
    }
}
impl std::error::Error for Error {}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Bus(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Source {
    Controller(u32),
    Dma(u32),
    Software,
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Active {
    invocation: Invocation,
    source: Source,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Interrupts {
    #[serde(with = "serde_big_array::BigArray")]
    handlers: [Option<Registration>; 64],
    dispatch: u64,
    sequence: u64,
    active: Option<Active>,
}
impl Default for Interrupts {
    fn default() -> Self {
        Self::new()
    }
}

fn valid_irq(irq: u32) -> bool {
    irq <= 0x2d || matches!(irq, 0x3e | 0x3f)
}
fn hardware_irq(irq: u32) -> Result<u32, Error> {
    let index = irq & 255;
    if index < 0x20 || (0x20..=0x26).contains(&index) || (0x28..=0x2d).contains(&index) {
        Ok(index)
    } else {
        Err(Error::IllegalIrq(irq))
    }
}
fn read(memory: &mut Memory, address: u32) -> Result<u32, Error> {
    Ok(Bus::read32(memory, address)?)
}
fn write(memory: &mut Memory, address: u32, value: u32) -> Result<(), Error> {
    Ok(Bus::write32(memory, address, value)?)
}
fn critical<T>(
    memory: &mut Memory,
    operation: impl FnOnce(&mut Memory) -> Result<T, Error>,
) -> Result<T, Error> {
    let state = read(memory, I_CTRL)?; // Reading the real port disables it.
    let result = operation(memory);
    write(memory, I_CTRL, state)?;
    result
}

/// Retail CpuSuspendIntr: preserves the old state even when already disabled.
/// Return value is KE_OK or KE_CPUDI; the state is the actual I_CTRL value.
pub fn cpu_suspend(memory: &mut Memory) -> Result<(i32, u32), Error> {
    let state = read(memory, I_CTRL)?;
    Ok((if state != 0 { 0 } else { -102 }, state))
}
pub fn cpu_resume(memory: &mut Memory, state: u32) -> Result<(), Error> {
    write(memory, I_CTRL, state)
}
pub fn cpu_disable(memory: &mut Memory) -> Result<i32, Error> {
    Ok(cpu_suspend(memory)?.0)
}
pub fn cpu_enable(cpu: &mut Iop, memory: &mut Memory) -> Result<(), Error> {
    write(memory, I_CTRL, 1)?;
    // The import is intercepted in a running thread, outside a CP0 exception.
    cpu.status |= 0x401;
    Ok(())
}
/// Low-level syscall 0x10, on the exception-context SR (IEp, not IEc).
pub fn status_suspend(cpu: &mut Iop) -> u32 {
    let state = cpu.status & 0x414;
    cpu.status &= !0x404;
    state
}
/// Low-level syscall 0x14. `state` is the value produced by status_suspend.
pub fn status_resume(cpu: &mut Iop, state: u32) {
    cpu.status = (cpu.status & !0x414) | state;
}

impl Interrupts {
    /// Create the actual native table, including INTRMAN's own DMA handler.
    /// Construction does not alter hardware; use boot during kernel bootstrap.
    pub fn new() -> Self {
        let mut handlers = [None; 64];
        handlers[DMA_PARENT as usize] = Some(Registration {
            handler: Handler::Native(NativeToken::DMA_DEMULTIPLEXER),
            argument: 0,
            mode: 1,
        });
        Self {
            handlers,
            dispatch: u64::MAX,
            sequence: 0,
            active: None,
        }
    }
    pub fn boot(memory: &mut Memory) -> Result<Self, Error> {
        write(memory, I_MASK, 0)?;
        // Write zero controls without W1C flags: no fabricated acknowledgement.
        write(memory, DICR, 0)?;
        write(memory, DICR2, 0)?;
        Ok(Self::new())
    }
    pub fn current(&self) -> Option<Invocation> {
        self.active.map(|a| a.invocation)
    }
    pub fn in_interrupt(&self) -> bool {
        self.active.is_some()
    }
    pub fn registered(&self) -> usize {
        self.handlers.iter().flatten().count()
    }
    pub fn handler(&self, irq: u32) -> Option<Registration> {
        self.handlers.get(irq as usize).copied().flatten()
    }
    pub fn register(
        &mut self,
        irq: u32,
        mode: u32,
        handler: Handler,
        argument: u32,
    ) -> Result<(), Error> {
        if self.in_interrupt() {
            return Err(Error::IllegalContext);
        }
        if !valid_irq(irq) {
            return Err(Error::IllegalIrq(irq));
        }
        if self.handlers[irq as usize].is_some() {
            return Err(Error::AlreadyRegistered(irq));
        }
        if let Handler::Guest { pc, .. } = handler
            && (pc == 0 || pc & 3 != 0)
        {
            return Err(Error::InvalidHandler(pc));
        }
        self.handlers[irq as usize] = Some(Registration {
            handler,
            argument,
            mode: if (0x20..=0x2d).contains(&irq) {
                0
            } else {
                (mode & 3) as u8
            },
        });
        Ok(())
    }
    pub fn release(&mut self, irq: u32) -> Result<(), Error> {
        if self.in_interrupt() {
            return Err(Error::IllegalContext);
        }
        if !valid_irq(irq) {
            return Err(Error::IllegalIrq(irq));
        }
        if self.handlers[irq as usize].take().is_none() {
            return Err(Error::NotRegistered(irq));
        }
        Ok(())
    }
    pub fn enable_dispatch(&mut self, irq: u32) -> Result<(), Error> {
        let index = irq & 255;
        if index > 0x2d {
            return Err(Error::IllegalIrq(irq));
        }
        self.dispatch |= 1u64 << index;
        Ok(())
    }
    pub fn disable_dispatch(&mut self, irq: u32) -> Result<(), Error> {
        let index = irq & 255;
        if index > 0x2d {
            return Err(Error::IllegalIrq(irq));
        }
        self.dispatch &= !(1u64 << index);
        Ok(())
    }
    /// Enable hardware masks. Encoded DMA bits 0x100 and 0x200 retain their
    /// primary INTRMAN meaning; the bus determines supported register bits.
    pub fn enable(&mut self, memory: &mut Memory, irq: u32) -> Result<(), Error> {
        let index = hardware_irq(irq)?;
        critical(memory, |memory| {
            if index < 32 {
                let mask = read(memory, I_MASK)?;
                return write(memory, I_MASK, mask | 1 << index);
            }
            if index <= 0x26 {
                let bit = index - 32;
                let old = read(memory, DICR)? & 0x00ff_ffff;
                let control =
                    (old & !(1 << bit)) | ((irq >> 8 & 1) << bit) | (1 << (16 + bit)) | (1 << 23);
                write(memory, DICR, control)?;
                let old = read(memory, DICR2)? & 0x00ff_ffff;
                write(memory, DICR2, (old & !(1 << bit)) | ((irq >> 9 & 1) << bit))?;
            } else {
                let bit = index - 0x28;
                let tag = index - 33;
                let old = read(memory, DICR2)? & 0x00ff_ffff;
                write(
                    memory,
                    DICR2,
                    (old & !(1 << tag)) | ((irq >> 9 & 1) << tag) | (1 << (16 + bit)),
                )?;
                let old = read(memory, DICR)? & 0x007f_ffff;
                write(memory, DICR, old | 1 << 23)?;
            }
            let mask = read(memory, I_MASK)?;
            write(memory, I_MASK, mask | 1 << DMA_PARENT)
        })
    }
    /// Return the restorable encoded interrupt number (DisableIntr's `res`).
    /// Already disabled returns KE_INTRDISABLE, including for its output value.
    pub fn disable(&mut self, memory: &mut Memory, irq: u32) -> Result<u32, Error> {
        let index = hardware_irq(irq)?;
        critical(memory, |memory| {
            if index < 32 {
                let old = read(memory, I_MASK)?;
                write(memory, I_MASK, old & !(1 << index))?;
                return if old & (1 << index) != 0 {
                    Ok(index)
                } else {
                    Err(Error::Disabled(index))
                };
            }
            let (address, bit) = if index <= 0x26 {
                (DICR, index - 32)
            } else {
                (DICR2, index - 0x28)
            };
            let old = read(memory, address)? & 0x00ff_ffff;
            if old & (1 << (16 + bit)) == 0 {
                return Err(Error::Disabled(index));
            }
            let mut result = index;
            if index <= 0x26 {
                if old & (1 << bit) != 0 {
                    result |= 0x100;
                }
                if read(memory, DICR2)? & (1 << bit) != 0 {
                    result |= 0x200;
                }
            } else if old & (1 << (index - 33)) != 0 {
                result |= 0x200;
            }
            write(memory, address, old & !(1 << (16 + bit)))?;
            Ok(result)
        })
    }
    fn start(&mut self, irq: u32, registration: Registration, source: Source) -> Invocation {
        self.sequence = self.sequence.wrapping_add(1);
        let invocation = Invocation {
            irq,
            registration,
            sequence: self.sequence,
        };
        self.active = Some(Active { invocation, source });
        invocation
    }
    fn acknowledge_parent(memory: &mut Memory, irq: u32) -> Result<(), Error> {
        let mask = read(memory, I_MASK)?;
        write(memory, I_MASK, mask & !(1 << irq))?;
        write(memory, I_STAT, !(1 << irq))
    }
    fn restore_parent(memory: &mut Memory, irq: u32) -> Result<(), Error> {
        let mask = read(memory, I_MASK)?;
        write(memory, I_MASK, mask | 1 << irq)
    }
    fn dma_child(&self, memory: &mut Memory) -> Result<Option<u32>, Error> {
        let first = read(memory, DICR)?;
        if first & (1 << 15) != 0 && self.dispatch & (1u64 << DMA_BUS_ERROR) != 0 {
            return Ok(Some(DMA_BUS_ERROR));
        }
        let flags = ((first >> 24) & 0x7f) as u64;
        let flags = (flags << 32) & self.dispatch;
        if flags != 0 {
            return Ok(Some(flags.trailing_zeros()));
        }
        let flags = ((((read(memory, DICR2)? >> 24) & 0x3f) as u64) << 40) & self.dispatch;
        Ok((flags != 0).then(|| flags.trailing_zeros()))
    }
    fn ack_dma(memory: &mut Memory, irq: u32) -> Result<(), Error> {
        if irq == DMA_BUS_ERROR {
            let old = read(memory, DICR)? & 0x00ff_7fff;
            return write(memory, DICR, old);
        }
        let (address, bit) = if irq < 0x28 {
            (DICR, irq - 0x20)
        } else {
            (DICR2, irq - 0x28)
        };
        let controls = read(memory, address)? & 0x00ff_ffff;
        write(memory, address, controls | 1 << (24 + bit))
    }
    /// Select and acknowledge an actual enabled pending source. It never reads
    /// I_CTRL for observation, executes a handler, changes PC, or fabricates an
    /// interrupt. Active callbacks cannot reenter this manager.
    pub fn begin(
        &mut self,
        cpu: &mut Iop,
        memory: &mut Memory,
    ) -> Result<Option<Invocation>, Error> {
        if self.active.is_some() {
            return Ok(None);
        }
        cpu.cause = (cpu.cause & !0x400) | if Bus::irq_pending(memory) { 0x400 } else { 0 };
        if cpu.status & 1 == 0 {
            return Ok(None);
        }
        while cpu.cause & cpu.status & 0x300 != 0 {
            let software = cpu.cause & cpu.status & 0x300;
            let bit = software.trailing_zeros();
            cpu.cause &= !(1 << bit);
            let irq = 0x3e + bit - 8;
            if let Some(handler) = self.handlers[irq as usize] {
                return Ok(Some(self.start(irq, handler, Source::Software)));
            }
        }
        if cpu.status & cpu.cause & 0x400 == 0 {
            return Ok(None);
        }
        // Drain missing handlers before returning None: the caller must still
        // receive a later registered callback in this pass. A DMA parent with
        // only software-masked children is skipped without spinning on it.
        let mut skipped = 0;
        for _ in 0..48 {
            let pending = memory.iop_hardware.interrupt_status
                & memory.iop_hardware.interrupt_mask
                & self.dispatch as u32
                & !skipped;
            if pending == 0 {
                cpu.cause = (cpu.cause & !0x400) | if Bus::irq_pending(memory) { 0x400 } else { 0 };
                return Ok(None);
            }
            let irq = pending.trailing_zeros();
            Self::acknowledge_parent(memory, irq)?;
            let handler = self.handlers[irq as usize];
            if irq == DMA_PARENT
                && handler
                    .is_some_and(|r| r.handler == Handler::Native(NativeToken::DMA_DEMULTIPLEXER))
            {
                let child = self.dma_child(memory)?;
                if let Some(child) = child {
                    Self::ack_dma(memory, child)?;
                    if let Some(handler) = self.handlers[child as usize] {
                        return Ok(Some(self.start(child, handler, Source::Dma(child))));
                    }
                    if child != DMA_BUS_ERROR {
                        // No handler: disable completion, retaining independent
                        // IQE controls exactly as the primary demultiplexer does.
                        match self.disable(memory, child) {
                            Ok(_) | Err(Error::Disabled(_)) => {}
                            Err(error) => return Err(error),
                        }
                    }
                }
                // I_STAT may have relatched while another DMA flag was high.
                write(memory, I_STAT, !(1 << DMA_PARENT))?;
                Self::restore_parent(memory, DMA_PARENT)?;
                if child.is_none() {
                    skipped |= 1 << DMA_PARENT;
                }
            } else if let Some(handler) = handler {
                return Ok(Some(self.start(irq, handler, Source::Controller(irq))));
            } else {
                // A missing ordinary handler leaves that source masked.
                continue;
            }
        }
        Ok(None)
    }
    /// Apply the result of a callback that the runtime really executed. A zero
    /// result does not re-enable an ordinary source, or disables DMA completion
    /// IRQs; a nonzero result re-enables the parent. A software IRQ was consumed.
    pub fn finish(
        &mut self,
        cpu: &mut Iop,
        memory: &mut Memory,
        invocation: Invocation,
        result: i32,
    ) -> Result<(), Error> {
        let active = self
            .active
            .filter(|a| a.invocation == invocation)
            .ok_or(Error::StaleInvocation)?;
        match active.source {
            Source::Controller(irq) if result != 0 => Self::restore_parent(memory, irq)?,
            Source::Dma(irq) => {
                if result == 0 && irq != DMA_BUS_ERROR {
                    match self.disable(memory, irq) {
                        Ok(_) | Err(Error::Disabled(_)) => {}
                        Err(error) => return Err(error),
                    }
                }
                write(memory, I_STAT, !(1 << DMA_PARENT))?;
                Self::restore_parent(memory, DMA_PARENT)?;
            }
            _ => {}
        }
        self.active = None;
        cpu.cause = (cpu.cause & !0x400) | if Bus::irq_pending(memory) { 0x400 } else { 0 };
        Ok(())
    }
}
