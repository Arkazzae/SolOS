//! The IOP side of cdvdman: the drive commands an IRX calls directly (`sceCdRead`, `sceCdSync`,
//! `sceCdStop` ...), after ps2sdk's cdvdman.c and libcdvd-common.h:
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/cdvd/cdvdman/src/cdvdman.c>
//!
//! They work on the same [`Drive`] as the EE's RPC services (`cdvd_hle`), so both sides see one
//! status, one error and one busy flag. A command is accepted at once and finishes later: the
//! read takes its sectors off the disc when it is accepted but delivers them to IOP RAM when its
//! time is up, and what the command costs is a model, not a measurement ([`SEEK_TICKS`],
//! [`SECTOR_TICKS`]). The BIOS owns the clock and the guest: it schedules the completion
//! ([`Scheduled`]), sets the event flag `sceCdSync` waits on, and calls the function registered
//! with `sceCdCallback` in interrupt context ([`Done`]), as cdvdman's interrupt handler would.
//!
//! Not modelled, and refused by name rather than answered with a made-up success: raw sector
//! patterns (only the 2048-byte data pattern exists on our logical disc), `sceCdSync` mode 32,
//! and every export not listed in [`ORDINALS`] or [`RETURN_ZERO`].

use crate::{
    Memory, MemoryError,
    cdvd_hle::{self, Drive},
    disc_fs::DiscFs,
};
use std::fmt;

pub const VERSION: u16 = 0x0101;
/// sceCdInit, sceCdStandby, sceCdRead, sceCdSeek, sceCdGetError, sceCdSearchFile, sceCdSync,
/// sceCdGetDiskType, sceCdDiskReady, sceCdTrayReq, sceCdStop, sceCdPosToInt, sceCdIntToPos,
/// sceCdReadClock, sceCdStatus, sceCdCallback, sceCdPause, sceCdBreak, sceCdRC and sceCdMmode.
/// (ReadClock and RC are answered by the BIOS itself.)
pub const ORDINALS: &[u16] = &[
    4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15, 16, 17, 24, 28, 37, 38, 39, 51, 75,
];
/// The exports cdvdman.irx's table fills with `_retzero` (it answers 0 and does nothing): slots
/// the SDK keeps for functions it no longer has, which modules import all the same.
pub const RETURN_ZERO: &[u16] = &[
    18, 19, 20, 23, 25, 26, 27, 30, 31, 32, 33, 34, 35, 36, 41, 42, 43, 52, 53, 55, 65, 69, 70, 71,
    72, 73, 76, 81, 82, 85, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103,
    104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 116, 118, 119, 120, 121, 122, 123, 124,
    125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 135, 136, 137, 138, 139, 140, 141, 142, 143,
    144, 145, 146, 147, 148, 149, 150, 151, 152, 153, 154, 155, 156, 157, 158, 159, 160, 161, 162,
    163, 164, 165, 166, 167, 168, 169, 170, 171, 172, 173, 174, 175, 176, 177, 178, 179, 180, 181,
    183, 184, 185, 186, 187, 188, 189, 190, 191, 192, 193, 194,
];

/// What the registered callback is told finished (`SCECdFunc*`).
pub const FUNC_READ: u32 = 1;
pub const FUNC_SEEK: u32 = 4;
pub const FUNC_STANDBY: u32 = 5;
pub const FUNC_STOP: u32 = 6;
pub const FUNC_PAUSE: u32 = 7;
pub const FUNC_BREAK: u32 = 8;

/// A command's fixed cost and a read's cost per sector, in 36.864 MHz IOP clocks: about 0.2 ms
/// and 6 MB/s. The model of a drive that is neither the slowest nor the fastest a PS2 has.
pub const SEEK_TICKS: u64 = 7_373;
pub const SECTOR_TICKS: u64 = 12_288;
/// Spin-up, stopping and pausing.
const MOTOR_TICKS: u64 = 36_864;
const BREAK_TICKS: u64 = 3_686;

/// `SCECdErABRT`, the error a break leaves behind.
const ERROR_ABORT: u32 = 1;
/// `SCECdComplete` and `SCECdNotReady`.
const COMPLETE: u32 = 2;
const NOT_READY: u32 = 6;

#[derive(Debug)]
pub enum Error {
    Memory(MemoryError),
    Invalid(&'static str),
}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IOP cdvdman: {self:?}")
    }
}
impl std::error::Error for Error {}

/// A function registered with `sceCdCallback`, with the GP of the module that registered it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Callback {
    pub pc: u32,
    pub gp: u32,
}

/// A call from a guest: `args` are a0..a3, `gp` the caller's, `now` the IOP clock.
#[derive(Clone, Copy, Debug)]
pub struct Call {
    pub ordinal: u16,
    pub args: [u32; 4],
    pub gp: u32,
    pub now: u64,
    pub in_interrupt: bool,
}

/// What the BIOS does for a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The call is over: this is v0.
    Value(u32),
    /// The caller waits for the drive to go idle, then continues with `value` in v0.
    WaitIdle { value: u32 },
}
/// A command was accepted: the BIOS must call [`Cdvdman::complete`] with `sequence` at tick `at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scheduled {
    pub sequence: u32,
    pub at: u64,
}
/// A command finished: the drive is idle again, and `callback` (if any) is to be called in
/// interrupt context with `func`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Done {
    pub func: u32,
    pub callback: Option<Callback>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Job {
    sequence: u32,
    func: u32,
    /// What a read delivers: the IOP buffer, the sectors' bytes and the sector after the last.
    delivery: Option<(u32, Vec<u8>, u32)>,
    /// The status the drive settles in.
    after: u32,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Cdvdman {
    #[serde(skip)]
    drive: Option<Drive>,
    callback: Option<Callback>,
    media_mode: u32,
    job: Option<Job>,
    sequence: u32,
}

/// The physical IOP RAM address of a pointer, for reading one byte at a time.
fn iop_physical(address: u32) -> Result<u32, Error> {
    iop_buffer(address, 1).map(|mapped| mapped & 0x001f_ffff)
}
fn iop_buffer(address: u32, length: usize) -> Result<u32, Error> {
    let physical = match address {
        0..=0x001f_ffff => address,
        0x8000_0000..=0x801f_ffff | 0xa000_0000..=0xa01f_ffff => address & 0x1fff_ffff,
        _ => return Err(Error::Invalid("sceCdRead buffer is outside IOP RAM")),
    };
    if length > (0x0020_0000 - physical) as usize {
        return Err(Error::Invalid(
            "sceCdRead buffer runs past the end of IOP RAM",
        ));
    }
    Ok(0x1c00_0000 | physical)
}

impl Cdvdman {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_drive(&mut self, drive: Option<Drive>) {
        self.drive = drive;
    }
    /// A command is running (cdvdman's `read2_flag` or an N command in flight).
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn media_mode(&self) -> u32 {
        self.media_mode
    }
    pub fn callback(&self) -> Option<Callback> {
        self.callback
    }

    /// One of [`ORDINALS`] (other than ReadClock and RC). A command that was accepted comes back
    /// with its schedule.
    pub fn invoke(
        &mut self,
        call: Call,
        disc: &mut Option<DiscFs>,
        memory: &mut Memory,
    ) -> Result<(Outcome, Option<Scheduled>), Error> {
        let Call {
            ordinal,
            args,
            gp,
            now,
            in_interrupt,
        } = call;
        let drive = self
            .drive
            .clone()
            .ok_or(Error::Invalid("the host gave the IOP no CD drive"))?;
        let [a0, a1, a2, a3] = args;
        let busy = self.busy();
        let value = |value: u32| Ok((Outcome::Value(value), None));
        match ordinal {
            // sceCdInit: the drive was brought up at boot, so asking again changes nothing.
            4 => value(1),
            n if RETURN_ZERO.contains(&n) => value(0),
            // sceCdTrayReq(mode, count): open (0), close (1) or ask whether the disc changed (2,
            // the answer goes to `count`).
            14 => {
                let has_disc = disc.is_some();
                match drive.with(|snapshot, _| cdvd_hle::tray_request(snapshot, a0, has_disc)) {
                    Some(changed) => {
                        if a0 == 2 && a1 != 0 {
                            memory.load(iop_buffer(a1, 4)?, &u32::from(changed).to_le_bytes())?;
                        }
                        value(1)
                    }
                    None => value(0),
                }
            }
            // sceCdPosToInt(position): the BCD minute, second and sector of a CD position, less
            // the 150 sectors before the first of the disc.
            16 => {
                let bytes = memory.read(iop_buffer(a0, 3)?, 3)?;
                let bcd = |byte: u8| u32::from(byte >> 4) * 10 + u32::from(byte & 15);
                value((75 * (60 * bcd(bytes[0]) + bcd(bytes[1])) + bcd(bytes[2])).wrapping_sub(150))
            }
            // sceCdIntToPos(sector, position): the other way, answering the position.
            17 => {
                let sector = a0.wrapping_add(150);
                let bcd = |number: u32| (((number / 10) << 4) | (number % 10)) as u8;
                let bytes = [
                    bcd(sector / 75 / 60),
                    bcd(sector / 75 % 60),
                    bcd(sector % 75),
                ];
                memory.load(iop_buffer(a1, 3)?, &bytes)?;
                value(a1)
            }
            // sceCdGetError
            8 => value(drive.with(|snapshot, _| snapshot.error)),
            // sceCdSearchFile(file, path): the record of `path` on the disc, written to `file`.
            10 => {
                let mut path = Vec::new();
                loop {
                    let byte =
                        memory.read_u8(0x1c00_0000 | iop_physical(a1 + path.len() as u32)?)?;
                    if byte == 0 {
                        break;
                    }
                    path.push(byte);
                    if path.len() == 256 {
                        return Err(Error::Invalid("sceCdSearchFile path is not terminated"));
                    }
                }
                let path = std::str::from_utf8(&path)
                    .map_err(|_| Error::Invalid("sceCdSearchFile path is not UTF-8"))?;
                let entry = match drive.with(|snapshot, _| (snapshot.tray_open, snapshot.error)) {
                    (true, _) => Err(0x11),
                    _ => match disc.as_mut() {
                        None => Err(cdvd_hle::NO_DISC),
                        Some(fs) => match fs.find(path) {
                            Ok(entry) => Ok(Some(entry)),
                            Err(crate::disc_fs::DiscError::NotFound(_)) => Ok(None),
                            Err(_) => Err(cdvd_hle::READ_ERROR),
                        },
                    },
                };
                match entry {
                    Ok(Some(entry)) => {
                        memory.load(iop_buffer(a0, 32)?, &cdvd_hle::file_record(&entry))?;
                        drive.with(|snapshot, _| snapshot.error = 0);
                        value(1)
                    }
                    Ok(None) => value(0),
                    Err(error) => {
                        drive.with(|snapshot, _| snapshot.error = error);
                        value(0)
                    }
                }
            }
            // sceCdSync: 1 and 17 poll, the other modes wait for the drive (their timeouts never
            // run out here: a command always ends).
            11 => match a0 {
                1 | 17 => value(u32::from(busy)),
                32 => Err(Error::Invalid(
                    "sceCdSync mode 32 (wait for the error flag)",
                )),
                _ if !busy || in_interrupt => value(0),
                _ => Ok((Outcome::WaitIdle { value: 0 }, None)),
            },
            // sceCdGetDiskType: the host says what disc it put in, as for the EE's SCMD 3.
            12 => {
                let kind = drive.with(|snapshot, profile| {
                    if snapshot.tray_open || disc.is_none() {
                        Some(0)
                    } else {
                        profile.disc_type.map(u32::from)
                    }
                });
                kind.map_or(
                    Err(Error::Invalid("the host gave the drive no disc type")),
                    value,
                )
            }
            // sceCdDiskReady: 0 waits until the drive is ready, 8 is the status register
            // (0x40: ready, 0x80: busy), anything else asks.
            13 => match a0 {
                0 if busy && !in_interrupt => Ok((Outcome::WaitIdle { value: COMPLETE }, None)),
                0 => value(COMPLETE),
                8 => value(if busy { 0x80 } else { 0x40 }),
                _ => value(if busy { NOT_READY } else { COMPLETE }),
            },
            // sceCdStatus
            28 => value(drive.with(|snapshot, _| snapshot.status)),
            // sceCdMmode
            75 => {
                self.media_mode = a0;
                value(1)
            }
            // sceCdCallback: refused while a command runs; the old function comes back.
            37 => {
                if busy {
                    return value(0);
                }
                let old = self.callback.map_or(0, |callback| callback.pc);
                self.callback = (a0 != 0).then_some(Callback { pc: a0, gp });
                value(old)
            }
            // sceCdBreak: whatever runs is abandoned and a break command ends with the callback
            // told FUNC_BREAK; the error stays ABRT until the next command.
            39 => {
                drive.with(|snapshot, _| {
                    snapshot.error = ERROR_ABORT;
                    snapshot.pending = true;
                });
                let scheduled = self.start(now + BREAK_TICKS, FUNC_BREAK, None, cdvd_hle::PAUSE);
                Ok((Outcome::Value(1), Some(scheduled)))
            }
            // sceCdRead(lsn, sectors, buffer, mode)
            6 => {
                if busy {
                    return value(0); // cdvdman's "double booking"
                }
                let mode = memory.read(iop_buffer(a3, 3)?, 3)?;
                if mode[2] != 0 {
                    return Err(Error::Invalid(
                        "raw sector patterns (sceCdRMode datapattern) are not modelled",
                    ));
                }
                let (lsn, sectors) = (a0, a1);
                let length = sectors as usize * 2048;
                let buffer = iop_buffer(a2, length)?;
                let refusal = drive.with(|snapshot, _| {
                    let sectors_on_disc = disc.as_ref().map(DiscFs::volume_sectors);
                    let error = match sectors_on_disc {
                        _ if snapshot.tray_open => Some(cdvd_hle::NO_DISC),
                        None => Some(cdvd_hle::NO_DISC),
                        Some(total) if lsn >= total => Some(cdvd_hle::BAD_POSITION),
                        Some(total) if sectors > total - lsn => Some(cdvd_hle::BAD_LENGTH),
                        Some(_) => None,
                    };
                    if let Some(error) = error {
                        snapshot.error = error;
                    }
                    error
                });
                if refusal.is_some() {
                    return value(0);
                }
                let fs = disc.as_mut().expect("a disc was just found");
                let mut bytes = vec![0; length];
                let mut sector = [0; 2048];
                for index in 0..sectors {
                    if fs.read_sector(lsn + index, &mut sector).is_err() {
                        drive.with(|snapshot, _| snapshot.error = cdvd_hle::READ_ERROR);
                        return value(0);
                    }
                    bytes[index as usize * 2048..][..2048].copy_from_slice(&sector);
                }
                drive.with(|snapshot, _| {
                    snapshot.error = 0;
                    snapshot.pending = true;
                    snapshot.status = cdvd_hle::READING;
                    snapshot.current_lsn = lsn;
                });
                let at = now + SEEK_TICKS + u64::from(sectors) * SECTOR_TICKS;
                let scheduled = self.start(
                    at,
                    FUNC_READ,
                    Some((buffer, bytes, lsn + sectors)),
                    cdvd_hle::PAUSE,
                );
                Ok((Outcome::Value(1), Some(scheduled)))
            }
            // sceCdSeek(lsn), sceCdStandby, sceCdStop, sceCdPause
            7 | 5 | 15 | 38 => {
                if busy {
                    return value(0);
                }
                let (func, status, ticks) = match ordinal {
                    7 => (FUNC_SEEK, cdvd_hle::PAUSE, SEEK_TICKS),
                    5 => (FUNC_STANDBY, cdvd_hle::SPIN, MOTOR_TICKS),
                    15 => (FUNC_STOP, cdvd_hle::STOP, MOTOR_TICKS),
                    _ => (FUNC_PAUSE, cdvd_hle::PAUSE, SEEK_TICKS),
                };
                let refusal = drive.with(|snapshot, _| {
                    let total = disc.as_ref().map(DiscFs::volume_sectors);
                    let error = match (ordinal, total) {
                        (7 | 5, None) => Some(cdvd_hle::NO_DISC),
                        _ if snapshot.tray_open && ordinal != 15 => Some(cdvd_hle::NO_DISC),
                        (7, Some(total)) if a0 >= total => Some(cdvd_hle::BAD_POSITION),
                        _ => None,
                    };
                    match error {
                        Some(error) => snapshot.error = error,
                        None => {
                            snapshot.error = 0;
                            snapshot.pending = true;
                            if ordinal == 7 {
                                snapshot.status = cdvd_hle::SEEK;
                                snapshot.current_lsn = a0;
                            }
                        }
                    }
                    error
                });
                if refusal.is_some() {
                    return value(0);
                }
                let scheduled = self.start(now + ticks, func, None, status);
                Ok((Outcome::Value(1), Some(scheduled)))
            }
            _ => Err(Error::Invalid("unimplemented registered cdvdman ordinal")),
        }
    }

    fn start(
        &mut self,
        at: u64,
        func: u32,
        delivery: Option<(u32, Vec<u8>, u32)>,
        after: u32,
    ) -> Scheduled {
        self.sequence = self.sequence.wrapping_add(1);
        self.job = Some(Job {
            sequence: self.sequence,
            func,
            delivery,
            after,
        });
        Scheduled {
            sequence: self.sequence,
            at,
        }
    }

    /// The scheduled moment of command `sequence` has come. A command that a break replaced is
    /// stale and finds nothing to do.
    pub fn complete(&mut self, sequence: u32, memory: &mut Memory) -> Result<Option<Done>, Error> {
        if self.job.as_ref().is_none_or(|job| job.sequence != sequence) {
            return Ok(None);
        }
        let job = self.job.take().expect("checked above");
        let mut read_bytes = 0;
        let mut position = None;
        if let Some((buffer, bytes, end)) = &job.delivery {
            memory.load(*buffer, bytes)?;
            read_bytes = bytes.len() as u64;
            position = Some(*end);
        }
        if let Some(drive) = &self.drive {
            drive.with(|snapshot, _| {
                snapshot.pending = false;
                snapshot.status = job.after;
                snapshot.read_bytes += read_bytes;
                if let Some(end) = position {
                    snapshot.current_lsn = end;
                }
            });
        }
        Ok(Some(Done {
            func: job.func,
            callback: self.callback,
        }))
    }
}
