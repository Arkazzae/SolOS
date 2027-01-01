//! Native timrman1.3 reservations and real IOP counter MMIO.
//!
//! Own implementation of PS2SDK timrman.c/h exports4/6/7/9/11/16:
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/timrman/src/timrman.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/timrman/src/exports.tab>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/kernel/include/kerr.h>
//!
//! Allocation selects capability, not the clock source/divisor; MODE controls
//! the actual hardware. ReferHardTimer (export 5) finds a timer another module started without
//! taking a second reference to it, so ownership stays 0/1. Our Free releases the last
//! reservation, clears MODE and masks its IRQ; it deliberately does not reproduce SDK's suspect
//! inverted users-- test.
//! Ordinary Intrman registrations remain owned by Intrman, not this manager.
//! Void register setters require a reserved canonical ID, preserve v0 and
//! really perform the SDK's16/32-bit bus write.
//!
//! Exports 20-24 (SetTimerHandler, SetOverflowHandler, SetupHardTimer, StartHardTimer,
//! StopHardTimer) are timrman's own callback layer. SetupHardTimer registers a native Intrman
//! handler for the timer's IRQ ([`token`]); when the IRQ comes the BIOS reads the timer's
//! status ([`Timrman::irq_begin`]), runs the guest overflow and time-up handlers in turn, and
//! hands their results back ([`Timrman::irq_end`]): a handler that returns zero stops the
//! timer and leaves its IRQ masked, any other value is the next compare value, as in the SDK's
//! `irqHandler`.

use crate::{
    Memory, MemoryError,
    iop::{Bus, Iop},
    iop_interrupts::{Handler, Interrupts, NativeToken},
    iop_timers::{BASES, IRQS, WIDTHS},
};
use std::fmt;

pub const VERSION: u16 = 0x0103;
pub const ORDINALS: &[u16] = &[4, 5, 6, 7, 8, 9, 10, 11, 12, 16, 17, 19, 20, 21, 22, 23, 24];
pub const KE_ILLEGAL_CONTEXT: i32 = -100;
pub const KE_NO_TIMER: i32 = -150;
pub const KE_ILLEGAL_TIMERID: i32 = -151;
/// SetupHardTimer or a handler setter on a timer that is running (the SDK answers -156 for the
/// setters and -154 for Setup and Start).
pub const KE_TIMER_BUSY: i32 = -154;
pub const KE_TIMER_NOT_SETUP: i32 = -155;
pub const KE_TIMER_NOT_INUSE: i32 = -156;
pub const KE_ILLEGAL_MODE: i32 = -405;
const KE_ILLEGAL_SOURCE: i32 = -152;
const KE_ILLEGAL_PRESCALE: i32 = -153;
const TOKEN_BASE: u32 = u32::MAX - 64;
const CTRL: u32 = 4;
const COMPARE: u32 = 8;
const ZERO_RETURN: u32 = 1 << 3;
const CMP_IRQ_ENABLE: u32 = 1 << 4;
const OVFL_IRQ_ENABLE: u32 = 1 << 5;
const IRQ_REPEAT: u32 = 1 << 6;
const EXT_SIGNAL: u32 = 1 << 8;
const CMP_IRQ: u32 = 1 << 11;
const OVFL_IRQ: u32 = 1 << 12;
const ORDER: [usize; 6] = [2, 5, 4, 3, 0, 1];
const SOURCES: [u32; 6] = [0xb, 0xd, 1, 5, 1, 1];
const CAPACITY: [i32; 6] = [1, 1, 8, 1, 256, 256];
const I_CTRL: u32 = 0x1f80_1078;
const I_MASK: u32 = 0x1f80_1074;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Memory(MemoryError),
    UnsupportedOrdinal(u16),
    UnownedTimer(u32),
}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "native IOP timrman {self:?}")
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Allocation {
    pub id: u32,
    pub source: u32,
    pub width: i32,
    pub requested_prescale: i32,
    pub mode: u32,
}
/// A guest handler as SetTimerHandler/SetOverflowHandler keep it: its address, the caller's GP
/// (a C handler finds its globals through it) and the user argument.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Callback {
    pub pc: u32,
    pub gp: u32,
    pub argument: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Overflow,
    TimeUp,
}
/// What timrman keeps per timer beyond the reservation: the SDK's `struct Timer`.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Hard {
    /// The MODE the timer runs with; zero while stopped.
    mode: u32,
    /// What SetupHardTimer prepared (nonzero once it ran, whatever the clock bits).
    config: u32,
    compare: u32,
    timeup: Callback,
    timeup_flags: u32,
    overflow: Callback,
    overflow_flags: u32,
    handler_registered: bool,
}
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Timrman {
    allocations: [Option<Allocation>; 6],
    hard: [Hard; 6],
    /// Timers whose Intrman handler a Free left behind for the BIOS to release.
    released: Vec<usize>,
}
/// The native Intrman handler of timer `slot`.
pub fn token(slot: usize) -> NativeToken {
    NativeToken(TOKEN_BASE + slot as u32)
}
pub fn slot_of(token: NativeToken) -> Option<usize> {
    token
        .0
        .checked_sub(TOKEN_BASE)
        .filter(|&slot| slot < 6)
        .map(|slot| slot as usize)
}
pub fn timer_id(index: usize) -> Option<u32> {
    let base = *BASES.get(index)? | 0xa000_0000;
    Some(((index as u32 + 1) << 28) | (base >> 4))
}
fn index(id: u32) -> Option<usize> {
    let slot = (id >> 28).checked_sub(1)? as usize;
    (timer_id(slot)? == id).then_some(slot)
}
fn critical<T>(
    memory: &mut Memory,
    operation: impl FnOnce(&mut Memory) -> Result<T, Error>,
) -> Result<T, Error> {
    let saved = Bus::read32(memory, I_CTRL)?; // Real read-disable behavior.
    let result = operation(memory);
    let restored = Bus::write32(memory, I_CTRL, saved).map_err(Error::from);
    match result {
        Ok(value) => restored.map(|()| value),
        Err(error) => {
            restored?;
            Err(error)
        }
    }
}
fn reset_and_mask(memory: &mut Memory, slot: usize) -> Result<(), Error> {
    Bus::write16(memory, BASES[slot] + 4, 0)?;
    let mask = Bus::read32(memory, I_MASK)?;
    Bus::write32(memory, I_MASK, mask & !(1 << IRQS[slot]))?;
    Ok(())
}
impl Timrman {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn snapshot(&self) -> [Option<Allocation>; 6] {
        self.allocations
    }
    /// Native O32 ABI after the thunk's actual JR/delay-slot continuation.
    pub fn invoke(
        &mut self,
        ordinal: u16,
        cpu: &mut Iop,
        memory: &mut Memory,
        in_interrupt: bool,
    ) -> Result<(), Error> {
        let id = cpu.r[4];
        match ordinal {
            4 => {
                if in_interrupt {
                    cpu.r[2] = KE_ILLEGAL_CONTEXT as u32;
                    return Ok(());
                }
                let source = cpu.r[4];
                let width = cpu.r[5] as i32;
                let prescale = cpu.r[6] as i32;
                let slot = ORDER.into_iter().find(|&i| {
                    self.allocations[i].is_none()
                        && SOURCES[i] & source != 0
                        && i32::from(WIDTHS[i]) == width
                        && CAPACITY[i] >= prescale
                });
                cpu.r[2] = critical(memory, |memory| {
                    let Some(slot) = slot else {
                        return Ok(KE_NO_TIMER as u32);
                    };
                    reset_and_mask(memory, slot)?;
                    let id = timer_id(slot).unwrap();
                    self.allocations[slot] = Some(Allocation {
                        id,
                        source,
                        width,
                        requested_prescale: prescale,
                        mode: 0,
                    });
                    self.hard[slot] = Hard {
                        handler_registered: self.hard[slot].handler_registered,
                        ..Hard::default()
                    };
                    Ok(id)
                })?;
            }
            5 => {
                // ReferHardTimer(source, size, mode, modemask): the first reserved timer that is
                // running with `mode` under `modemask`, on that source and of that width.
                let (source, width, mode, mask) = (cpu.r[4], cpu.r[5] as i32, cpu.r[6], cpu.r[7]);
                cpu.r[2] = if in_interrupt {
                    KE_ILLEGAL_CONTEXT as u32
                } else {
                    (0..6)
                        .find(|&i| {
                            let running = self.running_mode(i);
                            self.allocations[i].is_some()
                                && running != 0
                                && SOURCES[i] & source != 0
                                && i32::from(WIDTHS[i]) == width
                                && running & mask == mode
                        })
                        .and_then(timer_id)
                        .unwrap_or(KE_NO_TIMER as u32)
                };
            }
            6 => {
                if in_interrupt {
                    cpu.r[2] = KE_ILLEGAL_CONTEXT as u32;
                    return Ok(());
                }
                cpu.r[2] = critical(memory, |memory| {
                    let Some(slot) = index(id).filter(|&i| self.allocations[i].is_some()) else {
                        return Ok(KE_ILLEGAL_TIMERID as u32);
                    };
                    reset_and_mask(memory, slot)?;
                    self.allocations[slot] = None;
                    if self.hard[slot].handler_registered {
                        self.released.push(slot);
                    }
                    self.hard[slot] = Hard::default();
                    Ok(0)
                })?;
            }
            7 | 9 | 11 => {
                let slot = index(id)
                    .filter(|&i| self.allocations[i].is_some())
                    .ok_or(Error::UnownedTimer(id))?;
                let value = cpu.r[5];
                if ordinal == 7 {
                    Bus::write16(memory, BASES[slot] + 4, value as u16)?;
                    self.allocations[slot].as_mut().unwrap().mode = value;
                } else {
                    let address = BASES[slot] + if ordinal == 9 { 0 } else { 8 };
                    if WIDTHS[slot] == 16 {
                        Bus::write16(memory, address, value as u16)?;
                    } else {
                        Bus::write32(memory, address, value)?;
                    }
                }
            }
            // GetTimerStatus (8): the control register, whose read clears the reached flags.
            // GetTimerCounter (10) and GetTimerCompare (12) read the counter and its target in the
            // timer's width. The SDK trusts the ID; one that names no timer answers an error here.
            8 | 10 | 12 => {
                cpu.r[2] = match Self::hard_slot(id) {
                    None => KE_ILLEGAL_TIMERID as u32,
                    Some(slot) => {
                        let offset = match ordinal {
                            8 => CTRL,
                            10 => 0,
                            _ => COMPARE,
                        };
                        let address = BASES[slot] + offset;
                        if ordinal == 8 || WIDTHS[slot] == 16 {
                            u32::from(Bus::read16(memory, address)?)
                        } else {
                            Bus::read32(memory, address)?
                        }
                    }
                };
            }
            // GetTimerMode (17): the mode the timer was last given, as timrman keeps it.
            17 => {
                cpu.r[2] = Self::hard_slot(id)
                    .map_or(KE_ILLEGAL_TIMERID as u32, |slot| self.running_mode(slot))
            }
            // The exports the SDK leaves to a bare "return -1".
            19 => cpu.r[2] = -1i32 as u32,
            16 => cpu.r[2] = index(id).map_or(KE_ILLEGAL_TIMERID as u32, |i| u32::from(IRQS[i])),
            other => return Err(Error::UnsupportedOrdinal(other)),
        }
        Ok(())
    }
    /// The mode timer `slot` was last given, by SetTimerMode or by StartHardTimer; zero when
    /// stopped or never set.
    fn running_mode(&self, slot: usize) -> u32 {
        match self.hard[slot].mode {
            0 => self.allocations[slot].map_or(0, |a| a.mode),
            mode => mode,
        }
    }
    /// Timers whose Intrman handler a Free has left for the caller to release (once).
    pub fn take_released(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.released)
    }
    /// The SDK checks only that the ID names one of the six timers.
    fn hard_slot(id: u32) -> Option<usize> {
        let slot = (id >> 28).wrapping_sub(1) as usize;
        (slot < 6).then_some(slot)
    }
    /// SetTimerHandler (20), SetOverflowHandler (21), SetupHardTimer (22), StartHardTimer (23)
    /// and StopHardTimer (24), after timrman.c. The result is left in v0.
    pub fn invoke_hard(
        &mut self,
        ordinal: u16,
        cpu: &mut Iop,
        memory: &mut Memory,
        interrupts: &mut Interrupts,
        in_interrupt: bool,
    ) -> Result<(), Error> {
        let result = match ordinal {
            20 | 21 => {
                let Some(slot) = Self::hard_slot(cpu.r[4]) else {
                    cpu.r[2] = KE_ILLEGAL_TIMERID as u32;
                    return Ok(());
                };
                let hard = &mut self.hard[slot];
                if hard.mode != 0 {
                    cpu.r[2] = KE_TIMER_NOT_INUSE as u32; // the SDK's code for a running timer here
                    return Ok(());
                }
                let gp = cpu.r[28];
                if ordinal == 20 {
                    let callback = Callback {
                        pc: cpu.r[6],
                        gp,
                        argument: cpu.r[7],
                    };
                    hard.compare = cpu.r[5];
                    hard.timeup = callback;
                    hard.timeup_flags = if callback.pc != 0 {
                        ZERO_RETURN | CMP_IRQ_ENABLE | IRQ_REPEAT
                    } else {
                        0
                    };
                } else {
                    let callback = Callback {
                        pc: cpu.r[5],
                        gp,
                        argument: cpu.r[6],
                    };
                    hard.overflow = callback;
                    hard.overflow_flags = if callback.pc != 0 {
                        OVFL_IRQ_ENABLE | IRQ_REPEAT
                    } else {
                        0
                    };
                }
                0
            }
            22 => {
                if in_interrupt {
                    cpu.r[2] = KE_ILLEGAL_CONTEXT as u32;
                    return Ok(());
                }
                let Some(slot) = Self::hard_slot(cpu.r[4]) else {
                    cpu.r[2] = KE_ILLEGAL_TIMERID as u32;
                    return Ok(());
                };
                let (source, mode, prescale) = (cpu.r[5], cpu.r[6], cpu.r[7]);
                if self.hard[slot].mode != 0 {
                    cpu.r[2] = KE_TIMER_BUSY as u32;
                    return Ok(());
                }
                self.hard[slot].config = 0;
                if !self.hard[slot].handler_registered {
                    let irq = u32::from(IRQS[slot]);
                    // Not enabled yet: DisableIntr's "already disabled" is no failure here.
                    let _ = interrupts.disable(memory, irq);
                    if let Err(error) = interrupts.register(irq, 1, Handler::Native(token(slot)), 0)
                    {
                        cpu.r[2] = error.code() as u32;
                        return Ok(());
                    }
                    self.hard[slot].handler_registered = true;
                }
                if !matches!(mode, 0 | 1 | 3 | 5 | 7) {
                    cpu.r[2] = KE_ILLEGAL_MODE as u32;
                    return Ok(());
                }
                let mut config = mode | 0x8000_0000;
                match source {
                    1 => {}
                    2 | 4 => config |= EXT_SIGNAL,
                    _ => {
                        cpu.r[2] = KE_ILLEGAL_SOURCE as u32;
                        return Ok(());
                    }
                }
                config |= match prescale {
                    // No division. The SDK's rebuilt timrman.c has no case for it, but Sony's
                    // own dvripl and Maximo's sound module both call SetupHardTimer(id, 1, 0, 1)
                    // and treat a refusal as a dead timer ("Can NOT setup hard timer").
                    1 => 0,
                    8 if slot >= 3 => 0x2000,
                    8 => 0x200,
                    16 => 0x4000,
                    256 => 0x6000,
                    _ => {
                        cpu.r[2] = KE_ILLEGAL_PRESCALE as u32;
                        return Ok(());
                    }
                };
                self.hard[slot].config = config;
                0
            }
            23 => {
                let Some(slot) = Self::hard_slot(cpu.r[4]) else {
                    cpu.r[2] = KE_ILLEGAL_TIMERID as u32;
                    return Ok(());
                };
                let hard = self.hard[slot];
                if hard.mode != 0 {
                    cpu.r[2] = KE_TIMER_BUSY as u32;
                    return Ok(());
                }
                if hard.config == 0 {
                    cpu.r[2] = KE_TIMER_NOT_SETUP as u32;
                    return Ok(());
                }
                critical(memory, |memory| {
                    Bus::write16(memory, BASES[slot] + CTRL, 0)?;
                    if hard.timeup_flags != 0 {
                        if WIDTHS[slot] == 16 {
                            Bus::write16(memory, BASES[slot] + COMPARE, hard.compare as u16)?;
                        } else {
                            Bus::write32(memory, BASES[slot] + COMPARE, hard.compare)?;
                        }
                    }
                    Ok(())
                })?;
                let mode = hard.config | hard.timeup_flags | hard.overflow_flags;
                self.hard[slot].mode = mode;
                if let Some(allocation) = self.allocations[slot].as_mut() {
                    allocation.mode = mode;
                }
                Bus::write16(memory, BASES[slot] + CTRL, mode as u16)?;
                if mode & (CMP_IRQ_ENABLE | OVFL_IRQ_ENABLE) != 0 {
                    let _ = interrupts.enable(memory, u32::from(IRQS[slot]));
                }
                0
            }
            24 => {
                let Some(slot) = Self::hard_slot(cpu.r[4]) else {
                    cpu.r[2] = KE_ILLEGAL_TIMERID as u32;
                    return Ok(());
                };
                let mode = self.hard[slot].mode;
                if mode == 0 {
                    cpu.r[2] = KE_TIMER_NOT_INUSE as u32;
                    return Ok(());
                }
                if mode & (CMP_IRQ_ENABLE | OVFL_IRQ_ENABLE) != 0 {
                    let _ = interrupts.disable(memory, u32::from(IRQS[slot]));
                }
                self.hard[slot].mode = 0;
                if let Some(allocation) = self.allocations[slot].as_mut() {
                    allocation.mode = 0;
                }
                Bus::write16(memory, BASES[slot] + CTRL, 0)?;
                0
            }
            other => return Err(Error::UnsupportedOrdinal(other)),
        };
        cpu.r[2] = result;
        Ok(())
    }
    /// The timer's IRQ arrived: read its status (which clears the flags, as the SDK's handler
    /// does) and name the guest handlers to run, overflow first.
    pub fn irq_begin(
        &mut self,
        slot: usize,
        memory: &mut Memory,
    ) -> Result<Vec<(Kind, Callback)>, Error> {
        let status = u32::from(Bus::read16(memory, BASES[slot] + CTRL)?);
        let hard = &self.hard[slot];
        let mut calls = Vec::new();
        if status & OVFL_IRQ != 0 && hard.overflow.pc != 0 {
            calls.push((Kind::Overflow, hard.overflow));
        }
        if status & CMP_IRQ != 0 && hard.timeup.pc != 0 {
            calls.push((Kind::TimeUp, hard.timeup));
        }
        Ok(calls)
    }
    /// Every handler has returned: a zero from either stops the timer, a nonzero time-up result is
    /// the next compare value. The result is Intrman's: nonzero keeps the IRQ enabled.
    pub fn irq_end(
        &mut self,
        slot: usize,
        memory: &mut Memory,
        results: &[(Kind, u32)],
    ) -> Result<i32, Error> {
        let mut stop = 0;
        for &(kind, value) in results {
            match kind {
                Kind::Overflow if value == 0 => stop |= OVFL_IRQ_ENABLE,
                Kind::Overflow => {}
                Kind::TimeUp if value == 0 => stop |= CMP_IRQ_ENABLE,
                Kind::TimeUp if WIDTHS[slot] == 16 => {
                    Bus::write16(memory, BASES[slot] + COMPARE, value as u16)?
                }
                Kind::TimeUp => Bus::write32(memory, BASES[slot] + COMPARE, value)?,
            }
        }
        if stop != 0 || self.hard[slot].mode == 0 {
            self.hard[slot].mode = 0;
            Bus::write16(memory, BASES[slot] + CTRL, 0)?;
            return Ok(0);
        }
        Ok(1)
    }
}
