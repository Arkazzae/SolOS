//! Nominal analog GS/EE blank timing, expressed in EE clock cycles.
//!
//! Sources:
//! - Sony GS User's Manual, 5.1.2: NTSC/PAL line and field frequencies.
//! - ps2sdk common/include/gs_privileged.h: SMODE1/SMODE2 register fields.
//! - PCSX2 pcsx2/Counters.cpp: measured HBLANK duty cycle, VBLANK lengths,
//!   and the delayed GS CSR event relative to the EE VBLANK interrupt.
//!
//! The reference interpreter currently issues one instruction/stall per EE
//! tick. This oscillator also accepts explicit elapsed EE cycles; it does not
//! use retired instruction counts, host time, or drawing activity. Arbitrary
//! SYNCH/SYNCV/PLL programming and digital/VESA modes are not modeled here.

use crate::{Memory, MemoryError};

pub const EE_CLOCK_HZ: u64 = 294_912_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum VideoStandard {
    Ntsc,
    Pal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VideoMode {
    pub standard: VideoStandard,
    pub interlaced: bool,
}

impl VideoMode {
    pub const NTSC: Self = Self {
        standard: VideoStandard::Ntsc,
        interlaced: true,
    };
    pub const PAL: Self = Self {
        standard: VideoStandard::Pal,
        interlaced: true,
    };
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Periods {
    // Fixed units per EE cycle. Keeping rational remainders across edges avoids
    // accumulating the rounding error of independently rounded scanlines.
    scale: u64,
    h_active: u64,
    h_blank: u64,
    v_active: u64,
    v_blank: u64,
    gs_delay: u64,
}

impl Periods {
    fn new(mode: VideoMode) -> Self {
        let (frequency, denominator, active_half_lines, blank_half_lines, gs_half_lines) =
            match (mode.standard, mode.interlaced) {
                (VideoStandard::Ntsc, true) => (15_750_000u64, 1001u64, 480, 45, 7),
                (VideoStandard::Ntsc, false) => (15_750_000, 1001, 480, 46, 8),
                (VideoStandard::Pal, true) => (15_625, 1, 576, 49, 6),
                (VideoStandard::Pal, false) => (15_625, 1, 576, 52, 9),
            };
        // PAL hardware measurements: 15796 active EE cycles / 18876 per line.
        // Reduce the ratio, then use the same duty cycle for the analog modes.
        let line = EE_CLOCK_HZ * denominator;
        Self {
            scale: frequency * 4719 * 2,
            h_active: line * 3949 * 2,
            h_blank: line * 770 * 2,
            v_active: line * 4719 * active_half_lines,
            v_blank: line * 4719 * blank_half_lines,
            gs_delay: line * 4719 * gs_half_lines,
        }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct VideoTiming {
    fallback: Option<VideoMode>,
    mode: Option<VideoMode>,
    periods: Option<Periods>,
    h_remaining: u64,
    v_remaining: u64,
    gs_remaining: Option<u64>,
    horizontal_blank: bool,
    vertical_blank: bool,
    fields: u64,
    lines: u64,
}

impl VideoTiming {
    /// The HLE boot environment supplies a nominal console mode before a guest
    /// programs GS. A raw machine has no fallback until the host selects one.
    pub fn new(fallback: VideoMode) -> Self {
        let mut timing = Self {
            fallback: Some(fallback),
            ..Self::default()
        };
        timing.configure(Some(fallback));
        timing
    }

    /// Changes only the unprogrammed boot profile; CMOD2/3 guest writes win.
    pub fn set_default_mode(&mut self, mode: VideoMode) {
        self.fallback = Some(mode);
    }
    pub fn mode(&self) -> Option<VideoMode> {
        self.mode
    }
    pub fn in_horizontal_blank(&self) -> bool {
        self.horizontal_blank
    }
    pub fn in_vertical_blank(&self) -> bool {
        self.vertical_blank
    }
    pub fn fields(&self) -> u64 {
        self.fields
    }
    pub fn lines(&self) -> u64 {
        self.lines
    }

    /// Returns the number of EE clock cycles remaining until the next video event
    /// (horizontal blank edge, vertical blank edge, or delayed GS VSINT), or None
    /// if no video mode is configured.
    pub fn next_event_clocks(&self) -> Option<u64> {
        let periods = self.periods?;
        let mut until = self.h_remaining.min(self.v_remaining);
        if let Some(gs) = self.gs_remaining {
            until = until.min(gs);
        }
        Some(until.div_ceil(periods.scale).max(1))
    }

    fn configure(&mut self, mode: Option<VideoMode>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.periods = mode.map(Periods::new);
        self.gs_remaining = None;
        if let Some(periods) = self.periods {
            // Changing standard restarts the current phase, without inventing
            // an interrupt or a blank edge merely because a register changed.
            self.h_remaining = if self.horizontal_blank {
                periods.h_blank
            } else {
                periods.h_active
            };
            self.v_remaining = if self.vertical_blank {
                periods.v_blank
            } else {
                periods.v_active
            };
        }
    }

    /// Advances the device bus between chronological blank edges. Counter gate
    /// state therefore applies to each elapsed interval, including large host
    /// advances. Edges are delivered at the first integer EE cycle at/after
    /// their rational deadline; their fractions carry into subsequent edges.
    pub fn advance(&mut self, memory: &mut Memory, ticks: u64) -> Result<(), MemoryError> {
        self.advance_inner(memory, ticks, false)
    }

    /// The preceding full tick configured DMA. No bus access, IOP step,
    /// audio transfer or video edge can intervene before the last clock.
    pub(crate) fn advance_local(
        &mut self,
        memory: &mut Memory,
        ticks: u64,
    ) -> Result<(), MemoryError> {
        self.advance_inner(memory, ticks, true)
    }

    fn advance_inner(
        &mut self,
        memory: &mut Memory,
        mut ticks: u64,
        local: bool,
    ) -> Result<(), MemoryError> {
        let smode1 = memory.gs.read_hw(0x10).unwrap();
        let smode2 = memory.gs.read_hw(0x20).unwrap();
        let mode = match (smode1 >> 13) & 3 {
            2 => Some(VideoMode {
                standard: VideoStandard::Ntsc,
                interlaced: smode2 & 1 != 0,
            }),
            3 => Some(VideoMode {
                standard: VideoStandard::Pal,
                interlaced: smode2 & 1 != 0,
            }),
            _ if smode1 == 0 => self.fallback.map(|mut mode| {
                // SMODE2 can be written before the first CMOD setup. Until
                // then the explicitly selected console oscillator still runs.
                if smode2 != 0 {
                    mode.interlaced = smode2 & 1 != 0;
                }
                mode
            }),
            _ if smode1 & ((1 << 16) | (1 << 17)) != 0 => {
                memory.advance(ticks);
                return Ok(()); // PLL/sync reset: no generated blank edges.
            }
            _ => {
                return Err(MemoryError::Device {
                    address: 0x1200_0010,
                    reason: "GS video timing supports nominal analog NTSC/PAL modes only",
                });
            }
        };
        self.configure(mode);
        if ticks == 0 {
            // Preserve the bus's explicit zero-time synchronization behavior
            // (for example, exposing an already pending/unmasked GS event).
            memory.advance(0);
            return Ok(());
        }
        let Some(periods) = self.periods else {
            memory.advance(ticks);
            return Ok(());
        };
        if smode1 & ((1 << 16) | (1 << 17)) != 0 {
            memory.advance(ticks);
            return Ok(());
        }
        while ticks != 0 {
            let mut until = self.h_remaining.min(self.v_remaining);
            if let Some(gs) = self.gs_remaining {
                until = until.min(gs);
            }
            // The longest nominal field uses fewer than 2^60 units.
            // A caller can supply a much larger clock budget, but a slice
            // never crosses more than the next edge and its rounding error.
            let step = if ticks.checked_mul(periods.scale).is_some_and(|t| t <= until) {
                ticks
            } else {
                until.div_ceil(periods.scale)
            };
            if local {
                debug_assert_eq!(step, ticks);
                memory.advance_local(step);
            } else {
                memory.advance(step);
            }
            ticks -= step;
            self.elapse(memory, step * periods.scale, periods);
            if memory.device_error.is_some() {
                return Ok(()); // Ps2 propagates the original bus/device error.
            }
        }
        Ok(())
    }

    fn elapse(&mut self, memory: &mut Memory, mut units: u64, periods: Periods) {
        while units != 0 {
            let mut step = units.min(self.h_remaining).min(self.v_remaining);
            if let Some(gs) = self.gs_remaining {
                step = step.min(gs);
            }
            self.h_remaining -= step;
            self.v_remaining -= step;
            if let Some(gs) = &mut self.gs_remaining {
                *gs -= step;
            }
            units -= step;
            if self.h_remaining == 0 {
                self.horizontal_blank = !self.horizontal_blank;
                memory.hardware.blank(false, self.horizontal_blank);
                memory.iop_blank(false, self.horizontal_blank);
                self.h_remaining = if self.horizontal_blank {
                    self.lines = self.lines.wrapping_add(1);
                    memory.gs.hblank();
                    periods.h_blank
                } else {
                    periods.h_active
                };
            }
            if self.v_remaining == 0 {
                self.vertical_blank = !self.vertical_blank;
                memory.hardware.blank(true, self.vertical_blank);
                memory.iop_blank(true, self.vertical_blank);
                self.v_remaining = if self.vertical_blank {
                    self.fields = self.fields.wrapping_add(1);
                    self.gs_remaining = Some(periods.gs_delay);
                    periods.v_blank
                } else {
                    periods.v_active
                };
            }
            if self.gs_remaining == Some(0) {
                memory.gs.vblank_field(self.mode.unwrap().interlaced);
                self.gs_remaining = None;
                if memory.gs.interrupt {
                    memory.gs.interrupt = false;
                    memory.hardware.intc_stat |= 1;
                }
            }
        }
    }
}
