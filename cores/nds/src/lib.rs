//! Nintendo DS: two ARM interpreters, shared hardware, two 2D screens.
//!
//! The library performs no file or device I/O. It directly boots the two
//! cartridge binaries using generated firmware settings and HLE BIOS calls.
//! Unsupported instructions/services are exposed as faults, never silently
//! reported as successful execution. See docs/nds.md for compatibility limits.

mod audio;
mod bios;
mod cart;
pub mod cpu;
mod devices;
mod gpu3d;
mod hardware;
mod jit;
#[cfg(all(test, any(target_arch = "arm", target_arch = "aarch64")))]
mod jit_fuzz;
mod raster3d;
mod rtc;
mod video;

use cpu::{Bus, Cpu, Trap};
use hardware::{BusView, Hardware, Tcm};
use savestate::{State, state};

pub use cart::{BackupKind, Error, Header, Rom, Segment};
pub use cpu::Core;
pub use jit::Stats as JitStats;
pub use video::{HEIGHT, WIDTH};
pub const STACKED_HEIGHT: usize = HEIGHT * 2;
pub use audio::SAMPLE_HZ;
pub const FRAME_CYCLES: u64 = 4260 * 263;

pub const A: u16 = 1;
pub const B: u16 = 1 << 1;
pub const SELECT: u16 = 1 << 2;
pub const START: u16 = 1 << 3;
pub const RIGHT: u16 = 1 << 4;
pub const LEFT: u16 = 1 << 5;
pub const UP: u16 = 1 << 6;
pub const DOWN: u16 = 1 << 7;
pub const R: u16 = 1 << 8;
pub const L: u16 = 1 << 9;
pub const X: u16 = 1 << 10;
pub const Y: u16 = 1 << 11;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registers {
    pub r: [u32; 16],
    pub cpsr: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    UndefinedInstruction {
        core: Core,
        address: u32,
        opcode: u32,
    },
    UnsupportedBios {
        core: Core,
        function: u8,
        address: u32,
    },
}
impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Fault {}
impl Default for Fault {
    fn default() -> Self {
        Self::UnsupportedBios {
            core: Core::Arm9,
            function: 0,
            address: 0,
        }
    }
}
impl State for Fault {
    fn save(&self, out: &mut Vec<u8>) {
        let (kind, core, address, value) = match *self {
            Self::UndefinedInstruction {
                core,
                address,
                opcode,
            } => (0u8, core, address, opcode),
            Self::UnsupportedBios {
                core,
                function,
                address,
            } => (1u8, core, address, u32::from(function)),
        };
        kind.save(out);
        u8::from(core == Core::Arm7).save(out);
        address.save(out);
        value.save(out);
    }
    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        let (mut kind, mut core, mut address, mut value) = (0u8, 0u8, 0u32, 0u32);
        kind.load(input)?;
        core.load(input)?;
        address.load(input)?;
        value.load(input)?;
        let core = match core {
            0 => Core::Arm9,
            1 => Core::Arm7,
            _ => return Err(savestate::BadState),
        };
        *self = match kind {
            0 => Self::UndefinedInstruction {
                core,
                address,
                opcode: value,
            },
            1 if value <= 255 => Self::UnsupportedBios {
                core,
                function: value as u8,
                address,
            },
            _ => return Err(savestate::BadState),
        };
        Ok(())
    }
}

#[derive(Clone)]
pub struct Nds {
    cpus: [Cpu; 2],
    hw: Hardware,
    ready: [u64; 2],
    wait_mask: [u32; 2],
    wait_mode: [u32; 2],
    fault: Option<Fault>,
    next_audio: u64,
    /// Debug aid, not part of the state: the last executed instructions.
    trace: Option<Trace>,
    /// Debug aid: wall time spent drawing, when switched on.
    profile: Option<Profile>,
    jit: jit::Jit,
    /// The ARM9's TCM setup the dynarec's blocks were translated under.
    tcm_seen: [u32; 3],
    /// Loops that change nothing are jumped over to the next event (see `Idle`).
    idle: [Idle; 2],
    idle_skip: bool,
    idle_skipped: u64,
    /// How often the burst loop ran: rounds of the outer loop, turns of a CPU, instructions the
    /// interpreter took in a turn (the rest went to translated blocks).
    loops: [u64; 3],
}

/// Watches one CPU for a loop that does nothing: a backward branch makes its target the loop's
/// head; when the CPU comes back to the head in the very state it left it (registers, flags,
/// coprocessor writes) and has made no write or I/O access in between, the next trips round
/// would be the same until something outside the loop acts. That is an event the machine must
/// handle, or the other CPU's turn, so the trips that fit before them are not made: the clock
/// moves on by their cycles. The trip that crosses the event is made as usual, which leaves
/// the machine exactly as it would be after making all of them.
#[derive(Clone, Default)]
struct Idle {
    head: u32,
    armed: bool,
    regs: [u32; 16],
    cpsr: u32,
    seq: bool,
    cp15: u32,
    impure: u64,
    /// The clock at the head's last visit.
    at: u64,
    /// Visits to let by before comparing again, after a trip that changed something.
    holdoff: u32,
    misses: u32,
}

impl Idle {
    fn snapshot(&mut self, cpu: &Cpu, impure: u64, now: u64) {
        self.armed = true;
        self.regs = cpu.r;
        self.cpsr = cpu.cpsr;
        self.seq = cpu.seq;
        self.cp15 = cpu.cp15_writes;
        self.impure = impure;
        self.at = now;
    }

    fn unchanged(&self, cpu: &Cpu, impure: u64) -> bool {
        !cpu.halted
            && self.impure == impure
            && self.cp15 == cpu.cp15_writes
            && self.cpsr == cpu.cpsr
            && self.seq == cpu.seq
            && self.regs.iter().zip(&cpu.r).fold(0, |different, (a, b)| different | (a ^ b)) == 0
    }
}

/// Wall time per phase of the frame loop: 2D lines, the 3D frame, the
/// texture-memory copy inside it, and everything else (the CPUs and devices).
#[derive(Clone, Default)]
struct Profile {
    video: std::time::Duration,
    render3d: std::time::Duration,
    frame: std::time::Duration,
}
state!(Nds {
    cpus,
    hw,
    ready,
    wait_mask,
    wait_mode,
    next_audio,
    fault
});

/// Ring of the most recently executed instructions: (core, address, Thumb).
#[derive(Clone)]
struct Trace {
    depth: usize,
    ring: std::collections::VecDeque<(Core, u32, bool)>,
}

fn checksum(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

impl Nds {
    pub fn new(rom: &[u8]) -> Result<Self, Error> {
        Self::with_rom(std::sync::Arc::new(rom.to_vec()))
    }

    pub fn with_rom(rom: std::sync::Arc<dyn Rom>) -> Result<Self, Error> {
        let mut header_bytes = [0u8; 0x170];
        let copy_len = 0x170.min(rom.bytes().len());
        header_bytes[..copy_len].copy_from_slice(&rom.bytes()[..copy_len]);
        let cart = cart::Cart::with_rom(rom)?;
        let hw = Hardware::new(cart);
        let header = hw.cart.header.clone();
        let mut cpus = [
            Cpu::new(Core::Arm9, header.arm9.entry_address, 0x0300_2f7c),
            Cpu::new(Core::Arm7, header.arm7.entry_address, 0x0380_fd80),
        ];
        cpus[0].dtcm_control = 0x0300_000a;
        let mut nds = Self {
            cpus,
            hw,
            ready: [0; 2],
            wait_mask: [0; 2],
            wait_mode: [0x1f; 2],
            fault: None,
            next_audio: 2048,
            trace: None,
            profile: None,
            jit: jit::Jit::new(false),
            tcm_seen: [0; 3],
            idle: Default::default(),
            idle_skip: true,
            idle_skipped: 0,
            loops: [0; 3],
        };
        for c in 0..2 {
            let segment = if c == 0 { header.arm9 } else { header.arm7 };
            let binary = nds.hw.cart.binary(c == 0);
            let tcm = Tcm::from_cpu(&nds.cpus[0]);
            let mut bus = BusView {
                hw: &mut nds.hw,
                core: c,
                tcm,
            };
            for (i, byte) in binary.into_iter().enumerate() {
                bus.write8(segment.ram_address + i as u32, byte);
            }
        }
        // The firmware leaves these shared boot records for the SDK.
        // Firmware copies only the DS header, not its reserved/DSi tail.
        // The following RAM contains SDK IPC flags and inter-CPU locks.
        let settings = nds.hw.spi.firmware[0x3fe00..0x3fe70].to_vec();
        let chip_id = nds.hw.cart.chip_id();
        let mut bus = BusView {
            hw: &mut nds.hw,
            core: 0,
            tcm: Tcm::from_cpu(&nds.cpus[0]),
        };
        for (i, byte) in header_bytes.into_iter().enumerate() {
            bus.write8(0x027f_fe00 + i as u32, byte);
        }
        for (i, byte) in settings.into_iter().enumerate() {
            bus.write8(0x027f_fc80 + i as u32, byte);
        }
        for address in [0x027f_f800, 0x027f_f804, 0x027f_fc00, 0x027f_fc04] {
            bus.write32(address, chip_id);
        }
        for address in [0x027f_f808, 0x027f_fc08] {
            bus.write16(
                address,
                u16::from_le_bytes([header_bytes[0x15e], header_bytes[0x15f]]),
            );
        }
        for address in [0x027f_f80a, 0x027f_fc0a] {
            bus.write16(
                address,
                u16::from_le_bytes([header_bytes[0x6c], header_bytes[0x6d]]),
            );
        }
        bus.write16(0x027f_f810, 0xffff);
        bus.write16(0x027f_f850, 0x5835);
        bus.write32(0x027f_f860, header.arm7.ram_address);
        bus.write32(0x027f_f868, 0x0003_fe00);
        bus.write32(0x027f_f880, 7);
        bus.write32(0x027f_f884, 6);
        bus.write16(0x027f_fc40, 1);
        bus.write16(0x027f_fc30, 0xffff);
        nds.cpus[0].set_bank_stack(0x12, 0x0300_3f80);
        nds.cpus[0].set_bank_stack(0x13, 0x0300_3fc0);
        nds.cpus[1].set_bank_stack(0x12, 0x0380_ff80);
        nds.cpus[1].set_bank_stack(0x13, 0x0380_ffc0);
        Ok(nds)
    }

    /// Executes one complete 263-line frame; buttons are active-high.
    pub fn run_frame(&mut self, buttons: u16) {
        let started = self.profile.is_some().then(std::time::Instant::now);
        self.run_frame_inner(buttons);
        if let (Some(profile), Some(started)) = (self.profile.as_mut(), started) {
            profile.frame += started.elapsed();
        }
    }

    /// Whether 2D lines and 3D frames may be drawn on threads of their own (the default); the
    /// pictures and states are the same either way.
    pub fn set_render_threads(&mut self, on: bool) {
        self.hw.sync_2d();
        self.hw.finish_3d();
        self.hw.threads = on;
        self.hw.gpu.set_threaded(on);
    }

    /// Switches the wall-clock phase profile on (clearing it) or off.
    pub fn profile(&mut self, on: bool) {
        self.profile = on.then(Profile::default);
    }

    /// Seconds spent so far: whole frames, 2D lines, the 3D frame.
    pub fn profile_report(&self) -> String {
        self.profile.as_ref().map_or_else(String::new, |p| {
            format!(
                "frames {:.3} s: 2D lines {:.3} s, 3D frame {:.3} s, CPUs and devices {:.3} s",
                p.frame.as_secs_f64(),
                p.video.as_secs_f64(),
                p.render3d.as_secs_f64(),
                (p.frame - p.video - p.render3d).as_secs_f64()
            )
        })
    }

    /// Whether loops that change nothing are jumped over (the default); the machine ends up the
    /// same either way.
    pub fn set_idle_skip(&mut self, on: bool) {
        self.idle_skip = on;
        self.idle = Default::default();
    }

    /// Clock cycles (ARM9 clocks) jumped over in idle loops so far.
    pub fn idle_skipped(&self) -> u64 {
        self.idle_skipped
    }
    /// Whether translated blocks may jump to the next one by themselves (the default); set before
    /// the first block runs.
    pub fn set_chaining(&mut self, on: bool) {
        self.jit.chaining = on;
    }
    /// Rounds of the scheduler's outer loop, turns of a CPU and instructions the interpreter took.
    pub fn loop_counts(&self) -> [u64; 3] {
        self.loops
    }

    fn run_frame_inner(&mut self, buttons: u16) {
        self.hw.buttons = buttons & 0xfff;
        self.hw.keypad_irq();
        self.hw.apu.samples.clear();
        let start = self.hw.now;
        self.hw.lines_due = 0;
        for line in 0..263u16 {
            self.hw.set_display_status(line, false);
            if line == 192 {
                self.hw.trigger_dma(1);
                self.hw.vblank_3d();
            }
            if self.hw.gpu.fifo_level() < 128 {
                self.hw.trigger_dma(7);
            }
            if line < 192 {
                self.hw.trigger_dma(3);
            }
            self.run_until(start + u64::from(line) * 4260 + 3072);
            if line < HEIGHT as u16 {
                let started = self.profile.is_some().then(std::time::Instant::now);
                if line == 0 {
                    self.hw.render_3d();
                }
                let drawn_3d = started.map(|s| s.elapsed());
                if line == 0 {
                    self.hw.start_2d();
                }
                // This line's turn: the line thread draws it, or it is drawn here.
                self.hw.lines_due = usize::from(line) + 1;
                if !self.hw.drawing_2d() {
                    self.hw.wait_3d(usize::from(line));
                    self.hw.video.render_line(usize::from(line));
                }
                if let (Some(profile), Some(started), Some(drawn_3d)) =
                    (self.profile.as_mut(), started, drawn_3d)
                {
                    profile.render3d += drawn_3d;
                    profile.video += started.elapsed() - drawn_3d;
                }
            }
            self.run_until(start + u64::from(line) * 4260 + 3212);
            self.hw.set_display_core(0, line, true);
            if line < 192 {
                self.hw.trigger_dma(2);
            }
            self.run_until(start + u64::from(line) * 4260 + 3226);
            self.hw.set_display_core(1, line, true);
            self.run_until(start + (u64::from(line) + 1) * 4260);
        }
        // The line thread hands the frame's lines over (it had vblank to finish them).
        let started = self.profile.is_some().then(std::time::Instant::now);
        self.hw.sync_2d();
        if let (Some(profile), Some(started)) = (self.profile.as_mut(), started) {
            profile.video += started.elapsed();
        }
        self.hw.video.frames += 1;
        self.hw.set_display_status(0, false);
    }

    fn run_until(&mut self, target: u64) {
        while self.hw.now < target {
            self.loops[0] += 1;
            if self.fault.is_some() {
                self.hw.advance(target);
                self.next_audio = (target / 2048 + 1) * 2048;
                break;
            }
            // DMA remains active while a CPU is in HALT or IntrWait.
            for c in 0..2 {
                if !self.hw.dma_hot[c] {
                    continue;
                }
                let tcm = Tcm::from_cpu(&self.cpus[0]);
                let stolen = BusView {
                    hw: &mut self.hw,
                    core: c,
                    tcm,
                }
                .dma();
                if stolen != 0 {
                    self.ready[c] = self.ready[c]
                        .max(self.hw.now)
                        .saturating_add(stolen * if c == 0 { 1 } else { 2 });
                }
            }
            let mut runnable = [false; 2];
            let mut cpu_next = u64::MAX;
            for (c, run) in runnable.iter_mut().enumerate() {
                let port = &self.hw.ports[c];
                if port.requested & port.ie != 0 {
                    self.cpus[c].halted = false;
                }
                *run = !self.cpus[c].halted;
                if *run && self.ready[c].max(self.hw.now) < cpu_next {
                    cpu_next = self.ready[c].max(self.hw.now);
                }
            }
            let next = cpu_next
                .min(self.hw.next_service)
                .min(self.next_audio)
                .min(target);
            if next >= target {
                self.hw.advance(next);
            } else {
                self.hw.advance_lazy(next);
            }
            if next == self.next_audio {
                self.hw.sample_audio();
                self.next_audio += 2048;
            }
            if next >= target {
                break;
            }
            for (c, &run) in runnable.iter().enumerate() {
                if !run || self.ready[c] > next {
                    continue;
                }
                let core = if c == 0 { Core::Arm9 } else { Core::Arm7 };
                let scale = if c == 0 { 1 } else { 2 };
                let other = 1 - c;
                // A burst: this CPU goes on while nothing else could come
                // first. Anything an instruction sets in motion (a due
                // service, DMA, the other CPU waking or its turn) ends it, so
                // the order of events is the one-instruction-a-turn loop's.
                let mut now = next;
                loop {
                    let port = &self.hw.ports[c];
                    if port.ime && port.requested & port.ie != 0 && self.cpus[c].cpsr & 0x80 == 0 {
                        self.cpus[c].irq();
                    }
                    let tcm = Tcm::from_cpu(&self.cpus[0]);
                    if tcm.control != self.tcm_seen[0] || tcm.dtcm != self.tcm_seen[1] || tcm.itcm != self.tcm_seen[2] {
                        // The TCMs moved: code that was in RAM may be in ITCM now, or the reverse.
                        self.tcm_seen = [tcm.control, tcm.dtcm, tcm.itcm];
                        self.hw.remap_code(Some(tcm));
                    }
                    let mut bus = BusView {
                        hw: &mut self.hw,
                        core: c,
                        tcm,
                    };
                    if self.wait_mask[c] != 0 && self.cpus[c].cpsr & 0x1f == self.wait_mode[c] {
                        let location = if c == 0 {
                            tcm.dtcm_base() + 0x3ff8
                        } else {
                            0x0380_fff8
                        };
                        let checked = bus.read32(location);
                        if checked & self.wait_mask[c] == 0 {
                            self.cpus[c].halted = true;
                            self.ready[c] = now + 1;
                            break;
                        }
                        bus.write32(location, checked & !self.wait_mask[c]);
                        self.wait_mask[c] = 0;
                    }
                    let address = self.cpus[c].r[15];
                    bus.hw.pc[c] = address;
                    if self.idle_skip && address == self.idle[c].head {
                        // At the head of a loop: is the trip just made one that changed nothing?
                        let idle = &mut self.idle[c];
                        let cpu = &self.cpus[c];
                        if !idle.armed {
                            idle.snapshot(cpu, bus.hw.impure, now);
                        } else if idle.holdoff > 0 {
                            idle.holdoff -= 1;
                        } else if idle.unchanged(cpu, bus.hw.impure) {
                            let trip = now - idle.at;
                            let theirs = &bus.hw.ports[other];
                            let blocked = trip == 0
                                || bus.hw.dma_hot[0]
                                || bus.hw.dma_hot[1]
                                || bus.hw.watch.is_some()
                                || self.trace.is_some()
                                || (self.cpus[other].halted && theirs.requested & theirs.ie != 0);
                            if !blocked {
                                // The last time an instruction of the loop may end without the
                                // machine having to stop it, and a trip kept back to cross it.
                                let mut limit = bus.hw.next_service.min(self.next_audio).min(target);
                                if !self.cpus[other].halted {
                                    limit = limit.min(self.ready[other].max(bus.hw.now));
                                }
                                let trips = (limit.saturating_sub(1).saturating_sub(now) / trip).saturating_sub(1);
                                if trips > 0 {
                                    now += trips * trip;
                                    bus.hw.now = now;
                                    self.idle_skipped += trips * trip;
                                }
                            }
                            idle.misses = 0;
                            idle.snapshot(cpu, bus.hw.impure, now);
                        } else {
                            idle.misses = (idle.misses + 1).min(9);
                            idle.holdoff = (1 << idle.misses) - 1;
                            idle.snapshot(cpu, bus.hw.impure, now);
                            if self.jit.enabled {
                                self.jit.loop_changed(c == 0, address);
                            }
                        }
                    }
                    if let Some(trace) = self.trace.as_mut() {
                        if trace.ring.len() == trace.depth {
                            trace.ring.pop_front();
                        }
                        trace.ring.push_back((core, address, self.cpus[c].thumb()));
                    }
                    // A translated block, when one fits before the next event.
                    let jitted = if self.jit.enabled
                        && self.trace.is_none()
                        && bus.hw.watch.is_none()
                        && !bus.hw.dma_hot[0]
                        && !bus.hw.dma_hot[1]
                    {
                        // The first block only needs one CPU cycle before an event.
                        // A chain must also stop for the other CPU's turn. A tie
                        // goes to ARM9. The event is at most a scanline away.
                        let event = bus.hw.next_service.min(self.next_audio).min(target);
                        let remaining = event.saturating_sub(now) as u32;
                        let budget = remaining >> c;
                        let mut deadline = (remaining + c as u32) >> c;
                        if self.cpus[other].halted {
                            let theirs = &bus.hw.ports[other];
                            if theirs.requested & theirs.ie != 0 {
                                deadline = 0;
                            }
                        } else if self.ready[other] < event {
                            let gap = self.ready[other].saturating_sub(now) as u32;
                            deadline = (gap + 1) >> c;
                        }
                        self.jit.run(c == 0, &mut self.cpus[c], &mut bus, budget, deadline)
                    } else {
                        None
                    };
                    self.loops[1] += 1;
                    let step = match jitted {
                        Some(cycles) => {
                            // A block that may have written memory is not part of an idle loop.
                            bus.hw.impure += u64::from(self.jit.stored);
                            cpu::Step { cycles, trap: None }
                        }
                        None => {
                            self.loops[2] += 1;
                            self.cpus[c].step(&mut bus)
                        }
                    };
                    if self.idle_skip {
                        // A branch back a short way makes its target the loop head to watch.
                        let after = self.cpus[c].r[15];
                        if after <= address && address - after <= 128 && after != self.idle[c].head {
                            // The next snapshot overwrites all saved CPU state.
                            let idle = &mut self.idle[c];
                            idle.head = after;
                            idle.armed = false;
                            idle.misses = 0;
                            idle.holdoff = 0;
                        }
                    }
                    let mut spent = u64::from(step.cycles.max(1));
                    let mut special = false;
                    if let Some(trap) = step.trap {
                        special = true;
                        match trap {
                            Trap::Undefined { address, opcode } => {
                                self.fault = Some(Fault::UndefinedInstruction {
                                    core,
                                    address,
                                    opcode,
                                })
                            }
                            Trap::Swi(function) => {
                                match bios::swi(&mut self.cpus[c], &mut bus, function) {
                                    bios::Outcome::Done(cycles) => spent += u64::from(cycles),
                                    bios::Outcome::Wait(mask) => {
                                        self.wait_mask[c] = mask;
                                        self.wait_mode[c] = self.cpus[c].cpsr & 0x1f;
                                    }
                                    bios::Outcome::Unsupported => {
                                        self.fault = Some(Fault::UnsupportedBios {
                                            core,
                                            function,
                                            address,
                                        })
                                    }
                                }
                            }
                        }
                    }
                    if bus.hw.ports[c].halt_requested {
                        self.cpus[c].halted = true;
                        bus.hw.ports[c].halt_requested = false;
                        special = true;
                    }
                    let due = now.saturating_add(spent.saturating_mul(scale));
                    self.ready[c] = due;
                    if special || self.cpus[c].halted || self.fault.is_some() {
                        break;
                    }
                    // Whatever must run before this CPU's next instruction.
                    let event = self.hw.next_service.min(self.next_audio).min(target);
                    if due >= event || self.hw.dma_hot[0] || self.hw.dma_hot[1] {
                        break;
                    }
                    let theirs = &self.hw.ports[other];
                    if self.cpus[other].halted {
                        if theirs.requested & theirs.ie != 0 {
                            break;
                        }
                    } else {
                        let at = self.ready[other].max(self.hw.now);
                        if due > at || due == at && c == 1 {
                            break;
                        }
                    }
                    self.hw.now = due;
                    now = due;
                }
            }
        }
    }

    /// Two screens, top then bottom, RGB555 (red in the low five bits).
    pub fn frame(&self) -> &[u16] {
        self.hw.video.frame()
    }
    pub fn top_frame(&self) -> &[u16] {
        self.hw.video.top_frame()
    }
    pub fn bottom_frame(&self) -> &[u16] {
        self.hw.video.bottom_frame()
    }
    pub fn audio(&self) -> &[i16] {
        &self.hw.apu.samples
    }
    pub fn cycles(&self) -> u64 {
        self.hw.now
    }
    pub fn fault(&self) -> Option<&Fault> {
        self.fault.as_ref()
    }
    pub fn header(&self) -> &Header {
        &self.hw.cart.header
    }
    pub fn rom(&self) -> &std::sync::Arc<dyn Rom> {
        &self.hw.cart.rom
    }
    pub fn read_rom(&self, address: usize) -> u8 {
        self.hw.cart.read_rom(address)
    }
    pub fn registers(&self, core: Core) -> Registers {
        let cpu = &self.cpus[usize::from(core == Core::Arm7)];
        Registers {
            r: cpu.r,
            cpsr: cpu.cpsr,
        }
    }
    pub fn set_touch(&mut self, position: Option<(u16, u16)>) {
        self.hw.spi.set_touch(position);
    }
    /// The cartridge-visible console RTC, in Unix seconds supplied by a host.
    pub fn set_clock(&mut self, seconds: u64) {
        self.hw.rtc.set_clock(seconds);
    }
    /// Moves the real-time clock on by time the machine did not run (while suspended or after loading state).
    pub fn pass_time(&mut self, seconds: u64) {
        self.hw.rtc.advance(seconds.saturating_mul(crate::rtc::MASTER_HZ));
    }
    pub fn set_backup_kind(&mut self, kind: BackupKind) {
        self.hw.cart.set_backup_kind(kind);
    }
    pub fn save_data(&self) -> &[u8] {
        self.hw.cart.save_data()
    }
    pub fn load_save_data(&mut self, data: &[u8]) -> Result<(), Error> {
        self.hw.cart.load_save_data(data)
    }

    /// Physical main RAM, independent of any overlay configured by the ARM9.
    pub fn main_ram(&self) -> &[u8] {
        &self.hw.main
    }
    /// Physical ARM9 data TCM, including when its CPU window is disabled.
    pub fn data_tcm(&self) -> &[u8] {
        &self.hw.dtcm
    }

    /// Debugger reads without bus side effects; I/O reads return zero.
    pub fn peek(&self, core: Core, address: u32) -> u8 {
        self.hw.peek(
            usize::from(core == Core::Arm7),
            Tcm::from_cpu(&self.cpus[0]),
            address,
        )
    }
    /// Switches the dynamic recompiler on or off (it runs only on a 32-bit ARM host, where
    /// `jit_supported` says so; elsewhere the interpreter runs alone either way).
    pub fn enable_jit(&mut self, on: bool) {
        self.jit.enabled = on;
    }
    pub fn jit_supported() -> bool {
        jit::Jit::supported()
    }
    /// Counters of the recompiler's blocks and runs.
    pub fn jit_stats(&self) -> jit::Stats {
        self.jit.stats
    }
    /// Keeps the last `depth` executed instructions (0 turns it off).
    pub fn trace_execution(&mut self, depth: usize) {
        self.trace = (depth != 0).then(|| Trace {
            depth,
            ring: Default::default(),
        });
    }
    /// The recorded instructions, oldest first: core, address, Thumb state.
    pub fn execution_trace(&self) -> Vec<(Core, u32, bool)> {
        self.trace
            .as_ref()
            .map_or_else(Vec::new, |t| t.ring.iter().copied().collect())
    }
    /// Logs every byte write into `range` as (core, writer's PC, address, value);
    /// an empty range turns it off. Holds at most 100 000 entries.
    pub fn watch_writes(&mut self, range: std::ops::Range<u32>) {
        self.hw.watch = (!range.is_empty()).then(|| {
            Box::new(hardware::Watch {
                range,
                log: Vec::new(),
            })
        });
    }
    /// What the write watch caught so far.
    pub fn watched_writes(&self) -> Vec<(Core, u32, u32, u8)> {
        self.hw.watch.as_ref().map_or_else(Vec::new, |w| {
            w.log
                .iter()
                .map(|&(c, pc, a, v)| (if c == 0 { Core::Arm9 } else { Core::Arm7 }, pc, a, v))
                .collect()
        })
    }
    /// Counts accesses to addresses and registers nothing models, per core
    /// (`true` = write). Turning it on clears the counts.
    pub fn trace_unmodelled(&mut self, on: bool) {
        self.hw.io_trace = on.then(Default::default);
    }
    /// Unmodelled accesses seen so far: (core, address, write, count).
    pub fn unmodelled_accesses(&self) -> Vec<(Core, u32, bool, u64)> {
        self.hw.io_trace.as_ref().map_or_else(Vec::new, |t| {
            t.iter()
                .map(|(&(core, address, write), &n)| {
                    (if core == 0 { Core::Arm9 } else { Core::Arm7 }, address, write, n)
                })
                .collect()
        })
    }
    /// One line per polygon of the frame being drawn: vertex count, attribute
    /// word, texture parameter, screen box, depth and w ranges.
    pub fn describe_polygons(&self) -> Vec<String> {
        self.hw
            .frame3d
            .polygons
            .0
            .iter()
            .map(|p| {
                let v = &p.verts[..usize::from(p.count)];
                let range = |f: &dyn Fn(&gpu3d::Vertex) -> i32| {
                    (v.iter().map(f).min().unwrap_or(0), v.iter().map(f).max().unwrap_or(0))
                };
                format!(
                    "n={} attr={:08x} tex={:08x} x={:?} y={:?} depth={:x?} w={:x?} color0={:?}{}",
                    p.count,
                    p.attr,
                    p.tex_param,
                    range(&|v| v.screen[0]),
                    range(&|v| v.screen[1]),
                    range(&|v| v.depth),
                    range(&|v| v.pos[3]),
                    v[0].color,
                    if p.translucent { " translucent" } else { "" }
                )
            })
            .collect()
    }
    pub fn geometry_commands(&self) -> u64 {
        self.hw.geometry_commands
    }
    pub fn debug_status(&self) -> String {
        format!(
            "cycles={} ARM9={:08x} ARM7={:08x} IME={:?} IE={:08x?} IF={:08x?} IPC={:04x?} FIFO={:04x?} DISPCNT={:08x} WRAM={} card_active={} geometry_writes={} swaps={} polygons={} gxstat={:08x} gx_irqs={} fault={:?}",
            self.cycles(),
            self.cpus[0].r[15],
            self.cpus[1].r[15],
            self.hw.ports.each_ref().map(|p| p.ime),
            self.hw.ports.each_ref().map(|p| p.ie),
            self.hw.ports.each_ref().map(|p| p.requested),
            [self.hw.ipc.sync_read(0), self.hw.ipc.sync_read(1)],
            [self.hw.ipc.control_read(0), self.hw.ipc.control_read(1)],
            u32::from_le_bytes(self.hw.video.regs[..4].try_into().unwrap()),
            self.hw.wramcnt,
            self.hw.cart.transfer_active(),
            self.geometry_commands(),
            self.hw.gpu.swaps(),
            self.hw.frame3d.polygons.0.len(),
            self.hw.gpu.status(),
            self.hw.gpu.irq_fires,
            self.fault()
        )
    }
    pub fn save_state(&self) -> Vec<u8> {
        let mut out = b"SOLNDS\x06".to_vec();
        self.hw.cart.hash.save(&mut out);
        0u64.save(&mut out);
        self.save(&mut out);
        let hash = checksum(&out[23..]);
        out[15..23].copy_from_slice(&hash.to_le_bytes());
        out
    }
    /// Loading is transactional. A different game or corrupt state leaves
    /// the current machine untouched, including its picture and sound.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), Error> {
        // (Between frames no 2D lines or 3D frame are being drawn; this only makes sure.)
        self.hw.sync_2d();
        self.hw.finish_3d();
        let mut input = data;
        if savestate::take(&mut input, 7).map_err(|_| Error::BadState)? != b"SOLNDS\x06" {
            return Err(Error::BadState);
        }
        let mut hash = 0u64;
        hash.load(&mut input).map_err(|_| Error::BadState)?;
        if hash != self.hw.cart.hash {
            return Err(Error::OtherGame);
        }
        let mut payload_hash = 0u64;
        payload_hash.load(&mut input).map_err(|_| Error::BadState)?;
        if checksum(input) != payload_hash {
            return Err(Error::BadState);
        }
        let mut machine = self.clone();
        machine.load(&mut input).map_err(|_| Error::BadState)?;
        if !input.is_empty()
            || !machine.hw.ipc.valid()
            || !machine.hw.rtc.valid()
            || machine.hw.wramcnt > 3
            || machine.hw.video.line >= 263
            || machine.next_audio <= machine.hw.now
            || machine.next_audio - machine.hw.now > 2048
        {
            return Err(Error::BadState);
        }
        machine.hw.apu.samples.clear();
        machine.hw.after_load();
        *self = machine;
        Ok(())
    }
}
