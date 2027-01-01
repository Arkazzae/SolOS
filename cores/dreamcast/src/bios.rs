//! The boot ROM's work, done by the core: starting a game from its disc, and the system calls games make
//! through the vectors in the first page of RAM (system info, ROM font, flash ROM, the GD-ROM drive, reset).
//!
//! A game calls a system call through a pointer fetched from 0x8C0000B0-0x8C0000E0, passing arguments in R4-R6
//! and the function in R7 (R1 for the font). Here the pointers lead to stubs a few bytes apart in the same
//! page, and when the CPU reaches a stub the call is done in Rust and the CPU returns to the caller.

use crate::cpu::{Bus, Sh4};
use crate::disc::{Disc, IpBin, SECTOR};
use crate::flash;
use crate::iso9660::Volume;
use crate::machine::{Machine, RAM_SIZE};
use std::collections::BTreeMap;

/// The marker the BIOS's entry points hold.
pub const BRK: u16 = 0x003B;

/// Where IP.BIN, the boot file and the stubs are in RAM, and the page the vectors are in.
pub const IP_BIN_ADDR: u32 = 0x8C00_8000;
pub const BOOT_ADDR: u32 = 0x8C01_0000;
pub const STUB_BASE: u32 = 0x8C00_0800;
const SYSTEM_ID: u32 = 0x8C00_0068;
/// The stack the boot ROM hands a game: the top of the first 64 KB.
const STACK: u32 = 0x8C00_F400;
/// Where the font is in the ROM's address range.
pub const FONT_ADDR: u32 = 0xA010_0020;

pub const SYSINFO: u32 = 0;
pub const ROMFONT: u32 = 1;
pub const FLASHROM: u32 = 2;
pub const MISC_GDROM: u32 = 3;
pub const SYSTEM: u32 = 4;

/// GD-ROM command codes and statuses.
mod gd {
    pub const REQ_SPI_CMD: u32 = 4;
    pub const PIOREAD: u32 = 16;
    pub const DMAREAD: u32 = 17;
    pub const GETTOC: u32 = 18;
    pub const GETTOC2: u32 = 19;
    pub const INIT: u32 = 24;
    pub const SEEK: u32 = 27;
    pub const STOP: u32 = 33;
    pub const REQ_STAT: u32 = 36;
    pub const GET_VERS: u32 = 40;
    pub const COMPLETED: u32 = 2;
    pub const NOT_FOUND: u32 = 0;
}

#[derive(Debug)]
pub enum BootError {
    NoDisc,
    NoIpBin,
    NoVolume,
    NoBootFile(String),
    BootFileTooBig(u32),
    Unreadable,
}

impl std::fmt::Display for BootError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            BootError::NoDisc => write!(f, "no disc"),
            BootError::NoIpBin => write!(f, "the disc has no IP.BIN"),
            BootError::NoVolume => write!(f, "the disc has no ISO 9660 volume"),
            BootError::NoBootFile(name) => write!(f, "the disc has no boot file {name}"),
            BootError::BootFileTooBig(size) => write!(f, "the boot file ({size} bytes) does not fit in RAM"),
            BootError::Unreadable => write!(f, "a sector of the disc cannot be read"),
        }
    }
}

impl std::error::Error for BootError {}

/// The BIOS's state: the GD-ROM drive's command in flight, its sector mode, and a count of the calls made.
#[derive(Default)]
pub struct Bios {
    pub(crate) disc_id: [u8; 32],
    next_handle: u32,
    done: Option<(u32, u32)>,
    pub sector_size: u32,
    /// (vector, function) -> times called.
    pub calls: BTreeMap<(u32, i32), u32>,
    /// GD-ROM commands by code.
    pub commands: BTreeMap<u32, u32>,
    /// The last commands the drive could not do (code, the first three words of the parameters).
    pub failed: Vec<(u32, [u32; 3])>,
    /// The last commands it did, the same way.
    pub recent: Vec<(u32, [u32; 3])>,
}

pub fn stub(id: u32) -> u32 {
    STUB_BASE + 16 * id
}

impl Machine {
    pub fn peek32(&mut self, addr: u32) -> u32 {
        self.read32(addr).unwrap_or(0)
    }

    pub fn poke32(&mut self, addr: u32, value: u32) {
        let _ = self.write32(addr, value);
    }

    fn poke_bytes(&mut self, addr: u32, bytes: &[u8]) {
        for (i, &b) in bytes.iter().enumerate() {
            let _ = self.write8(addr.wrapping_add(i as u32), b);
        }
    }

    /// Starts the game on `disc` as the boot ROM would: IP.BIN and the boot file in RAM, the vectors and their
    /// stubs, the settings in flash; returns what the disc says it is. The CPU is not touched.
    pub fn load_disc(&mut self, mut disc: Box<dyn Disc>) -> Result<IpBin, BootError> {
        let start = disc.boot_lba();
        let mut sector = [0u8; SECTOR];
        let mut ip = Vec::with_capacity(16 * SECTOR);
        for n in 0..16 {
            if !disc.read_data(start + n, &mut sector) {
                return Err(BootError::NoIpBin);
            }
            ip.extend_from_slice(&sector);
        }
        let info = IpBin::parse(ip[..SECTOR].try_into().unwrap()).ok_or(BootError::NoIpBin)?;
        let volume = Volume::open(&mut *disc, start).ok_or(BootError::NoVolume)?;
        let file = volume.find(&mut *disc, &info.boot_file).ok_or_else(|| BootError::NoBootFile(info.boot_file.clone()))?;
        if (BOOT_ADDR & 0xFF_FFFF) as usize + file.size as usize > RAM_SIZE {
            return Err(BootError::BootFileTooBig(file.size));
        }
        let code = volume.read(&mut *disc, file).ok_or(BootError::Unreadable)?;
        let at = (IP_BIN_ADDR & 0xFF_FFFF) as usize;
        self.ram[at..at + ip.len()].copy_from_slice(&ip);
        let at = (BOOT_ADDR & 0xFF_FFFF) as usize;
        self.ram[at..at + code.len()].copy_from_slice(&code);

        // The BIOS's own entry points are marked with BRK (a halfword nothing else uses): when the CPU reaches
        // one that still holds it, the call or the default handler is done in Rust; a program that writes its
        // own handler over the vectors, as some do, is left alone.
        for at in [0x100u32, 0x400, 0x600].into_iter().chain((0..8).map(|i| 0x800 + 16 * i)) {
            self.write16(0x8C00_0000 + at, BRK).ok();
        }
        // The system calls' vectors and the stubs they lead to.
        for (vector, id) in [(0xB0, SYSINFO), (0xB4, ROMFONT), (0xB8, FLASHROM), (0xBC, MISC_GDROM), (0xC0, MISC_GDROM), (0xE0, SYSTEM)] {
            self.poke32(0x8C00_0000 + vector, stub(id));
        }
        // The region from IP.BIN's list: the first letter it supports, as the console would show.
        let region = match info.areas.chars().next() {
            Some('J') => b'0',
            Some('E') => b'2',
            _ => b'1',
        };
        self.flash = flash::generate(region, flash::ENGLISH, self.rtc);
        // What the boot ROM leaves in the first page for programs: the ID of the console and the region digits
        // (a program that finds no "00" there takes the machine for a development box).
        let (part0, _) = flash::PARTITIONS[0];
        let id: Vec<u8> = self.flash[part0 as usize + 0x56..part0 as usize + 0x5E].to_vec();
        let digits: Vec<u8> = self.flash[part0 as usize..part0 as usize + 5].to_vec();
        self.poke_bytes(SYSTEM_ID, &id);
        self.poke_bytes(SYSTEM_ID + 8, &digits);
        self.bios.sector_size = SECTOR as u32;
        // Include the disc number and product/revision in Quick Resume's identity.
        self.bios.disc_id[..16].copy_from_slice(&ip[0x20..0x30]);
        self.bios.disc_id[16..].copy_from_slice(&ip[0x40..0x50]);
        self.disc = Some(disc);
        Ok(info)
    }

    fn flash_info(&self, part: u32) -> Option<(u32, u32)> {
        flash::PARTITIONS.get(part as usize).copied()
    }

    /// Makes a system call. `id` is the stub reached; the arguments are in the CPU's registers, the result goes
    /// to R0. Returns true when the call is one that does not return (a reset).
    pub fn syscall(&mut self, cpu: &mut Sh4, id: u32) -> bool {
        let [r4, r5, r6, r7] = [cpu.r[4], cpu.r[5], cpu.r[6], cpu.r[7]];
        let func = if id == ROMFONT { cpu.r[1] as i32 } else if id == SYSTEM { r4 as i32 } else { r7 as i32 };
        *self.bios.calls.entry((id, if id == MISC_GDROM { func + 1000 * (r6 == u32::MAX) as i32 } else { func })).or_default() += 1;
        match id {
            SYSINFO => cpu.r[0] = match func {
                3 => SYSTEM_ID,
                2 => u32::MAX,
                _ => 0,
            },
            ROMFONT => cpu.r[0] = if func == 0 { FONT_ADDR } else { 0 },
            FLASHROM => cpu.r[0] = self.flash_call(func, r4, r5, r6),
            MISC_GDROM => cpu.r[0] = if r6 == u32::MAX { 0 } else { self.gdrom_call(func, r4, r5) },
            SYSTEM => return true,
            _ => {}
        }
        false
    }

    fn flash_call(&mut self, func: i32, r4: u32, r5: u32, r6: u32) -> u32 {
        match func {
            0 => match self.flash_info(r4) {
                Some((offset, size)) => {
                    self.poke32(r5, offset);
                    self.poke32(r5 + 4, size);
                    0
                }
                None => u32::MAX,
            },
            1 => {
                if r4 as u64 + r6 as u64 > self.flash.len() as u64 {
                    return u32::MAX;
                }
                for i in 0..r6 {
                    let byte = self.flash[(r4 + i) as usize];
                    let _ = self.write8(r5.wrapping_add(i), byte);
                }
                0
            }
            2 => {
                if r4 as u64 + r6 as u64 > self.flash.len() as u64 {
                    return u32::MAX;
                }
                for i in 0..r6 {
                    let byte = self.read8(r5.wrapping_add(i)).unwrap_or(0xFF);
                    // Flash programs bits down; only an erase brings them back.
                    self.flash[(r4 + i) as usize] &= byte;
                }
                0
            }
            3 => {
                if let Some(&(offset, size)) = flash::PARTITIONS.iter().find(|p| p.0 == r4) {
                    self.flash[offset as usize..(offset + size) as usize].fill(0xFF);
                    0
                } else {
                    u32::MAX
                }
            }
            _ => u32::MAX,
        }
    }

    fn gdrom_call(&mut self, func: i32, r4: u32, r5: u32) -> u32 {
        match func {
            // SEND_COMMAND: the drive does it at once, and the handle says it is done.
            0 => {
                *self.bios.commands.entry(r4).or_default() += 1;
                let size = self.gd_command(r4, r5);
                let params = [self.peek32(r5), self.peek32(r5 + 4), self.peek32(r5 + 8)];
                let log = if size.is_none() { &mut self.bios.failed } else { &mut self.bios.recent };
                if log.len() >= 8 {
                    log.remove(0);
                }
                log.push((r4, params));
                self.bios.next_handle = self.bios.next_handle % 0x7FFF_FFFF + 1;
                self.bios.done = Some((self.bios.next_handle, size.unwrap_or(0)));
                if size.is_none() {
                    self.bios.done = None;
                    return 0;
                }
                self.bios.next_handle
            }
            // CHECK_COMMAND: the status of a handle, and the extra status in four words.
            1 => {
                let (state, size) = match self.bios.done {
                    Some((handle, size)) if handle == r4 => (gd::COMPLETED, size),
                    _ => (gd::NOT_FOUND, 0),
                };
                for (i, v) in [0, 0, size, 0].into_iter().enumerate() {
                    self.poke32(r5 + 4 * i as u32, v);
                }
                state
            }
            // DRIVE_STATUS: standing by with a GD-ROM in.
            4 => {
                let disc_type = if self.disc.is_some() { 0x80 } else { 0 };
                self.poke32(r4, if self.disc.is_some() { 2 } else { 7 });
                self.poke32(r4 + 4, disc_type);
                0
            }
            // SECTOR_MODE: read or set the sector size.
            10 => {
                let (rw, part, size) = (self.peek32(r4), self.peek32(r4 + 4), self.peek32(r4 + 12));
                if rw == 0 {
                    self.bios.sector_size = if part == 0x1000 { 2352 } else { size };
                } else {
                    self.poke32(r4 + 4, 0x2000);
                    self.poke32(r4 + 8, 0x800);
                    self.poke32(r4 + 12, self.bios.sector_size);
                }
                0
            }
            // EXEC_SERVER, INIT, ABORT, RESET and the callbacks need nothing yet.
            _ => 0,
        }
    }

    /// Runs one GD-ROM command; the bytes it moved, or None when it is not one the drive does.
    fn gd_command(&mut self, code: u32, params: u32) -> Option<u32> {
        match code {
            gd::INIT | gd::SEEK | gd::STOP | gd::REQ_STAT | gd::GET_VERS | gd::REQ_SPI_CMD => Some(0),
            gd::PIOREAD | gd::DMAREAD => {
                let (fad, count, dest) = (self.peek32(params), self.peek32(params + 4), self.peek32(params + 8));
                let mut sector = [0u8; SECTOR];
                let mut moved = 0;
                for n in 0..count {
                    let ok = self.disc.as_mut().is_some_and(|d| d.read_data(fad.wrapping_sub(150) + n, &mut sector));
                    if !ok {
                        return None;
                    }
                    for (i, &b) in sector.iter().enumerate() {
                        let _ = self.write8(dest.wrapping_add(moved + i as u32), b);
                    }
                    moved += SECTOR as u32;
                }
                Some(moved)
            }
            gd::GETTOC | gd::GETTOC2 => {
                let (area, buffer) = (self.peek32(params), self.peek32(params + 4));
                let toc = self.toc(area)?;
                for (i, v) in toc.iter().enumerate() {
                    self.poke32(buffer + 4 * i as u32, *v);
                }
                Some(toc.len() as u32 * 4)
            }
            _ => None,
        }
    }

    /// The table of contents of the low (0) or high (1) density area, as the BIOS returns it: 99 track entries,
    /// then the first, the last and the lead-out, all in FADs.
    fn toc(&self, area: u32) -> Option<Vec<u32>> {
        let disc = self.disc.as_ref()?;
        let tracks = disc.tracks();
        // A GD-ROM's tracks 1 and 2 are the low-density area and the rest the high; a CD is all low.
        let split = if tracks.len() > 2 && tracks[2].start >= 45000 { 2 } else { tracks.len() };
        let (first, count) = if area == 0 { (0, split) } else { (split, tracks.len() - split) };
        if count == 0 {
            return None;
        }
        let mut toc = vec![u32::MAX; 99];
        for (i, t) in tracks.iter().enumerate().skip(first).take(count) {
            let control = if t.audio { 0 } else { 4 };
            toc[i] = control << 28 | 1 << 24 | (t.start + 150);
        }
        let last = first + count - 1;
        let ctl = |t: usize| if tracks[t].audio { 0u32 } else { 4 };
        toc.push(ctl(first) << 28 | 1 << 24 | (first as u32 + 1) << 16);
        toc.push(ctl(last) << 28 | 1 << 24 | (last as u32 + 1) << 16);
        let lead_out = if area == 0 { tracks[last].start + 150 + 676 } else { disc.end() + 150 };
        toc.push(1 << 24 | lead_out);
        Some(toc)
    }
}

impl Sh4 {
    /// The state the boot ROM leaves a game in: privileged, interrupts masked, the stack at the top of the
    /// first 64 KB, the FPU as a program starts it.
    pub fn enter_game(&mut self) {
        self.reset();
        self.set_sr(crate::cpu::SR_MD | crate::cpu::SR_IMASK);
        self.r[15] = STACK;
        self.vbr = 0x8C00_0000;
        self.fpscr = 0x0004_0001;
        self.pc = BOOT_ADDR;
    }
}

savestate::state!(Bios { next_handle, done, sector_size });
