//! Versioned, transactional snapshots using the workspace's state primitives.

use crate::{Cpu, Fpu, GameCube, RAM_SIZE};
use savestate::{State, state, take};
use std::{error::Error, fmt};

const MAGIC: &[u8; 8] = b"SOL-GC\0\0";
const VERSION: u32 = 16;
// 32 GPRs, PC, LR, CTR, CR, XER; followed by the instruction count, the
// clocks the devices lag behind the CPU, and RAM.
const STATE_SIZE: usize =
    MAGIC.len() + 4 + 37 * 4 + 4 + 8 + 1 + 4096 + 64 + 1 + 1 + 516 + 8 + 4 + RAM_SIZE;

state!(Cpu {
    gpr,
    pc,
    lr,
    ctr,
    cr,
    xer,
    msr,
    time_base,
    time_base_phase,
    spr,
    segment,
    decrementer_pending,
    reservation
});

state!(Fpu { registers, fpscr });

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateError {
    InvalidLength { expected: usize, actual: usize },
    InvalidMagic,
    UnsupportedVersion(u32),
    InvalidPayload,
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength { expected, actual } => {
                write!(f, "save state has {actual} bytes; expected {expected}")
            }
            Self::InvalidMagic => write!(f, "not a Sol OS GameCube save state"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported GameCube save state version {version}")
            }
            Self::InvalidPayload => write!(f, "invalid GameCube save state payload"),
        }
    }
}

impl Error for StateError {}

impl GameCube {
    /// An instruction budget can end in a straight-line block past the
    /// device deadline. Wait for a branch before yielding to a save menu.
    pub fn snapshot_ready(&self) -> bool {
        self.lag < crate::SLICE
    }

    /// Saves all implemented guest state. The format is little-endian, as in
    /// the other Sol OS cores; bytes inside guest RAM remain big-endian.
    pub fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(STATE_SIZE + 4);
        out.extend_from_slice(MAGIC);
        VERSION.save(&mut out);
        self.cpu.save(&mut out);
        self.fpu.save(&mut out);
        self.instructions.save(&mut out);
        self.lag.save(&mut out);
        self.memory.devices.gx.wait_for_ram();
        out.extend_from_slice(self.memory.ram());
        self.memory.save_extra(&mut out);
        self.memory.devices.save_ports(&mut out);
        out
    }

    /// Validates the complete snapshot before changing the running machine.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), StateError> {
        if bytes.len() < STATE_SIZE || bytes.len() > 128 * 1024 * 1024 {
            return Err(StateError::InvalidLength {
                expected: STATE_SIZE,
                actual: bytes.len(),
            });
        }
        let mut input = bytes;
        let bad = |_| StateError::InvalidPayload;
        if take(&mut input, MAGIC.len()).map_err(bad)? != MAGIC {
            return Err(StateError::InvalidMagic);
        }
        let mut version = 0u32;
        version.load(&mut input).map_err(bad)?;
        if version != VERSION && version != 15 {
            return Err(StateError::UnsupportedVersion(version));
        }
        let mut cpu = Cpu::default();
        cpu.load(&mut input).map_err(bad)?;
        if cpu.time_base_phase >= 12 || cpu.reservation.is_some_and(|address| address & 31 != 0) {
            return Err(StateError::InvalidPayload);
        }
        let mut fpu = Fpu::default();
        fpu.load(&mut input).map_err(bad)?;
        let mut instructions = 0u64;
        instructions.load(&mut input).map_err(bad)?;
        let mut lag = 0u32;
        lag.load(&mut input).map_err(bad)?;
        if lag >= crate::SLICE {
            return Err(StateError::InvalidPayload);
        }
        let ram = take(&mut input, RAM_SIZE).map_err(bad)?;
        self.memory.devices.gx.wait_for_ram();
        let mut memory = self.memory.clone();
        memory.ram_mut().copy_from_slice(ram);
        memory.load_extra(&mut input).map_err(bad)?;
        memory.devices.load_ports(&mut input, version).map_err(bad)?;
        if !input.is_empty() {
            return Err(StateError::InvalidPayload);
        }
        // The renderer is the host's, kept across a load; the loaded EFB goes to it before it draws.
        let gpu = self.memory.devices.gx.take_gpu();
        memory.devices.gx.put_gpu(gpu);
        self.memory = memory;
        // RAM has changed: translated blocks must look at their source again.
        let code_epoch = self.cpu.code_epoch.get().wrapping_add(1);
        self.cpu = cpu;
        self.cpu.code_epoch.set(code_epoch);
        self.cpu.sync_mmu(&mut self.memory);
        self.fpu = fpu;
        self.instructions = instructions;
        self.lag = lag;
        Ok(())
    }
}
