//! State is relative to the DOL in memory. Validate all records into
//! temporary storage before replacing the running CPU or any memory page.

use super::{Cpu, Fpu, Wii, devices::Devices};
use savestate::{BadState, State, state, take};

const TAG: &[u8; 8] = b"SOL-WII1";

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

impl Wii {
    pub(super) fn snapshot(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8192);
        out.extend_from_slice(TAG);
        self.image_crc.save(&mut out);
        self.cpu.save(&mut out);
        self.fpu.save(&mut out);
        self.memory.devices.save(&mut out);
        let reason = self.fault.as_deref().unwrap_or("").as_bytes();
        (reason.len() as u16).save(&mut out);
        out.extend_from_slice(reason);
        self.memory.ram.save_changes(&mut out);
        crc32fast::hash(&out).save(&mut out);
        out
    }

    pub(super) fn restore(&mut self, bytes: &[u8]) -> Result<(), BadState> {
        if !(16..=96 << 20).contains(&bytes.len()) || !bytes.starts_with(TAG) {
            return Err(BadState);
        }
        let (body, checksum) = bytes.split_at(bytes.len() - 4);
        if checksum != crc32fast::hash(body).to_le_bytes() || body[8..12] != self.image_crc.to_le_bytes() {
            return Err(BadState);
        }
        let input = &mut &body[12..];
        let mut cpu = Cpu::default();
        let mut fpu = Fpu::default();
        let mut devices = Devices::default();
        cpu.load(input)?;
        fpu.load(input)?;
        devices.load(input)?;
        let mut len = 0u16;
        len.load(input)?;
        if len > 1024
            || cpu.time_base_phase >= 12
            || !devices.audio.valid()
            || cpu.reservation.is_some_and(|r| r & 31 != 0)
            || (len == 0 && cpu.pc & 3 != 0)
        {
            return Err(BadState);
        }
        let reason = std::str::from_utf8(take(input, len as usize)?).map_err(|_| BadState)?;
        let changes = self.memory.ram.load_changes(input)?;
        if !input.is_empty() {
            return Err(BadState);
        }

        self.cpu = cpu;
        self.fpu = fpu;
        self.memory.devices = devices;
        self.memory.ram.changes = changes;
        self.cpu.sync_mmu(&mut self.memory);
        self.fault = (!reason.is_empty()).then(|| reason.to_string());
        self.audio.clear();
        self.scanout();
        Ok(())
    }
}
