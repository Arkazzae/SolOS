//! Native IOP DMACMAN register-control imports used by SIO2MAN.
//!
//! Independent implementation of the public SDK's configuration/control ABI:
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/dmacman/src/dmacman.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/dmacman/include/dmacman.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/dmacman/src/exports.tab>
//!
//! This module writes actual IOP MMIO, never copies a transfer or completes a
//! channel. Memory's bounded DMA pump owns data movement and unsupported-engine
//! errors. Starting a disabled channel retains STR without fabricating an IRQ;
//! starting an enabled unsupported channel is diagnosed by that pump.
//!
//! Primary quirks are deliberate: slice setup returns 0 for OTC/unknown
//! channels, direction is reduced to bit 0 but bit 30 tests the original value
//! against zero, and the void functions preserve v0. Priority/control supports
//! FDMA13..15 and the SDK's CPU67/USB85 aliases; unrecognized channels are no-ops.
//! Interrupt-sensitive RMWs preserve the real read-disable I_CTRL state. CP0 SR
//! is untouched, matching the retail CpuSuspendIntr/CpuResumeIntr interface.
use crate::{
    Memory, MemoryError,
    iop::{Bus, Iop},
};
use std::fmt;

pub const VERSION: u16 = 0x0102;
pub const ORDINALS: &[u16] = &[28, 32, 33, 34, 35];
const START: u32 = 1 << 24;
const I_CTRL: u32 = 0x1f80_1078;
const DPCR: u32 = 0x1f80_10f0;
const DPCR2: u32 = 0x1f80_1570;
const DPCR3: u32 = 0x1f80_15f0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Memory(MemoryError),
    UnsupportedOrdinal(u16),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => error.fmt(f),
            Self::UnsupportedOrdinal(ordinal) => {
                write!(f, "unsupported native IOP dmacman ordinal {ordinal}")
            }
        }
    }
}
impl std::error::Error for Error {}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

fn registers(channel: u32) -> Option<u32> {
    match channel {
        0..=6 => Some(0x1f80_1080 + channel * 16),
        7..=12 => Some(0x1f80_1500 + (channel - 7) * 16),
        _ => None,
    }
}
fn priority_field(channel: u32, enable: bool) -> Option<(u32, u32)> {
    match channel {
        0..=6 => Some((DPCR, channel * 4)),
        7..=12 => Some((DPCR2, (channel - 7) * 4)),
        13..=15 => Some((DPCR3, (channel - 13) * 4)),
        // The SDK provides CPU priority but no CPU enable/disable operation.
        67 if !enable => Some((DPCR, 28)),
        85 => Some((DPCR2, 24)),
        _ => None,
    }
}
fn critical(
    memory: &mut Memory,
    operation: impl FnOnce(&mut Memory) -> Result<(), Error>,
) -> Result<(), Error> {
    let saved = Bus::read32(memory, I_CTRL)?;
    let result = operation(memory);
    // Restore even if the operation reports a bus fault.
    let restored = Bus::write32(memory, I_CTRL, saved).map_err(Error::from);
    result.and(restored)
}
fn stack_word(cpu: &Iop, memory: &mut Memory, offset: u32) -> Result<u32, Error> {
    let virtual_address = cpu.r[29].wrapping_add(offset);
    let physical = match virtual_address {
        0x8000_0000..=0xbfff_ffff => virtual_address & 0x1fff_ffff,
        _ => virtual_address,
    };
    Ok(Bus::read32(memory, physical)?)
}

/// Invoke one native import after its real JR/delay-slot continuation. Inputs
/// use the IOP O32 ABI. Slice DMA's fifth argument is read from caller SP+16;
/// invalid channels return zero before reading an unused stack argument.
pub fn invoke(ordinal: u16, cpu: &mut Iop, memory: &mut Memory) -> Result<(), Error> {
    let channel = cpu.r[4];
    match ordinal {
        28 => {
            let Some(base) = registers(channel).filter(|_| channel != 6) else {
                cpu.r[2] = 0;
                return Ok(());
            };
            let direction = stack_word(cpu, memory, 16)?;
            let address = cpu.r[5] & 0x00ff_ffff;
            let blocks = (cpu.r[6] & 0xffff) | (cpu.r[7] << 16);
            let control = (direction & 1) | 0x200 | if direction == 0 { 1 << 30 } else { 0 };
            Bus::write32(memory, base, address)?;
            Bus::write32(memory, base + 4, blocks)?;
            Bus::write32(memory, base + 8, control)?;
            cpu.r[2] = 1;
        }
        32 => {
            // SDK tests channel<15, but its channel getter/setter only map
            // 0..12. Thus FDMA/unknown channels do not write a register here.
            if let Some(base) = registers(channel) {
                let previous = Bus::read32(memory, base + 8)?;
                Bus::write32(memory, base + 8, previous | START)?;
            }
        }
        33..=35 => {
            let value = cpu.r[5];
            critical(memory, |memory| {
                if let Some((address, shift)) = priority_field(channel, ordinal != 33) {
                    let previous = Bus::read32(memory, address)?;
                    let next = match ordinal {
                        33 => (previous & !(7 << shift)) | ((value & 7) << shift),
                        34 => previous | (8 << shift),
                        35 => previous & !(8 << shift),
                        _ => unreachable!(),
                    };
                    Bus::write32(memory, address, next)?;
                }
                Ok(())
            })?;
        }
        other => return Err(Error::UnsupportedOrdinal(other)),
    }
    Ok(())
}
