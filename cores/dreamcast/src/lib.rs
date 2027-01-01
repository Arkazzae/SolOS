//! Sega Dreamcast emulation: the SH-4 CPU, the system bus and its devices, and the boot ROM's work done in Rust.
//!
//! The core performs no host I/O. Discs, controllers, pictures and sound go through the host.
//! Work in progress: see docs/dreamcast.md for what runs.

pub mod aica;
pub mod arm7;
pub mod bios;
pub mod cpu;
pub mod disasm;
pub mod disc;
pub mod flash;
mod fpu;
pub mod holly;
mod idle;
pub mod iso9660;
pub mod jit;
pub mod machine;
pub mod maple;
pub mod onchip;
pub mod pvr;
pub mod sgc;
pub mod ta;
mod state;

pub use bios::BootError;
pub use cpu::{Bus, Fault, Sh4};
pub use machine::Machine;

use disc::{Disc, IpBin};

/// Cycles between the times the CPU looks at interrupts and the devices catch up with it.
const SLICE: u64 = 32;

/// Why [`Dreamcast::run`] returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The cycles asked for have been run.
    Budget,
    /// The CPU took an exception into the BIOS's own vectors, where nothing handles it: the program has not
    /// set VBR, or its handler is not there.
    Exception { expevt: u32, intevt: u32, spc: u32, tea: u32 },
    /// The program called the BIOS to reset or open a menu.
    System(i32),
}

pub struct Dreamcast {
    pub cpu: Sh4,
    pub m: Machine,
    /// Interrupts taken, by INTEVT.
    pub interrupts: std::collections::BTreeMap<u32, u32>,
    /// The recompiler (off unless `jit.enabled`, and only on a 64-bit ARM host).
    pub jit: jit::Jit,
    /// Cycles between the times the CPU looks at interrupts and the devices catch up with it.
    pub slice: u64,
    /// Skip proven read-only polling loops within a slice.
    pub skip_idle: bool,
    pub idle_cycles: u64,
}

impl Default for Dreamcast {
    fn default() -> Self {
        Dreamcast::new()
    }
}

impl Dreamcast {
    pub fn new() -> Dreamcast {
        Dreamcast {
            cpu: Sh4::new(),
            m: Machine::new(),
            interrupts: Default::default(),
            jit: jit::Jit::new(false),
            slice: SLICE,
            skip_idle: true,
            idle_cycles: 0,
        }
    }

    /// Puts the game on the disc where the boot ROM would, and points the CPU at it.
    pub fn boot(&mut self, disc: Box<dyn Disc>) -> Result<IpBin, BootError> {
        let info = self.m.load_disc(disc)?;
        self.cpu.enter_game();
        Ok(info)
    }

    /// The sound mixed since the last call: interleaved left and right samples at 44.1 kHz.
    pub fn take_audio(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.m.aica.s.audio)
    }

    /// Sets what a controller port reports.
    pub fn set_pad(&mut self, port: usize, pad: maple::Pad) {
        self.m.pads[port] = pad;
    }

    /// Runs for `cycles` CPU cycles (200 MHz), or until the program calls for a reset or takes an exception
    /// nothing handles.
    pub fn run(&mut self, cycles: u64) -> Stop {
        self.run_inner(cycles, false)
    }

    /// Like run, but also yield at the first raster wrap. Compare holly.frames
    /// before and after the call to distinguish a refresh from a partial slice.
    pub fn run_until_refresh(&mut self, cycles: u64) -> Stop {
        self.run_inner(cycles, true)
    }

    fn run_inner(&mut self, cycles: u64, refresh: bool) -> Stop {
        let frame = self.m.holly.frames;
        let end = self.m.cycles + cycles;
        let mut previous = u32::MAX;
        let mut polling = false;
        while self.m.cycles < end {
            self.m.tick();
            if refresh && self.m.holly.frames != frame {
                break;
            }
            if let Some((level, intevt)) = self.m.irq()
                && self.cpu.accepts_interrupt(level)
            {
                self.cpu.raise_interrupt(&mut self.m, intevt);
                *self.interrupts.entry(intevt).or_default() += 1;
            }
            let slice_end = (self.m.cycles + self.slice).min(end).min(self.m.holly.next_event().max(self.m.cycles + 1));
            let budget = slice_end - self.m.cycles;
            // Nearby PCs on successive slices are a cheap hint, never a proof.
            let pc = self.cpu.pc;
            if self.skip_idle && budget >= 96 && (polling || pc.abs_diff(previous) <= 128) {
                let skipped = if self.cpu.sleeping { budget } else { idle::skip(&self.cpu, &self.m.ram, budget) };
                self.m.cycles += skipped;
                self.idle_cycles += skipped;
                polling = skipped != 0;
            }
            previous = pc;
            while self.m.cycles < slice_end {
                let pc = self.cpu.pc;
                if pc & 0x1FFF_F000 == 0x0C00_0000
                    && let Some(stop) = self.bios_call(pc)
                {
                    return stop;
                }
                // A BIOS call can consume the rest of this slice.
                if self.m.cycles >= slice_end {
                    break;
                }
                let budget = slice_end - self.m.cycles;
                if let Some(cycles) = self.jit.run(&mut self.cpu, &mut self.m, budget) {
                    self.m.cycles += cycles;
                    continue;
                }
                self.m.pc = pc;
                self.m.cycles += self.cpu.step(&mut self.m) as u64;
            }
        }
        Stop::Budget
    }

    /// The CPU is on the page the BIOS stubs and vectors are in: a system call, or an exception nobody handles.
    fn bios_call(&mut self, pc: u32) -> Option<Stop> {
        let off = pc & 0xFFF;
        // Only an entry point still holding the BIOS's marker is the BIOS's.
        if !matches!(off, 0x100 | 0x400 | 0x600 | 0x800..=0x87F) || self.m.fetch(pc) != Ok(bios::BRK) {
            return None;
        }
        match off {
            // The boot ROM's interrupt handler, for a program that has not installed its own yet.
            0x600 => {
                self.m.holly.acknowledge_all();
                self.cpu.return_from_exception();
                self.m.cycles += 100;
                None
            }
            0x100 | 0x400 => Some(Stop::Exception {
                expevt: self.cpu.expevt,
                intevt: self.cpu.intevt,
                spc: self.cpu.spc,
                tea: self.cpu.tea,
            }),
            0x800..=0x87F if off & 15 == 0 => {
                let id = (off - 0x800) / 16;
                if self.m.syscall(&mut self.cpu, id) {
                    return Some(Stop::System(self.cpu.r[4] as i32));
                }
                self.cpu.pc = self.cpu.pr;
                self.m.cycles += 20;
                None
            }
            _ => None,
        }
    }
}
