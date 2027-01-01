//! GameCube emulation: Gekko execution, direct disc boot and Flipper devices.
//!
//! The core performs no host I/O. Disc DMA requests are serviced by the host.
//! Hardware coverage is still partial; starting a disc is not proof of gameplay.

mod boot;
pub mod card;
pub mod cpu;
pub mod devices;
pub mod dol;
pub mod dsp;
pub mod fpu;
pub mod gx;
pub mod jit;
pub mod memory;
pub mod phase;
mod pool;
mod state;
mod video;

pub use boot::BootError;
pub use card::{CardError, MemoryCard};
pub use cpu::{Cpu, CpuError};
pub use dol::{DolError, DolInfo};
pub use fpu::Fpu;
pub use memory::{Memory, MemoryError, RAM_SIZE};
pub use state::StateError;
pub use video::VideoFrame;

/// Why a bounded execution call returned. A budget is not a guest halt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    BudgetExhausted,
    CpuFault(CpuError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunReport {
    /// Successfully completed instructions in this call, excluding a fault.
    pub executed: u64,
    pub stop: StopReason,
}

/// Clocks the CPU runs before the devices catch up with it and interrupts are looked at, at the
/// next branch, as Dolphin's CoreTiming runs the CPU in slices. Enabling interrupts (MSR.EE) catches
/// up at once.
const SLICE: u32 = 64;
/// The most clocks a catch-up a translated block makes itself may take: past this it leaves.
#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux"))), allow(dead_code))]
const QUIET_TICK: u32 = SLICE + 128;

/// Primary opcodes `Cpu::execute` runs itself, a bit each: compares with immediates (10, 11),
/// addi and addis (14, 15), bc and b (16, 18), rlwinm (21), ori and oris (24, 25), and loads and
/// stores of words, bytes and halves (32-34, 36-38, 40, 44); all one clock in `clocks`. It runs
/// bclr (19), cmp, cmpl, add and or (31) too, which `step` checks apart.
const COMMON: u64 = 1 << 10 | 1 << 11 | 1 << 14 | 1 << 15 | 1 << 16 | 1 << 18 | 1 << 21 | 1 << 24 | 1 << 25
    | 1 << 32 | 1 << 33 | 1 << 34 | 1 << 36 | 1 << 37 | 1 << 38 | 1 << 40 | 1 << 44;

/// The clocks an instruction takes, as Dolphin counts them (PPCTables' cycles): most take one;
/// multiplies, divides, multiple loads and stores, cache and system operations take more. The
/// devices and timers run on these clocks, so the CPU gets through as much in a frame as a
/// GameCube's does, and games whose frames race the video interface see the same order.
/// Whether the devices may catch up after `instruction`: at a branch, once a slice's clocks have
/// passed, as a translated block ends at one and need not check after each of its instructions.
#[inline]
fn is_branch(instruction: u32) -> bool {
    match instruction >> 26 {
        16 | 18 => true,
        19 => matches!((instruction >> 1) & 1023, 16 | 528),
        _ => false,
    }
}

fn clocks(instruction: u32) -> u32 {
    let a_form = (instruction >> 1) & 31;
    let x_form = (instruction >> 1) & 1023;
    match instruction >> 26 {
        4 if a_form == 18 => 17,                    // ps_div
        4 if a_form == 26 => 2,                     // ps_rsqrte
        7 => 3,                                     // mulli
        17 => 2,                                    // sc
        19 if x_form == 50 => 2,                    // rfi
        31 => match x_form & 511 {
            // divw, divwu (with or without OE), mullw, mulhw, mulhwu.
            491 | 459 => 40,
            235 | 75 | 11 => 5,
            _ => match x_form {
                54 | 86 | 470 | 758 | 1014 => 5,    // dcbst, dcbf, dcbi, dcba, dcbz
                278 | 246 | 4 | 467 => 2,           // dcbt, dcbtst, tw, mtspr
                982 => 4,                           // icbi
                595 | 659 | 598 => 3,               // mfsr, mfsrin, sync
                _ => 1,
            },
        },
        46 | 47 => 11,                              // lmw, stmw
        59 if a_form == 18 => 17,                   // fdivs
        63 if matches!(x_form, 38 | 70 | 134 | 711) => 3, // mtfsb1, mtfsb0, mtfsfi, mtfsf
        63 if a_form == 18 => 31,                   // fdiv
        _ => 1,
    }
}

/// A RAM-only machine. There is no `run_frame` until video timing exists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GameCube {
    cpu: Cpu,
    fpu: Fpu,
    memory: Memory,
    instructions: u64,
    /// CPU clocks run since the devices last caught up.
    lag: u32,
    /// Whether the devices caught up since `run_slice` last looked.
    caught_up: memory::Host<bool>,
    /// Clocks of catch-ups the JIT's blocks made themselves, not yet given to the devices.
    owed: memory::Host<u32>,
    /// Where an idle loop was last seen to start (see `run_slice`).
    idle_loop: memory::Host<u32>,
    /// The dynarec (host state: never saved or compared).
    pub jit: jit::Jit,
}

impl GameCube {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_dol(image: &[u8]) -> Result<Self, DolError> {
        let mut memory = Memory::new();
        let info = dol::load(image, &mut memory)?;
        Ok(Self {
            cpu: Cpu {
                pc: info.entry_point,
                ..Cpu::default()
            },
            fpu: Fpu::default(),
            memory,
            instructions: 0,
            lag: 0,
            caught_up: memory::Host::default(),
            owed: memory::Host::default(),
            idle_loop: memory::Host::default(),
            jit: jit::Jit::default(),
        })
    }

    /// Reset and load another DOL. Invalid input leaves this machine intact.
    pub fn load_dol(&mut self, image: &[u8]) -> Result<(), DolError> {
        *self = Self::from_dol(image)?;
        Ok(())
    }

    pub fn cpu(&self) -> &Cpu {
        &self.cpu
    }

    /// Debugger access; no firmware register initialization is implied.
    pub fn cpu_mut(&mut self) -> &mut Cpu {
        &mut self.cpu
    }

    pub fn fpu(&self) -> &Fpu {
        &self.fpu
    }

    pub fn fpu_mut(&mut self) -> &mut Fpu {
        &mut self.fpu
    }

    pub fn memory(&self) -> &Memory {
        &self.memory
    }

    pub fn memory_mut(&mut self) -> &mut Memory {
        &mut self.memory
    }

    /// Diagnostic instruction count, not Gekko clock cycles.
    pub fn instructions(&self) -> u64 {
        self.instructions
    }

    pub fn step(&mut self) -> Result<(), CpuError> {
        let pc = self.cpu.pc;
        if pc & 3 != 0 {
            return Err(CpuError::Memory {
                pc,
                source: MemoryError::Unaligned {
                    address: pc,
                    alignment: 4,
                },
            });
        }
        let instruction = match self.memory.read_u32(pc) {
            Ok(instruction) => instruction,
            // Code on a page the MMU has no entry for: the ISI exception, why in SRR1.
            Err(MemoryError::PageFault { protection, .. }) => {
                self.cpu.exception(0x400, pc, if protection { 0x0800_0000 } else { 0x4000_0000 });
                self.instructions = self.instructions.saturating_add(1);
                self.lag += 1;
                return Ok(());
            }
            Err(source) => return Err(CpuError::Memory { pc, source }),
        };
        let op = instruction >> 26;
        // The integer instructions games run most (see `Cpu::execute`) take a clock each and
        // leave MSR alone: no floating-point check, clock table or interrupt enabling to look at.
        let common = COMMON >> op & 1 != 0
            || match op {
                19 => (instruction >> 1) & 1023 == 16,
                31 => matches!((instruction >> 1) & 1023, 0 | 32 | 266 | 444),
                _ => false,
            };
        if common {
            if let Err(error) = self.cpu.execute(&mut self.memory, instruction) {
                self.data_fault(pc, error)?;
            }
            self.instructions += 1;
            self.lag += 1;
            if self.lag >= SLICE && is_branch(instruction) {
                self.catch_up();
                if let Some(message) = self.memory.devices.take_gpu_fault() {
                    return Err(CpuError::Memory { pc, source: MemoryError::Device { address: 0xcc00_8000, message } });
                }
            }
            return Ok(());
        }
        let interrupts_were_off = self.cpu.msr & cpu::MSR_EE == 0;
        let floating = matches!(op, 4 | 48..=61 | 63)
            || (op == 31
                && matches!(
                    (instruction >> 1) & 1023,
                    535 | 567 | 599 | 631 | 663 | 695 | 727 | 759 | 983
                ));
        let executed = if op == 4 && (instruction >> 1) & 1023 == 1014 {
            self.fpu.execute(&mut self.cpu, &mut self.memory, instruction).map(|()| self.cpu.pc = pc.wrapping_add(4))
        } else if floating {
            if self.cpu.msr & (1 << 13) == 0 {
                self.cpu.exception(0x800, pc, 0);
                Ok(())
            } else {
                self.fpu.execute(&mut self.cpu, &mut self.memory, instruction).map(|()| self.cpu.pc = pc.wrapping_add(4))
            }
        } else {
            self.cpu.execute(&mut self.memory, instruction)
        };
        if let Err(error) = executed {
            self.data_fault(pc, error)?;
        }
        self.instructions = self.instructions.saturating_add(1);
        self.lag += clocks(instruction);
        if (self.lag >= SLICE && is_branch(instruction)) || (interrupts_were_off && self.cpu.msr & cpu::MSR_EE != 0) {
            self.catch_up();
            if let Some(message) = self.memory.devices.take_gpu_fault() {
                return Err(CpuError::Memory { pc, source: MemoryError::Device { address: 0xcc00_8000, message } });
            }
        }
        Ok(())
    }

    /// A page the MMU found no entry for (or may not write) becomes the DSI exception, with the
    /// address in DAR and why in DSISR, and the instruction runs again after the handler; any
    /// other error stops the machine.
    fn data_fault(&mut self, pc: u32, error: CpuError) -> Result<(), CpuError> {
        let CpuError::Memory { source: MemoryError::PageFault { address, store, protection }, .. } = error else {
            return Err(error);
        };
        self.cpu.spr[cpu::SPR_DAR] = address;
        self.cpu.spr[cpu::SPR_DSISR] =
            if protection { 0x0800_0000 } else { 0x4000_0000 } | if store { 0x0200_0000 } else { 0 };
        self.cpu.exception(0x300, pc, 0);
        Ok(())
    }

    /// Gives the devices the clocks the CPU ran ahead, then takes an
    /// external or decrementer interrupt if one is due and enabled.
    pub fn catch_up(&mut self) {
        let _phase = phase::enter(phase::DEVICES);
        self.caught_up.set(true);
        let cycles = u64::from(std::mem::take(&mut self.lag)) + u64::from(self.owed.take());
        if cycles != 0 {
            self.cpu.tick(cycles);
            self.memory.tick(cycles);
        }
        if self.cpu.msr & cpu::MSR_EE != 0 {
            if self.memory.devices.interrupt_pending() {
                self.cpu.exception(0x500, self.cpu.pc, 0);
            } else if self.cpu.decrementer_pending {
                self.cpu.decrementer_pending = false;
                self.cpu.exception(0x900, self.cpu.pc, 0);
            }
        }
    }

    pub fn run(&mut self, budget: u64) -> RunReport {
        let mut executed = 0;
        while executed < budget {
            let (ran, result) = self.run_slice(budget - executed);
            executed += ran;
            if let Err(error) = result {
                return RunReport {
                    executed,
                    stop: StopReason::CpuFault(error),
                };
            }
        }
        RunReport {
            executed: budget,
            stop: StopReason::BudgetExhausted,
        }
    }

    /// Runs up to `budget` instructions as `step` would, and returns after one that let the
    /// devices catch up or read or wrote a device register (but for the write-gather pipe's FIFO
    /// port): only then may what a host looks after between instructions have changed (a field
    /// ended, a disc read was asked for, the UART wrote: `Devices::host_attention`), so a host that
    /// looks after each slice sees everything at the instruction it would have seen it at stepping;
    /// devices catching up with nothing for the host go on within the slice. Gives how many
    /// instructions ran, and the fault that stopped them.
    ///
    /// An idle loop (`idle_loop_at`) whose lap ran whole in the slice runs the same way every lap
    /// until the devices next catch up, as nothing else changes the word it polls: its laps up to
    /// that point are counted (instructions and clocks) instead of run. Games wait for interrupts
    /// in such loops, half of Mario Golf's and Mario Party 5's instructions.
    pub fn run_slice(&mut self, budget: u64) -> (u64, Result<(), CpuError>) {
        let _phase = phase::enter(phase::INTERPRETER);
        self.caught_up.take();
        self.memory.touched_devices.take();
        #[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
        let native = self.jit.enabled && jit::supported();
        let mut executed = 0;
        let fields = self.memory.devices.fields;
        // The idle loop's start when this slice last passed it: the instructions and clocks then.
        let mut lap: Option<(u64, u32)> = None;
        while executed < budget {
            #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux"))), allow(unused_mut))]
            let mut pc = self.cpu.pc;
            if self.idle_loop.get() != pc && self.idle_loop_at(pc).is_some() {
                self.idle_loop.set(pc);
            }
            if pc == self.idle_loop.get() {
                if let Some(len) = self.idle_loop_at(pc) {
                    // Observe a full lap in this slice before skipping: a device or the host
                    // may have changed the flag since the previous slice.
                    if let Some((instructions, lag)) = lap
                        && self.instructions == instructions + len as u64
                        && self.lag > lag
                    {
                        let clocks = self.lag - lag;
                        let laps = u64::from((SLICE - 1 - self.lag) / clocks).min((budget - executed) / len as u64);
                        self.instructions += laps * len as u64;
                        self.lag += laps as u32 * clocks;
                        executed += laps * len as u64;
                        if executed == budget {
                            break;
                        }
                    }
                    lap = Some((self.instructions, self.lag));
                }
            }
            // Translated blocks where they may run; native code touches no device (but the FIFO's
            // port) and only makes catch-ups that leave the devices nothing to do, so the slice goes
            // on, with the instruction they stopped at.
            #[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
            if native {
                let (ran, stop) = {
                    let _phase = phase::enter(phase::NATIVE);
                    self.run_blocks(budget - executed)
                };
                executed += ran;
                // The catch-up stepping would make after the block's last instruction.
                if stop == jit::Stop::CaughtUp {
                    self.catch_up();
                    if let Some(message) = self.memory.devices.take_gpu_fault() {
                        return (executed, Err(CpuError::Memory { pc, source: MemoryError::Device { address: 0xcc00_8000, message } }));
                    }
                    self.caught_up.take();
                    self.memory.touched_devices.take();
                    if self.memory.devices.host_attention(fields) {
                        break;
                    }
                    // A new slice, without going back to the host, which has nothing to look after.
                    lap = None;
                    continue;
                }
                if executed == budget {
                    break;
                }
                pc = self.cpu.pc;
            }
            // The instruction may read a device or the time base: they first get the clocks owed.
            #[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
            self.settle_clocks(0);
            #[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
            let word = if native { self.memory.read_u32(pc).unwrap_or(0) } else { 0 };
            if let Err(error) = self.step() {
                return (executed, Err(error));
            }
            executed += 1;
            #[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
            if native {
                self.jit.boundary = self.cpu.pc != pc.wrapping_add(4) || !jit::translated(word) || jit::ends(word);
                self.jit.stats.stepped += 1;
            }
            // A branch back over two or three instructions may close an idle loop.
            if (self.cpu.pc == pc.wrapping_sub(8) || self.cpu.pc == pc.wrapping_sub(12))
                && self.idle_loop.get() != self.cpu.pc
                && self.idle_loop_at(self.cpu.pc).is_some()
            {
                self.idle_loop.set(self.cpu.pc);
            }
            if self.caught_up.take() | self.memory.touched_devices.take() {
                if self.memory.devices.host_attention(fields) {
                    break;
                }
                lap = None;
            }
        }
        #[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
        self.settle_clocks(0);
        (executed, Ok(()))
    }

    /// How many catch-ups in a row may pass with nothing for the devices to do but count time, which
    /// the JIT's blocks then make themselves, each of at most `QUIET_TICK` clocks.
    #[cfg(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux")))]
    pub(crate) fn quiet_ticks(&self) -> u32 {
        // An interrupt waiting for MSR[EE] is taken at the first catch-up after it is set.
        if !self.memory.quiet() || self.cpu.decrementer_pending || self.memory.devices.interrupt_pending() {
            return 0;
        }
        let quiet = self.memory.devices.quiet_clocks().min(self.cpu.quiet_clocks());
        (quiet / u64::from(QUIET_TICK)).saturating_sub(1).min(u64::from(u32::MAX)) as u32
    }

    /// Adds to the clocks owed to the devices (see `quiet_ticks`).
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux"))), allow(dead_code))]
    pub(crate) fn owe_clocks(&mut self, clocks: u32) {
        self.owed.set(self.owed.get() + clocks);
    }

    /// Gives the devices the clocks owed to them, and `more`.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64", all(target_arch = "x86_64", target_os = "linux"))), allow(dead_code))]
    pub(crate) fn settle_clocks(&mut self, more: u32) {
        let cycles = u64::from(self.owed.take()) + u64::from(more);
        if cycles != 0 {
            let _phase = phase::enter(phase::DEVICES);
            self.cpu.tick(cycles);
            self.memory.tick(cycles);
        }
    }

    /// Whether `start` holds an idle loop waiting for a flag or device status, as Dolphin's idle
    /// skipping finds it: a load of a word, half or byte, a compare or bit-test of it and a
    /// conditional branch back to the load/setup, without touching CTR or LR. Such a lap changes
    /// nothing but the time while the polled word stays the same.
    pub fn idle_loop_at(&self, start: u32) -> Option<u32> {
        // Only code in the fixed RAM mapping, which reads have no side effects in.
        if start >> 25 != 0x8000_0000 >> 25 {
            return None;
        }
        let word = |offset: u32| self.memory.read_u32(start + offset).unwrap_or(0);

        // 3-instruction loop: load, compare/rlwinm., branch back 8 bytes
        let (load3, compare3, branch3) = (word(0), word(4), word(8));
        let data_reg3 = (load3 >> 21) & 31;
        let addr_reg3 = (load3 >> 16) & 31;
        if matches!(load3 >> 26, 32 | 34 | 40 | 42)
            && addr_reg3 != data_reg3
            && branch3 >> 26 == 16
            && branch3 & 0xffff == 0xfff8
            && (branch3 >> 21) & 4 != 0
        {
            let branch_cr_field = ((branch3 >> 16) & 31) >> 2;
            let is_compare = matches!(compare3 >> 26, 10 | 11)
                && (compare3 >> 16) & 31 == data_reg3
                && compare3 & (1 << 21) == 0
                && branch_cr_field == ((compare3 >> 23) & 7);
            let is_rlwinm_dot = compare3 >> 26 == 21
                && (compare3 & 1) != 0
                && ((compare3 >> 21) & 31) == data_reg3
                && ((compare3 >> 16) & 31) != addr_reg3
                && branch_cr_field == 0;
            if is_compare || is_rlwinm_dot {
                return Some(3);
            }
        }

        // 4-instruction loop: addi, load, compare/rlwinm., branch back 12 bytes
        let (inst0, inst1, inst2, branch4) = (word(0), word(4), word(8), word(12));
        if branch4 >> 26 == 16 && branch4 & 0xffff == 0xfff4 && (branch4 >> 21) & 4 != 0 {
            let addr_reg = (inst0 >> 21) & 31;
            let base_reg = (inst0 >> 16) & 31;
            let is_addi = inst0 >> 26 == 14 && addr_reg != base_reg;
            if is_addi && matches!(inst1 >> 26, 32 | 34 | 40 | 42) && (inst1 >> 16) & 31 == addr_reg {
                let data_reg = (inst1 >> 21) & 31;
                if data_reg != base_reg && data_reg != addr_reg {
                    let branch_cr_field = ((branch4 >> 16) & 31) >> 2;
                    let is_compare = matches!(inst2 >> 26, 10 | 11)
                        && ((inst2 >> 16) & 31) == data_reg
                        && inst2 & (1 << 21) == 0
                        && branch_cr_field == ((inst2 >> 23) & 7);
                    let is_rlwinm_dot = inst2 >> 26 == 21
                        && (inst2 & 1) != 0
                        && ((inst2 >> 21) & 31) == data_reg
                        && ((inst2 >> 16) & 31) != base_reg
                        && ((inst2 >> 16) & 31) != addr_reg
                        && branch_cr_field == 0;
                    if is_compare || is_rlwinm_dot {
                        return Some(4);
                    }
                }
            }
        }

        // 4-instruction loop started at load: load, compare/rlwinm., branch back 12 bytes (to start - 4), and addi at start - 4
        if start >= 4 {
            let setup = self.memory.read_u32(start.wrapping_sub(4)).unwrap_or(0);
            let (inst0, inst1, branch) = (word(0), word(4), word(8));
            if branch >> 26 == 16 && branch & 0xffff == 0xfff4 && (branch >> 21) & 4 != 0 {
                let setup_addr = (setup >> 21) & 31;
                let setup_base = (setup >> 16) & 31;
                let is_addi = setup >> 26 == 14 && setup_addr != setup_base;
                if is_addi && matches!(inst0 >> 26, 32 | 34 | 40 | 42) && (inst0 >> 16) & 31 == setup_addr {
                    let data_reg = (inst0 >> 21) & 31;
                    if data_reg != setup_base && data_reg != setup_addr {
                        let branch_cr_field = ((branch >> 16) & 31) >> 2;
                        let is_compare = matches!(inst1 >> 26, 10 | 11)
                            && ((inst1 >> 16) & 31) == data_reg
                            && inst1 & (1 << 21) == 0
                            && branch_cr_field == ((inst1 >> 23) & 7);
                        let is_rlwinm_dot = inst1 >> 26 == 21
                            && (inst1 & 1) != 0
                            && ((inst1 >> 21) & 31) == data_reg
                            && ((inst1 >> 16) & 31) != setup_base
                            && ((inst1 >> 16) & 31) != setup_addr
                            && branch_cr_field == 0;
                        if is_compare || is_rlwinm_dot {
                            return Some(4);
                        }
                    }
                }
            }
        }

        // 4-instruction loop started at compare/rlwinm.: compare/rlwinm., branch back 12 bytes (to start - 8), addi at start - 8, load at start - 4
        if start >= 8 {
            let setup = self.memory.read_u32(start.wrapping_sub(8)).unwrap_or(0);
            let load = self.memory.read_u32(start.wrapping_sub(4)).unwrap_or(0);
            let (inst0, branch) = (word(0), word(4));
            if branch >> 26 == 16 && branch & 0xffff == 0xfff4 && (branch >> 21) & 4 != 0 {
                let setup_addr = (setup >> 21) & 31;
                let setup_base = (setup >> 16) & 31;
                let is_addi = setup >> 26 == 14 && setup_addr != setup_base;
                if is_addi && matches!(load >> 26, 32 | 34 | 40 | 42) && (load >> 16) & 31 == setup_addr {
                    let data_reg = (load >> 21) & 31;
                    if data_reg != setup_base && data_reg != setup_addr {
                        let branch_cr_field = ((branch >> 16) & 31) >> 2;
                        let is_compare = matches!(inst0 >> 26, 10 | 11)
                            && ((inst0 >> 16) & 31) == data_reg
                            && inst0 & (1 << 21) == 0
                            && branch_cr_field == ((inst0 >> 23) & 7);
                        let is_rlwinm_dot = inst0 >> 26 == 21
                            && (inst0 & 1) != 0
                            && ((inst0 >> 21) & 31) == data_reg
                            && ((inst0 >> 16) & 31) != setup_base
                            && ((inst0 >> 16) & 31) != setup_addr
                            && branch_cr_field == 0;
                        if is_compare || is_rlwinm_dot {
                            return Some(4);
                        }
                    }
                }
            }
        }

        None
    }
}
