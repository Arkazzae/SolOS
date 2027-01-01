//! Direct disc bootstrap using the documented low-memory environment.
//! The disc's own entry code initializes its stack and small-data registers.
//! Register/low-memory references: Dolphin Boot_BS2Emu.cpp SetupGCMemory,
//! SetupBAT and SetupHID; values describe hardware state, not game patches.

use crate::{DolError, GameCube, MemoryError, RAM_SIZE};
use std::{error::Error, fmt};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootError {
    Dol(DolError),
    Memory(MemoryError),
    Invalid(&'static str),
}

impl fmt::Display for BootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dol(error) => write!(f, "disc executable: {error}"),
            Self::Memory(error) => write!(f, "disc boot memory: {error}"),
            Self::Invalid(reason) => write!(f, "invalid disc bootstrap: {reason}"),
        }
    }
}

impl Error for BootError {}
impl From<DolError> for BootError {
    fn from(error: DolError) -> Self {
        Self::Dol(error)
    }
}
impl From<MemoryError> for BootError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

impl GameCube {
    /// Boot a disc's executable, header/BI2 and FST provided by the host.
    /// Runtime reads still require the host's attached read-only disc.
    pub fn from_disc_parts(dol: &[u8], header: &[u8], fst: &[u8]) -> Result<Self, BootError> {
        if header.len() < 0x2440 || header[0x1c..0x20] != 0xc233_9f3du32.to_be_bytes() {
            return Err(BootError::Invalid("missing GameCube disc header and BI2"));
        }
        let word = |at| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
        if fst.len() != word(0x428) as usize || fst.len() < 12 {
            return Err(BootError::Invalid("FST size disagrees with disc header"));
        }
        let fst_reserve = word(0x42c).max(fst.len() as u32);
        if fst_reserve > 8 * 1024 * 1024 {
            return Err(BootError::Invalid("FST reservation exceeds RAM budget"));
        }
        let bi2_address = 0x817f_e000u32;
        let fst_address = bi2_address
            .checked_sub(fst_reserve)
            .ok_or(BootError::Invalid("FST address underflow"))?
            & !31;
        // Validate that the high-memory boot structures do not overwrite code/data.
        if dol.len() < 0x100 {
            return Err(BootError::Invalid("truncated DOL header"));
        }
        for index in 0..18 {
            let at = 0x48 + index * 4;
            let address = u32::from_be_bytes(dol[at..at + 4].try_into().unwrap());
            let at = 0x90 + index * 4;
            let size = u32::from_be_bytes(dol[at..at + 4].try_into().unwrap());
            if size != 0 {
                let end = (address & 0x3fff_ffff)
                    .checked_add(size)
                    .ok_or(BootError::Invalid("section overflow"))?;
                if end > (fst_address & 0x3fff_ffff) {
                    return Err(BootError::Invalid("DOL overlaps FST/BI2 reservation"));
                }
            }
        }
        let mut gc = Self::from_dol(dol)?;
        gc.memory.devices.set_disc_present(true);
        gc.memory.write_bytes(0, &header[..0x20])?;
        gc.memory.write_bytes(bi2_address, &header[0x440..0x2440])?;
        gc.memory.write_bytes(fst_address, fst)?;
        for (address, value) in [
            (0x20, 0x0d15_ea5e),
            (0x24, 1),
            (0x28, RAM_SIZE as u32),
            (0x2c, 0x1000_0006),
            // Arena low is the OS's to set; the arena ends where the
            // apploader put the FST (old Dolphin's emulated BIOS).
            (0x30, 0),
            (0x34, fst_address),
            (0x38, fst_address),
            (0x3c, fst_reserve),
            (0xcc, u32::from(header[3] == b'P')),
            (0xd0, 0x0100_0000),
            (0xf0, RAM_SIZE as u32),
            (0xf4, bi2_address),
            (0xf8, 162_000_000),
            (0xfc, 486_000_000),
        ] {
            gc.memory.write_u32(address, value)?;
        }
        for vector in [0x300, 0x800, 0xc00] {
            gc.memory.write_u32(vector, 0x4c00_0064)?; // rfi until OS installs handlers
        }
        gc.cpu.msr = 0x2032;
        gc.cpu.gpr[1] = 0x8156_6550;
        gc.cpu.gpr[2] = 0x8146_5cc0;
        gc.cpu.gpr[13] = 0x8146_5320;
        gc.cpu.spr[22] = u32::MAX;
        gc.cpu.spr[1008] = 0x0011_c464; // HID0
        gc.cpu.spr[1009] = 0x8000_0000; // HID1
        gc.cpu.spr[920] = 0xe000_0000; // HID2: paired singles + quantized loads
        for (spr, value) in [
            (528, 0x8000_1fff),
            (529, 2),
            (536, 0x8000_1fff),
            (537, 2),
            (538, 0xc000_1fff),
            (539, 0x2a),
        ] {
            gc.cpu.spr[spr] = value;
        }
        Ok(gc)
    }
}

/// Where the IPL loads the disc's apploader, and where the apploader is
/// given a report function (a `blr`) and its three outputs.
const APPLOADER: u32 = 0x8120_0000;
const REPORT: u32 = 0x8130_0000;
/// The most instructions one apploader call may take before the boot is
/// called stuck (they take thousands).
const CALL_BUDGET: u64 = 200_000_000;

impl GameCube {
    /// Boots a disc as the console's IPL does, with the disc's own apploader:
    /// the low memory the IPL leaves, then the apploader's entry, init, main
    /// (which asks for the program, the FST and BI2 to be read, one range at
    /// a time) and close, which gives the program's entry point. The
    /// apploader leaves the arena, FST and BI2 information the game's OS
    /// expects. `read` gives disc bytes (Dolphin's EmulatedBS2_GC and
    /// RunApploader are the reference).
    pub fn boot_disc(read: &mut dyn FnMut(u64, &mut [u8]) -> Result<(), ()>) -> Result<Self, BootError> {
        let mut header = [0u8; 0x440];
        read(0, &mut header).map_err(|()| BootError::Invalid("disc header does not read"))?;
        if header[0x1c..0x20] != 0xc233_9f3du32.to_be_bytes() {
            return Err(BootError::Invalid("missing GameCube disc header"));
        }
        let mut gc = Self::new();
        gc.memory.devices.set_disc_present(true);
        gc.memory.write_bytes(0, &header[..0x20])?;
        let ntsc = header[3] != b'P';
        for (address, value) in [
            (0x20, 0x0d15_ea5e),
            (0x28, RAM_SIZE as u32),
            (0x2c, 0x1000_0006),
            (0xcc, u32::from(!ntsc)),
            (0xd0, 0x0100_0000),
            (0xf8, 162_000_000),
            (0xfc, 486_000_000),
        ] {
            gc.memory.write_u32(address, value)?;
        }
        for vector in [0x300, 0x800, 0xc00] {
            gc.memory.write_u32(vector, 0x4c00_0064)?; // rfi until the OS installs handlers
        }
        gc.cpu.msr = 0x2032;
        gc.cpu.spr[1008] = 0x0011_c464; // HID0
        gc.cpu.spr[1009] = 0x8000_0000; // HID1
        gc.cpu.spr[920] = 0xe000_0000; // HID2: paired singles + quantized loads
        for (spr, value) in [(528, 0x8000_1fff), (529, 2), (536, 0x8000_1fff), (537, 2), (538, 0xc000_1fff), (539, 0x2a)] {
            gc.cpu.spr[spr] = value;
        }
        gc.cpu.spr[22] = u32::MAX;
        (gc.cpu.gpr[1], gc.cpu.gpr[2], gc.cpu.gpr[13]) =
            if ntsc { (0x8156_6550, 0x8146_5cc0, 0x8146_5320) } else { (0x815e_dca8, 0x814b_5b20, 0x814b_4fc0) };

        let mut loader = [0u8; 0x20];
        read(0x2440, &mut loader).map_err(|()| BootError::Invalid("apploader header does not read"))?;
        let word = |at: usize| u32::from_be_bytes(loader[at..at + 4].try_into().unwrap());
        let (entry, size, trailer) = (word(0x10), word(0x14), word(0x18));
        let length = size.checked_add(trailer).filter(|&n| n > 0 && n <= 0x10_0000);
        let length = length.ok_or(BootError::Invalid("apploader size"))? as usize;
        let mut code = vec![0u8; length];
        read(0x2460, &mut code).map_err(|()| BootError::Invalid("apploader does not read"))?;
        gc.memory.write_bytes(APPLOADER, &code)?;

        let functions = 0x8000_3100;
        (gc.cpu.gpr[3], gc.cpu.gpr[4], gc.cpu.gpr[5]) = (functions, functions + 4, functions + 8);
        gc.call(entry)?;
        let init = gc.memory.read_u32(functions)?;
        let main = gc.memory.read_u32(functions + 4)?;
        let close = gc.memory.read_u32(functions + 8)?;
        gc.memory.write_u32(REPORT, 0x4e80_0020)?; // blr
        gc.cpu.gpr[3] = REPORT;
        gc.call(init)?;
        loop {
            (gc.cpu.gpr[3], gc.cpu.gpr[4], gc.cpu.gpr[5]) = (REPORT + 4, REPORT + 8, REPORT + 12);
            gc.call(main)?;
            if gc.cpu.gpr[3] == 0 {
                break;
            }
            let address = gc.memory.read_u32(REPORT + 4)?;
            let length = gc.memory.read_u32(REPORT + 8)? as usize;
            let offset = u64::from(gc.memory.read_u32(REPORT + 12)?);
            if length > RAM_SIZE {
                return Err(BootError::Invalid("apploader asked for an impossible read"));
            }
            let mut bytes = vec![0u8; length];
            read(offset, &mut bytes).map_err(|()| BootError::Invalid("apploader's disc read failed"))?;
            gc.memory.write_bytes(address, &bytes)?;
        }
        gc.call(close)?;
        gc.cpu.pc = gc.cpu.gpr[3];
        gc.cpu.lr = 0;
        Ok(gc)
    }

    /// Runs the guest function at `address` until it returns to LR 0.
    fn call(&mut self, address: u32) -> Result<(), BootError> {
        self.cpu.pc = address;
        self.cpu.lr = 0;
        for _ in 0..CALL_BUDGET {
            if self.cpu.pc == 0 {
                return Ok(());
            }
            self.step().map_err(|_| BootError::Invalid("the apploader stopped on a CPU fault"))?;
        }
        Err(BootError::Invalid("the apploader did not return"))
    }
}
