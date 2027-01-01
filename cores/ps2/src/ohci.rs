//! Own OHCI 1.0 functional controller with two physically disconnected ports.
//!
//! The clock is the 12 MHz USB bit clock derived from actual 36.864 MHz IOP
//! ticks. General TDs on periodic/control/bulk lists attempt one packet per ED
//! per frame in this profile; wire-level bandwidth arbitration is not modeled.
//! No device means a real DeviceNotResponding transaction error, never an ACK.
//! Isochronous transactions and attached devices are not implemented.
//!
//! Sources: OpenHCI 1.0a §§4.2–4.4, 6.2–6.5, 7; PS2SDK usbd hcd.c and
//! usbdpriv.h. PCSX2's OHCI was checked for PS2 register placement and DMA
//! physical-address bounds; this implementation does not incorporate its code.
//! https://www.cs.usfca.edu/~cruse/cs698f11/hcir1_0a.pdf
use std::collections::BTreeSet;
use std::fmt;

pub const BASE: u32 = 0x1f80_1600;
pub const IRQ: u32 = 1 << 22;
pub const IOP_HZ: u64 = 36_864_000;
const USB_HZ: u64 = 12_000_000;
const MAX_EDS: usize = 4096;
const MAX_FRAMES: u128 = 65536;
const INTERRUPTS: u32 = 0x8000_007f; // No SMI pin: OC is tied low.
const WDH: u32 = 1 << 1;
const SF: u32 = 1 << 2;
const UE: u32 = 1 << 4;
const FNO: u32 = 1 << 5;
const RHSC: u32 = 1 << 6;
const HCFS: u32 = 3 << 6;
const OPERATIONAL: u32 = 2 << 6;
const SUSPEND: u32 = 3 << 6;
const PORT_POWER: u32 = 1 << 8;
const CSC: u32 = 1 << 16;
const CHANGE_BITS: u32 = 0x001f_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Register { offset: u32 },
    Dma { address: u32, length: usize },
    Invalid(&'static str),
    Unsupported(&'static str),
}
impl Error {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Register { .. } => "unsupported or unaligned OHCI register",
            Self::Dma { .. } => "OHCI DMA outside physical IOP RAM",
            Self::Invalid(reason) | Self::Unsupported(reason) => reason,
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Register { offset } => write!(f, "OHCI register {offset:#x}"),
            Self::Dma { address, length } => {
                write!(
                    f,
                    "OHCI DMA {address:#x}+{length:#x} outside physical IOP RAM"
                )
            }
            Self::Invalid(reason) | Self::Unsupported(reason) => write!(f, "OHCI: {reason}"),
        }
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Ohci {
    control: u32,
    command: u32,
    interrupt_status: u32,
    interrupt_enable: u32,
    hcca: u32,
    periodic_current: u32,
    control_head: u32,
    control_current: u32,
    bulk_head: u32,
    bulk_current: u32,
    done_head: u32,
    done_delay: u8,
    frame_interval: u32,
    active_interval: u32,
    frame_number: u16,
    // Units are 1/(IOP_HZ * USB_HZ) seconds: one IOP tick adds USB_HZ.
    phase: u64,
    periodic_start: u32,
    low_speed_threshold: u32,
    root_status: u32,
    ports: [u32; 2],
}
impl Default for Ohci {
    fn default() -> Self {
        Self::new()
    }
}
impl Ohci {
    pub fn new() -> Self {
        Self {
            control: 0,
            command: 0,
            interrupt_status: 0,
            interrupt_enable: 0,
            hcca: 0,
            periodic_current: 0,
            control_head: 0,
            control_current: 0,
            bulk_head: 0,
            bulk_current: 0,
            done_head: 0,
            done_delay: 7,
            frame_interval: 0x2778_2edf,
            active_interval: 0x2778_2edf,
            frame_number: 0,
            phase: 0,
            periodic_start: 0,
            low_speed_threshold: 0x628,
            root_status: 0,
            // Fixed no-power-switching root hub: PPS always reads one.
            ports: [PORT_POWER; 2],
        }
    }
    pub fn irq_pending(&self) -> bool {
        self.control & (1 << 8) == 0
            && self.interrupt_enable & (1 << 31) != 0
            && self.interrupt_status & self.interrupt_enable & 0x7f != 0
    }
    /// Offsets are relative to BASE. OHCI operational registers are DWORDs.
    pub fn read(&self, offset: u32) -> Result<u32, Error> {
        Ok(match offset {
            0x00 => 0x10,
            0x04 => self.control,
            0x08 => self.command,
            0x0c => self.interrupt_status,
            0x10 | 0x14 => self.interrupt_enable,
            0x18 => self.hcca,
            0x1c => self.periodic_current,
            0x20 => self.control_head,
            0x24 => self.control_current,
            0x28 => self.bulk_head,
            0x2c => self.bulk_current,
            0x30 => self.done_head,
            0x34 => self.frame_interval,
            0x38 => {
                let remaining = if self.control & HCFS == OPERATIONAL {
                    (self.active_interval & 0x3fff).saturating_sub((self.phase / IOP_HZ) as u32)
                } else {
                    0
                };
                (self.active_interval & 0x8000_0000) | remaining
            }
            0x3c => u32::from(self.frame_number),
            0x40 => self.periodic_start,
            0x44 => self.low_speed_threshold,
            // Fixed two-port, no-power-switching, no-overcurrent profile.
            0x48 => 2 | (1 << 9) | (1 << 12),
            0x4c => 0,
            0x50 => self.root_status,
            0x54 => self.ports[0],
            0x58 => self.ports[1],
            _ => return Err(Error::Register { offset }),
        })
    }
    /// W1S/W1C registers act only on written one bits; byte-lane masks do not
    /// turn their unwritten bits into writes. Read-only registers ignore writes.
    pub fn write_masked(&mut self, offset: u32, value: u32, mask: u32) -> Result<(), Error> {
        let ones = value & mask;
        match offset {
            0x00 | 0x1c | 0x30 | 0x38 | 0x3c | 0x48 | 0x4c => {}
            0x04 => {
                let old_state = self.control & HCFS;
                self.control = merge(self.control, value, mask) & 0x7ff;
                if old_state != self.control & HCFS {
                    self.phase = 0;
                    if self.control & HCFS == OPERATIONAL {
                        self.active_interval = self.frame_interval;
                        self.done_delay = 7;
                    }
                    if self.control & HCFS == 0 {
                        self.root_status = 0;
                        self.ports = [PORT_POWER; 2];
                    }
                }
            }
            0x08 => {
                if ones & 1 != 0 {
                    // A full functional software reset completes atomically.
                    // It preserves the root hub and IR/RWC, as HCR requires.
                    let control = (self.control & 0x300) | SUSPEND;
                    let root_status = self.root_status;
                    let ports = self.ports;
                    *self = Self::new();
                    self.control = control;
                    self.root_status = root_status;
                    self.ports = ports;
                } else {
                    self.command |= ones & 6; // CLF/BLF; no SMI ownership pin.
                }
            }
            0x0c => self.interrupt_status &= !(ones & 0x7f),
            0x10 => self.interrupt_enable |= ones & INTERRUPTS,
            0x14 => self.interrupt_enable &= !(ones & INTERRUPTS),
            0x18 => self.hcca = merge(self.hcca, value, mask) & !255,
            0x20 => self.control_head = merge(self.control_head, value, mask) & !15,
            0x24 => self.control_current = merge(self.control_current, value, mask) & !15,
            0x28 => self.bulk_head = merge(self.bulk_head, value, mask) & !15,
            0x2c => self.bulk_current = merge(self.bulk_current, value, mask) & !15,
            0x34 => self.frame_interval = merge(self.frame_interval, value, mask) & 0xffff_3fff,
            0x40 => self.periodic_start = merge(self.periodic_start, value, mask) & 0x3fff,
            0x44 => self.low_speed_threshold = merge(self.low_speed_threshold, value, mask) & 0xfff,
            0x50 => {
                let old = self.root_status;
                if ones & (1 << 15) != 0 {
                    self.root_status |= 1 << 15;
                }
                if ones & (1 << 31) != 0 {
                    self.root_status &= !(1 << 15);
                }
                if self.root_status != old {
                    self.interrupt_status |= RHSC;
                }
            }
            0x54 | 0x58 => {
                let port = &mut self.ports[((offset - 0x54) / 4) as usize];
                let old = *port;
                *port &= !(ones & CHANGE_BITS);
                // Set enable/suspend/reset cannot connect an absent device.
                // Instead OHCI reports the attempted operation through CSC.
                if ones & ((1 << 1) | (1 << 2) | (1 << 4)) != 0 {
                    *port |= CSC;
                }
                if *port != old {
                    self.interrupt_status |= RHSC;
                }
            }
            _ => return Err(Error::Register { offset }),
        }
        Ok(())
    }
    /// IOP clocks until the controller can next access memory or raise IRQ.
    pub(crate) fn next_frame_ticks(&self) -> Option<u64> {
        (self.control & HCFS == OPERATIONAL)
            .then(|| (period(self.active_interval) - self.phase).div_ceil(USB_HZ))
    }

    /// Advance emulated IOP time. DMA addresses are physical IOP RAM offsets;
    /// CPU KSEG aliases, EE windows and wrapping ranges are rejected.
    pub fn advance(&mut self, iop_ticks: u64, ram: &mut [u8]) -> Result<(), Error> {
        self.advance_with_dma(iop_ticks, ram, true)
    }
    /// Functional PS2 bus-gate profile: OPERATIONAL keeps its internal frame
    /// clock, SF and FNO while DPCR2.OHCI blocks DMA. A closed DMA gate touches
    /// no HCCA/ED/TD memory, does not retire packets or age a deferred DoneHead
    /// publication. Its pending DMA state remains for a later enabled frame.
    /// This is separate from the board's +0x80 clock/IRQ enable and is not a
    /// claim about measured bus arbitration or the silicon clock topology.
    pub fn advance_with_dma(
        &mut self,
        iop_ticks: u64,
        ram: &mut [u8],
        dma_enabled: bool,
    ) -> Result<(), Error> {
        if self.control & HCFS != OPERATIONAL {
            return Ok(());
        }
        let mut credit = u128::from(self.phase) + u128::from(iop_ticks) * u128::from(USB_HZ);
        let first = u128::from(period(self.active_interval));
        let subsequent = u128::from(period(self.frame_interval));
        if credit >= first && 1 + (credit - first) / subsequent > MAX_FRAMES {
            return Err(Error::Unsupported(
                "OHCI advance exceeds bounded frame work",
            ));
        }
        while credit >= u128::from(period(self.active_interval)) {
            credit -= u128::from(period(self.active_interval));
            if !dma_enabled {
                self.frame_clock(self.frame_number.wrapping_add(1));
            } else if let Err(error) = self.frame(ram) {
                self.interrupt_status |= UE;
                self.control = (self.control & !HCFS) | SUSPEND;
                self.phase = 0;
                return Err(error);
            }
            self.active_interval = self.frame_interval;
        }
        self.phase = credit as u64;
        Ok(())
    }
    fn frame_clock(&mut self, number: u16) {
        if (number ^ self.frame_number) & 0x8000 != 0 {
            self.interrupt_status |= FNO;
        }
        self.frame_number = number;
        self.interrupt_status |= SF;
    }
    fn frame(&mut self, ram: &mut [u8]) -> Result<(), Error> {
        // All work for this functional frame is inspected before writeback.
        // Invalid EDs/TDs cannot leave a partially edited descriptor chain.
        checked(ram, self.hcca, 256)?;
        let number = self.frame_number.wrapping_add(1);
        let mut attempts = Vec::new();
        let mut seen_tds = BTreeSet::new();
        let control_start = if self.control_current != 0 {
            self.control_current
        } else if self.command & 2 != 0 {
            self.control_head
        } else {
            0
        };
        let control_active = if self.control & (1 << 4) != 0 {
            scan_list(
                ram,
                control_start,
                false,
                self.control,
                &mut attempts,
                &mut seen_tds,
            )?
        } else {
            false
        };
        let bulk_start = if self.bulk_current != 0 {
            self.bulk_current
        } else if self.command & 4 != 0 {
            self.bulk_head
        } else {
            0
        };
        let bulk_active = if self.control & (1 << 5) != 0 {
            scan_list(
                ram,
                bulk_start,
                false,
                self.control,
                &mut attempts,
                &mut seen_tds,
            )?
        } else {
            false
        };
        if self.control & (1 << 2) != 0 {
            let head = get(ram, self.hcca + u32::from(number & 31) * 4)? & !15;
            scan_list(ram, head, true, self.control, &mut attempts, &mut seen_tds)?;
        }
        // HccaDoneHead belongs to the driver while WDH is pending. A newly
        // retired TD joins HcDoneHead and cannot overwrite the published list.
        if self.done_head != 0 && self.done_delay == 0 && self.interrupt_status & WDH == 0 {
            let other = u32::from(self.interrupt_status & self.interrupt_enable & 0x7f != 0);
            put(ram, self.hcca + 0x84, self.done_head | other);
            self.done_head = 0;
            self.done_delay = 7;
            self.interrupt_status |= WDH;
        }
        if self.done_delay != 0 && self.done_delay != 7 {
            self.done_delay -= 1;
        }
        put(ram, self.hcca + 0x80, u32::from(number)); // Pad1 must be zero.
        self.frame_clock(number);
        self.periodic_current = 0;
        if self.control & (1 << 4) != 0 {
            self.control_current = if control_active { control_start } else { 0 };
            if !control_active {
                self.command &= !2;
            }
        }
        if self.control & (1 << 5) != 0 {
            self.bulk_current = if bulk_active { bulk_start } else { 0 };
            if !bulk_active {
                self.command &= !4;
            }
        }
        for a in attempts {
            let count = ((a.flags >> 26) & 3).saturating_add(1).min(3);
            let flags = (a.flags & !0xfc00_0000) | (count << 26) | (5 << 28);
            put(ram, a.td, flags);
            if count == 3 {
                // The failed packet changed neither its payload nor CBP/toggle.
                put(ram, a.ed + 8, (a.next & !15) | (a.head & 2) | 1);
                put(ram, a.td + 8, self.done_head);
                self.done_head = a.td;
                // Errors force an immediate deferred-interrupt request, even
                // for DI=7. Publication is at the following frame boundary.
                self.done_delay = 0;
            }
        }
        Ok(())
    }
}

struct Attempt {
    ed: u32,
    head: u32,
    td: u32,
    flags: u32,
    next: u32,
}
fn merge(old: u32, value: u32, mask: u32) -> u32 {
    (old & !mask) | (value & mask)
}
fn period(interval: u32) -> u64 {
    (u64::from(interval & 0x3fff) + 1) * IOP_HZ
}
fn checked(ram: &[u8], address: u32, length: usize) -> Result<usize, Error> {
    let start = address as usize;
    if start.checked_add(length).is_none_or(|end| end > ram.len()) {
        return Err(Error::Dma { address, length });
    }
    Ok(start)
}
fn get(ram: &[u8], address: u32) -> Result<u32, Error> {
    let at = checked(ram, address, 4)?;
    Ok(u32::from_le_bytes(ram[at..at + 4].try_into().unwrap()))
}
fn put(ram: &mut [u8], address: u32, value: u32) {
    let at = address as usize;
    ram[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn scan_list(
    ram: &[u8],
    mut ed: u32,
    periodic: bool,
    control: u32,
    attempts: &mut Vec<Attempt>,
    seen_tds: &mut BTreeSet<u32>,
) -> Result<bool, Error> {
    let mut seen = BTreeSet::new();
    let mut active = false;
    while ed != 0 {
        if !seen.insert(ed) || seen.len() > MAX_EDS {
            return Err(Error::Invalid("cyclic or excessive OHCI ED list"));
        }
        checked(ram, ed, 16)?;
        let flags = get(ram, ed)?;
        let tail = get(ram, ed + 4)? & !15;
        let head = get(ram, ed + 8)?;
        let next_ed = get(ram, ed + 12)? & !15;
        if flags & (1 << 14) == 0 && head & 1 == 0 && head & !15 != tail {
            if flags & (1 << 15) != 0 {
                if periodic && control & (1 << 3) == 0 {
                    break;
                }
                return Err(Error::Unsupported(
                    "OHCI isochronous transactions are not implemented",
                ));
            }
            let td = head & !15;
            if td == 0 || (ed < td.saturating_add(16) && td < ed + 16) {
                return Err(Error::Invalid("null or overlapping OHCI ED/TD"));
            }
            checked(ram, td, 16)?;
            let td_flags = get(ram, td)?;
            let cbp = get(ram, td + 4)?;
            let next = get(ram, td + 8)? & !15;
            let end = get(ram, td + 12)?;
            let direction = match (flags >> 11) & 3 {
                1 => 1,
                2 => 2,
                _ => (td_flags >> 19) & 3,
            };
            if direction == 3 {
                return Err(Error::Unsupported("reserved OHCI transaction direction"));
            }
            if flags >> 16 & 0x7ff == 0 {
                return Err(Error::Invalid("OHCI endpoint has zero maximum packet size"));
            }
            if tail != 0 {
                checked(ram, tail, 16)?;
            }
            if next != 0 {
                checked(ram, next, 16)?;
            }
            if cbp != 0 {
                if cbp & !0xfff == end & !0xfff {
                    if cbp > end {
                        return Err(Error::Invalid("reversed OHCI TD buffer"));
                    }
                    checked(ram, cbp, (end - cbp) as usize + 1)?;
                } else {
                    // An OHCI buffer spans at most two independently located
                    // physical pages; they need not be adjacent in RAM.
                    checked(ram, cbp, 0x1000 - (cbp as usize & 0xfff))?;
                    checked(ram, end & !0xfff, (end as usize & 0xfff) + 1)?;
                }
            }
            active = true;
            if seen_tds.insert(td) {
                attempts.push(Attempt {
                    ed,
                    head,
                    td,
                    flags: td_flags,
                    next,
                });
            }
        }
        ed = next_ed;
    }
    Ok(active)
}
