//! Functional, read-only CDVDFSV RPC services over the mounted cooked disc.
//! Wire facts, independently implemented from the public PS2SDK interfaces:
//! https://github.com/ps2dev/ps2sdk/blob/master/common/include/libcdvd-rpc.h
//! https://github.com/ps2dev/ps2sdk/blob/master/common/include/libcdvd-common.h
//! https://github.com/ps2dev/ps2sdk/blob/master/iop/cdvd/cdvdfsv/src/cdvdfsv.c
//! https://github.com/ps2dev/ps2sdk/blob/master/ee/rpc/cdvd/src/ncmd.c
//!
//! This is a logical drive, without mechanical timing, raw CD sectors, DVD
//! decryption, TOC or a fabricated console clock. Media identity and RTC need
//! an explicit host profile. Reads remain busy until the RPC transport reports
//! actual DMA acceptance; this module never writes EE destinations directly.
use crate::disc_fs::{Disc, DiscError, DiscFs, Sector};
use crate::iop_hle::{DmaSource, HleError, RpcService, ServiceDma};
use crate::{Memory, memory::ram_offset};
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

pub const INIT: u32 = 0x8000_0592;
pub const SCMD: u32 = 0x8000_0593;
pub const NCMD: u32 = 0x8000_0595;
/// Power-off notification (`CD_SERVER_POFF` in libcdvd): older libcdvd binds it while initialising and
/// calls function 1 to arm the power-off command; a console without a power button never answers with one.
pub const POFF: u32 = 0x8000_0596;
pub const SEARCH: u32 = 0x8000_0597;
pub const READY: u32 = 0x8000_059a;
pub const READY_ALT: u32 = 0x8000_059c;

pub(crate) const STOP: u32 = 0;
pub(crate) const OPEN: u32 = 1;
pub(crate) const SPIN: u32 = 2;
pub(crate) const READING: u32 = 6;
pub(crate) const PAUSE: u32 = 0x0a;
pub(crate) const SEEK: u32 = 0x12;
const ERROR: u32 = 0x20;
pub(crate) const NO_DISC: u32 = 0x12;
pub(crate) const NOT_READY: u32 = 0x13;
pub(crate) const BAD_POSITION: u32 = 0x20;
pub(crate) const BAD_LENGTH: u32 = 0x21;
pub(crate) const READ_ERROR: u32 = 0x30;

/// `sceCdGetDiskType` values for PlayStation 2 media (libcdvd-common.h).
pub const DISC_PS2_CD: u8 = 0x12;
pub const DISC_PS2_DVD: u8 = 0x14;

/// More sectors than any CD holds (80 minutes is 360 000).
const CD_SECTORS: u64 = 360_000;

/// The media type a host can tell from the image alone, for
/// [`DriveProfile::disc_type`]: a PS2 DVD is a UDF bridge disc, with the
/// ECMA-167 volume recognition sequence (`BEA01`, `NSR02`/`NSR03`) after its
/// ISO 9660 descriptors, and a CD has none and at most 360 000 sectors. Only
/// sectors 16–31 are read. The drive itself never guesses; the host decides.
pub fn infer_disc_type(disc: &mut dyn Disc) -> Result<u8, DiscError> {
    if disc
        .sector_count()
        .is_some_and(|sectors| sectors > CD_SECTORS)
    {
        return Ok(DISC_PS2_DVD);
    }
    let mut sector: Sector = [0; 2048];
    for lba in 16..32 {
        if disc
            .sector_count()
            .is_some_and(|sectors| u64::from(lba) >= sectors)
        {
            break;
        }
        disc.read_sector(lba, &mut sector)?;
        match &sector[1..6] {
            b"NSR02" | b"NSR03" => return Ok(DISC_PS2_DVD),
            b"CD001" | b"BEA01" | b"BOOT2" | b"CDW02" => {}
            _ => break,
        }
    }
    Ok(DISC_PS2_CD)
}

/// The drive's clock as `sceCdReadClock` gives it, from seconds since 1970
/// UTC: status 0, then second, minute, hour, a pad byte, day, month and
/// year (two digits), in BCD. The console keeps this clock in Japan time
/// (UTC+9); the OSD's time zone is applied by the game's libraries.
pub fn rtc_from_unix(seconds: i64) -> [u8; 8] {
    let local = seconds + 9 * 3600;
    let (days, time) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let bcd = |value: i64| (((value / 10) << 4) | (value % 10)) as u8;
    [
        0,
        bcd(time % 60),
        bcd(time / 60 % 60),
        bcd(time / 3600),
        0,
        bcd(day),
        bcd(month),
        bcd(year.rem_euclid(100)),
    ]
}

/// Explicit compatibility profile of our HLE, not claimed Sony ROM versions.
/// Version>1.04 selects the documented 64-byte read-boundary buffers; older
/// profiles use the 16-byte legacy buffers. The drive infers no media type or
/// clock: the host fills them, e.g. with [`infer_disc_type`] and [`rtc_from_unix`].
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DriveProfile {
    pub cdvdfsv_version: u32,
    pub cdvdman_version: u32,
    pub disc_type: Option<u8>,
    pub rtc: Option<[u8; 8]>,
}
impl Default for DriveProfile {
    fn default() -> Self {
        Self {
            cdvdfsv_version: 0x105,
            cdvdman_version: 0x100,
            disc_type: None,
            rtc: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub initialized: bool,
    pub tray_open: bool,
    pub media_changed: bool,
    pub status: u32,
    pub error: u32,
    pub current_lsn: u32,
    pub read_bytes: u64,
    pub pending: bool,
    pub media_mode: u32,
}

/// The drive's stream (sceCdSt*): a ring of `bufmax` sectors the drive keeps filled from the
/// stream's position while it runs. Our drive reads at once, so what is buffered is always as
/// much as the ring holds and the disc has left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stream {
    pub bufmax: u32,
    pub bankmax: u32,
    pub position: u32,
    pub started: bool,
    pub paused: bool,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct State {
    profile: DriveProfile,
    snapshot: Snapshot,
    stream: Stream,
}

/// Shared state across the six real RPC endpoints of a single drive.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Drive(Rc<RefCell<State>>);
impl Drive {
    pub fn snapshot(&self) -> Snapshot {
        self.0.borrow().snapshot.clone()
    }
    pub fn stream(&self) -> Stream {
        self.0.borrow().stream
    }
    /// The IOP's own cdvdman calls work on the same drive the EE's RPC services do.
    pub(crate) fn with<R>(&self, work: impl FnOnce(&mut Snapshot, &DriveProfile) -> R) -> R {
        let mut state = self.0.borrow_mut();
        let State {
            profile, snapshot, ..
        } = &mut *state;
        work(snapshot, profile)
    }
}

pub type ServiceRegistration = (u32, u32, Box<dyn RpcService>);

pub fn services(profile: DriveProfile) -> (Drive, Vec<ServiceRegistration>) {
    let (drive, services) = native_services(profile);
    let services = services.into_iter()
        .map(|(sid, capacity, service)| (sid, capacity, Box::new(service) as Box<dyn RpcService>))
        .collect();
    (drive, services)
}

pub(crate) fn native_services(profile: DriveProfile) -> (Drive, Vec<(u32, u32, Service)>) {
    let drive = new_drive(profile);
    let entries = services_for_drive(&drive);
    (drive, entries)
}

fn new_drive(profile: DriveProfile) -> Drive {
    Drive(Rc::new(RefCell::new(State {
        profile,
        snapshot: Snapshot {
            initialized: false,
            tray_open: false,
            media_changed: false,
            status: STOP,
            error: 0,
            current_lsn: 0,
            read_bytes: 0,
            pending: false,
            media_mode: 0,
        },
        stream: Stream::default(),
    })))
}

fn placeholder_drive() -> Drive {
    new_drive(DriveProfile::default())
}

/// Rebuild IOP-facing services while retaining the physical drive/profile and
/// read-only media state. An IOP reboot cancels driver jobs, not the disc tray.
pub(crate) fn reboot_services(drive: &Drive) -> Vec<(u32, u32, Service)> {
    {
        let mut state = drive.0.borrow_mut();
        state.snapshot.initialized = false;
        state.snapshot.pending = false;
        state.snapshot.error = 0;
        state.snapshot.media_mode = 0;
        state.snapshot.status = if state.snapshot.tray_open { OPEN } else { STOP };
        state.stream = Stream::default();
    }
    services_for_drive(drive)
}
fn services_for_drive(drive: &Drive) -> Vec<(u32, u32, Service)> {
    [
        (INIT, 16),
        (SCMD, 1040),
        (NCMD, 1024),
        (POFF, 16),
        (SEARCH, 304),
        (READY, 4),
        (READY_ALT, 4),
    ]
    .into_iter()
    .map(|(sid, capacity)| {
        let service = Service {
            sid,
            drive: drive.clone(),
            extras: Vec::new(),
            completions: VecDeque::new(),
        };
        (sid, capacity, service)
    })
    .collect()
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum Completion {
    Read { end_lsn: u32, bytes: u32 },
    Control { status: u32, lsn: u32 },
}
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Service {
    pub(crate) sid: u32,
    #[serde(skip, default = "placeholder_drive")]
    pub(crate) drive: Drive,
    extras: Vec<ServiceDma>,
    completions: VecDeque<Option<Completion>>,
}

fn invalid(reason: &'static str) -> HleError {
    HleError::Invalid {
        command: 0x8000_000a,
        reason,
    }
}
fn unsupported(sid: u32, function: u32) -> HleError {
    HleError::UnsupportedCall {
        server: sid,
        function,
    }
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
/// The tray request both processors make (sceCdTrayReq): 0 opens the tray, 1 closes it, 2 asks
/// whether the disc changed since the last ask. The answer is that last flag, or `None` for a
/// request that is none of them.
pub(crate) fn tray_request(snapshot: &mut Snapshot, mode: u32, has_disc: bool) -> Option<bool> {
    match mode {
        0 => {
            snapshot.media_changed |= !snapshot.tray_open;
            snapshot.tray_open = true;
            snapshot.status = OPEN;
            snapshot.error = 0;
        }
        1 => {
            snapshot.media_changed |= snapshot.tray_open;
            snapshot.tray_open = false;
            snapshot.status = if snapshot.initialized && has_disc {
                PAUSE
            } else {
                STOP
            };
            snapshot.error = 0;
        }
        2 => return Some(std::mem::take(&mut snapshot.media_changed)),
        _ => return None,
    }
    Some(false)
}

/// A found file as `sceCdlFILE` holds it: its sector, size, name (16 bytes) and the flags and
/// recording time, which the search services of both processors hand out.
pub(crate) fn file_record(entry: &crate::disc_fs::FileEntry) -> [u8; 32] {
    let mut bytes = [0; 32];
    put(&mut bytes, 0, entry.extent);
    put(&mut bytes, 4, entry.size);
    let name = entry.name.as_bytes();
    bytes[8..8 + name.len().min(16)].copy_from_slice(&name[..name.len().min(16)]);
    let date = entry.recording_date;
    let year = u16::from(date[0]) + 1900;
    bytes[24..32].copy_from_slice(&[
        entry.flags,
        date[5],
        date[4],
        date[3],
        date[2],
        date[1],
        year as u8,
        (year >> 8) as u8,
    ]);
    bytes
}
fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn need(bytes: &[u8], len: usize) -> Result<(), HleError> {
    if bytes.len() < len {
        Err(invalid("truncated CDVD RPC input"))
    } else {
        Ok(())
    }
}
fn iop_address(address: u32, length: usize) -> Result<u32, HleError> {
    let physical = match address {
        0..=0x007f_ffff => address,
        0x8000_0000..=0x807f_ffff | 0xa000_0000..=0xa07f_ffff => address & 0x1fff_ffff,
        _ => return Err(invalid("CDVD RPC buffer is outside IOP RAM")),
    };
    let offset = physical & 0x001f_ffff;
    if length > (0x0020_0000 - offset) as usize {
        return Err(invalid("CDVD RPC buffer crosses IOP RAM mirror"));
    }
    Ok(0x1c00_0000 | offset)
}
fn ee_range(address: u32, length: u32) -> Result<u32, HleError> {
    let physical = address & 0x1fff_ffff;
    if ram_offset(physical, length as usize).is_none() {
        return Err(invalid("CDVD read/DMA destination is outside EE RAM"));
    }
    Ok(physical)
}
fn metadata_destination(address: u32, length: u32) -> Result<u32, HleError> {
    if address & 15 != 0 {
        return Err(invalid(
            "CDVD metadata DMA destination is not quadword aligned",
        ));
    }
    ee_range(address, length.next_multiple_of(16))
}
fn bytes_dma(destination: u32, bytes: Vec<u8>) -> ServiceDma {
    ServiceDma {
        destination,
        source: DmaSource::Bytes(bytes),
    }
}
fn disc_bytes(fs: &mut DiscFs, offset: u64, length: usize) -> Result<Vec<u8>, DiscError> {
    let mut out = vec![0; length];
    let mut copied = 0;
    let mut sector = [0; 2048];
    while copied < length {
        let position = offset + copied as u64;
        fs.read_sector((position / 2048) as u32, &mut sector)?;
        let start = (position % 2048) as usize;
        let count = (length - copied).min(2048 - start);
        out[copied..copied + count].copy_from_slice(&sector[start..start + count]);
        copied += count;
    }
    Ok(out)
}

/// The commands of the stream call (`CdvdStCmd_t`), in the packet's fourth word.
mod stream_command {
    pub const START: u32 = 1;
    pub const READ: u32 = 2;
    pub const STOP: u32 = 3;
    pub const SEEK: u32 = 4;
    pub const INIT: u32 = 5;
    pub const STAT: u32 = 6;
    pub const PAUSE: u32 = 7;
    pub const RESUME: u32 = 8;
    pub const SEEK_FAST: u32 = 9;
}

impl Service {
    /// N command 9, sceCdStream(lbn, sectors, buffer, command, mode): the packet is five words.
    /// The result is the command's answer: 1 for success, the sectors read for a read (with the
    /// error in the upper half), the sectors buffered for a status.
    fn stream(
        &self,
        input: &[u8],
        disc: &mut Option<DiscFs>,
        state: &mut State,
    ) -> Result<(u32, Vec<ServiceDma>), HleError> {
        use stream_command as command;
        need(input, 20)?;
        let (lbn, sectors, buffer, which) = (
            word(input, 0),
            word(input, 4),
            word(input, 8),
            word(input, 12),
        );
        let total = disc.as_ref().map(DiscFs::volume_sectors);
        let ready = state.snapshot.initialized && !state.snapshot.tray_open && total.is_some();
        let stream = &mut state.stream;
        let result = match which {
            command::INIT => {
                *stream = Stream {
                    bufmax: lbn,
                    bankmax: sectors,
                    ..Stream::default()
                };
                1
            }
            command::START | command::SEEK | command::SEEK_FAST if !ready => {
                state.snapshot.error = NO_DISC;
                0
            }
            command::START | command::SEEK | command::SEEK_FAST => {
                if lbn >= total.unwrap_or(0) {
                    state.snapshot.error = BAD_POSITION;
                    0
                } else {
                    stream.position = lbn;
                    stream.started |= which == command::START;
                    stream.paused = false;
                    state.snapshot.error = 0;
                    state.snapshot.current_lsn = lbn;
                    if which == command::START {
                        state.snapshot.status = READING;
                    }
                    1
                }
            }
            command::STOP => {
                stream.started = false;
                stream.paused = false;
                state.snapshot.status = PAUSE;
                1
            }
            command::PAUSE | command::RESUME => {
                stream.paused = which == command::PAUSE;
                1
            }
            command::STAT => {
                let left = total.unwrap_or(0).saturating_sub(stream.position);
                if stream.started && !stream.paused {
                    left.min(stream.bufmax)
                } else {
                    0
                }
            }
            command::READ => {
                if !stream.started || stream.paused || !ready {
                    return Ok((0, Vec::new()));
                }
                let left = total.unwrap_or(0).saturating_sub(stream.position);
                // What the ring holds; a stream that was never given a ring holds one sector.
                let count = sectors.min(left).min(stream.bufmax.max(1));
                if count == 0 {
                    return Ok((0, Vec::new()));
                }
                let length = count * 2048;
                let destination = ee_range(buffer, length)?;
                let start = stream.position;
                stream.position += count;
                state.snapshot.current_lsn = stream.position;
                state.snapshot.read_bytes += u64::from(length);
                state.snapshot.error = 0;
                return Ok((
                    count,
                    vec![ServiceDma {
                        destination,
                        source: DmaSource::DiscRange {
                            offset: u64::from(start) * 2048,
                            length,
                        },
                    }],
                ));
            }
            _ => return Err(unsupported(self.sid, 9)),
        };
        Ok((result, Vec::new()))
    }

    fn search(
        &self,
        input: &[u8],
        disc: &mut Option<DiscFs>,
        state: &mut State,
    ) -> Result<(u32, Vec<ServiceDma>), HleError> {
        if state.snapshot.pending {
            return Err(unsupported(self.sid, 0));
        }
        let extended = match input.len() {
            0x124 => false,
            0x128 => true,
            0x12c if word(input, 0x128) == 0 => true,
            0x12c => return Err(unsupported(self.sid, 0)), // layer1 mapping is not supplied
            _ => return Err(invalid("unsupported CDVD search packet width")),
        };
        let name_at = if extended { 36 } else { 32 };
        let dest_at = name_at + 256;
        let transfer_len = if extended { 36 } else { 32 };
        let destination = metadata_destination(word(input, dest_at), transfer_len)?;
        let path = &input[name_at..name_at + 256];
        let end = path
            .iter()
            .position(|&byte| byte == 0)
            .ok_or_else(|| invalid("unterminated CDVD search path"))?;
        let path = std::str::from_utf8(&path[..end])
            .map_err(|_| invalid("CDVD search path is not UTF8"))?;
        let mut bytes = input[..transfer_len as usize].to_vec();
        let entry = if !state.snapshot.initialized || state.snapshot.tray_open || disc.is_none() {
            state.snapshot.error = if !state.snapshot.initialized {
                NOT_READY
            } else if state.snapshot.tray_open {
                0x11
            } else {
                NO_DISC
            };
            None
        } else {
            match disc.as_mut().unwrap().find(path) {
                Ok(entry) => Some(entry),
                Err(DiscError::NotFound(_)) => None,
                Err(error) => return Err(error.into()),
            }
        };
        let found = entry.is_some();
        if let Some(entry) = entry {
            bytes[..32].copy_from_slice(&file_record(&entry));
            if extended {
                put(&mut bytes, 32, u32::from(entry.flags));
            }
            state.snapshot.error = 0;
        }
        Ok((u32::from(found), vec![bytes_dma(destination, bytes)]))
    }

    fn read(
        &self,
        input: &[u8; 24],
        iop: Option<&mut Memory>,
        disc: &mut Option<DiscFs>,
        state: &mut State,
    ) -> Result<(u32, Vec<ServiceDma>, Option<Completion>), HleError> {
        if input[14] != 0 {
            return Err(unsupported(self.sid, if iop.is_some() { 13 } else { 1 }));
        } // cooked2048 only
        let lsn = word(input, 0);
        let sectors = word(input, 4);
        let total = sectors
            .checked_mul(2048)
            .ok_or_else(|| invalid("CDVD byte count overflows"))?;
        let caller_destination = word(input, 8);
        let position_dest = metadata_destination(word(input, 20), 4)?;
        if state.snapshot.pending {
            return Ok((0, Vec::new(), None));
        }
        let error = if !state.snapshot.initialized {
            NOT_READY
        } else if state.snapshot.tray_open {
            0x11
        } else if disc.is_none() {
            NO_DISC
        } else if sectors == 0 {
            BAD_LENGTH
        } else if lsn
            .checked_add(sectors)
            .is_none_or(|end| end > disc.as_ref().unwrap().volume_sectors())
        {
            BAD_POSITION
        } else {
            0
        };
        // sceCdReadIOPMem uses the same packet but transfers sectors directly
        // into IOP RAM. Only the read position crosses SIF. Stage all sectors
        // first so an I/O failure leaves the destination untouched.
        if let Some(memory) = iop {
            let destination = iop_address(caller_destination, total as usize)?;
            state.snapshot.error = error;
            if error == 0 {
                let fs = disc.as_mut().unwrap();
                match disc_bytes(fs, u64::from(lsn) * 2048, total as usize) {
                    Ok(bytes) => {
                        memory.load(destination, &bytes)?;
                        state.snapshot.pending = true;
                        state.snapshot.status = READING;
                        return Ok((
                            total,
                            vec![bytes_dma(position_dest, total.to_le_bytes().to_vec())],
                            Some(Completion::Read {
                                end_lsn: lsn + sectors,
                                bytes: total,
                            }),
                        ));
                    }
                    Err(DiscError::Backend(_) | DiscError::Invalid(_)) => {
                        state.snapshot.error = READ_ERROR;
                        state.snapshot.status = ERROR;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            return Ok((
                0,
                vec![bytes_dma(position_dest, 0u32.to_le_bytes().to_vec())],
                None,
            ));
        }
        let destination = ee_range(caller_destination, total)?;
        let alignment = if state.profile.cdvdfsv_version > 0x104 {
            64
        } else {
            16
        };
        let remainder_size = 16 + alignment * 2;
        let remainder_dest = metadata_destination(word(input, 16), remainder_size)?;
        let mut remainder = vec![0; remainder_size as usize];
        if error != 0 {
            state.snapshot.error = error;
            return Ok((
                0,
                vec![
                    bytes_dma(remainder_dest, remainder),
                    bytes_dma(position_dest, 0u32.to_le_bytes().to_vec()),
                ],
                None,
            ));
        }
        let prefix = ((alignment - destination % alignment) % alignment).min(total);
        let suffix = (total - prefix) % alignment;
        let middle = total - prefix - suffix;
        let offset = u64::from(lsn) * 2048;
        let fs = disc.as_mut().unwrap();
        let boundary = disc_bytes(fs, offset, prefix as usize).and_then(|front| {
            disc_bytes(fs, offset + u64::from(total - suffix), suffix as usize)
                .map(|back| (front, back))
        });
        let (front, back) = match boundary {
            Ok(bytes) => bytes,
            Err(DiscError::Backend(_) | DiscError::Invalid(_)) => {
                state.snapshot.error = READ_ERROR;
                state.snapshot.status = ERROR;
                return Ok((
                    0,
                    vec![
                        bytes_dma(remainder_dest, remainder),
                        bytes_dma(position_dest, 0u32.to_le_bytes().to_vec()),
                    ],
                    None,
                ));
            }
            Err(error) => return Err(error.into()),
        };
        put(&mut remainder, 0, prefix);
        put(&mut remainder, 4, suffix);
        put(&mut remainder, 8, caller_destination);
        put(&mut remainder, 12, caller_destination + total - suffix);
        remainder[16..16 + front.len()].copy_from_slice(&front);
        let back_at = 16 + alignment as usize;
        remainder[back_at..back_at + back.len()].copy_from_slice(&back);
        let mut extras = Vec::with_capacity(3);
        if middle != 0 {
            extras.push(ServiceDma {
                destination: destination + prefix,
                source: DmaSource::DiscRange {
                    offset: offset + u64::from(prefix),
                    length: middle,
                },
            });
        }
        extras.push(bytes_dma(remainder_dest, remainder));
        extras.push(bytes_dma(position_dest, total.to_le_bytes().to_vec()));
        state.snapshot.pending = true;
        state.snapshot.status = READING;
        state.snapshot.error = 0;
        Ok((
            total,
            extras,
            Some(Completion::Read {
                end_lsn: lsn + sectors,
                bytes: total,
            }),
        ))
    }
}

impl RpcService for Service {
    fn max_extra_dma(&self) -> usize {
        match self.sid {
            NCMD => 3,
            SEARCH => 1,
            _ => 0,
        }
    }
    fn take_extra_dma(&mut self) -> Vec<ServiceDma> {
        std::mem::take(&mut self.extras)
    }
    fn transfer_complete(&mut self) {
        if let Some(Some(completion)) = self.completions.pop_front() {
            let mut state = self.drive.0.borrow_mut();
            state.snapshot.pending = false;
            match completion {
                Completion::Read { end_lsn, bytes } => {
                    state.snapshot.current_lsn = end_lsn;
                    state.snapshot.read_bytes += u64::from(bytes);
                    state.snapshot.status = PAUSE;
                }
                Completion::Control { status, lsn } => {
                    state.snapshot.status = status;
                    state.snapshot.current_lsn = lsn;
                }
            }
        }
    }
    fn call(
        &mut self,
        function: u32,
        buffer: u32,
        size: u32,
        reply_buffer: u32,
        memory: &mut Memory,
        disc: &mut Option<DiscFs>,
    ) -> Result<Option<u32>, HleError> {
        if !self.extras.is_empty() {
            return Err(HleError::Capacity("CDVD extra DMA was not taken"));
        }
        let input = memory.read(iop_address(buffer, size as usize)?, size as usize)?;
        let reply_address = iop_address(reply_buffer, 16)?;
        let mut state = self.drive.0.borrow().clone();
        let mut output = [0; 16];
        let mut extras = Vec::new();
        let mut completion = None;
        let result = match self.sid {
            INIT if function == 0 => {
                need(input, 4)?;
                let mode = word(input, 0);
                if !matches!(mode, 0 | 1 | 5) || state.snapshot.pending {
                    return Err(unsupported(self.sid, function));
                }
                state.snapshot.initialized = mode != 5;
                state.snapshot.status = if mode != 5 && disc.is_some() && !state.snapshot.tray_open
                {
                    PAUSE
                } else {
                    STOP
                };
                state.snapshot.error = 0;
                put(&mut output, 4, state.profile.cdvdfsv_version);
                put(&mut output, 8, state.profile.cdvdman_version);
                1 // initialization/deinitialization actually changed library state
            }
            READY | READY_ALT if function == 0 => {
                need(input, 4)?;
                if word(input, 0) > 1 {
                    return Err(unsupported(self.sid, function));
                }
                if state.snapshot.initialized
                    && !state.snapshot.tray_open
                    && disc.is_some()
                    && !state.snapshot.pending
                    && state.snapshot.error == 0
                {
                    2
                } else {
                    6
                }
            }
            SCMD => match function {
                1 => {
                    let rtc = state
                        .profile
                        .rtc
                        .ok_or_else(|| unsupported(self.sid, function))?;
                    output[4..12].copy_from_slice(&rtc);
                    1
                }
                3 => {
                    if state.snapshot.tray_open || disc.is_none() {
                        0
                    } else {
                        u32::from(
                            state
                                .profile
                                .disc_type
                                .ok_or_else(|| unsupported(self.sid, function))?,
                        )
                    }
                }
                4 => state.snapshot.error,
                5 => {
                    need(input, 4)?;
                    if state.snapshot.pending {
                        return Err(unsupported(self.sid, function));
                    }
                    match tray_request(&mut state.snapshot, word(input, 0), disc.is_some()) {
                        Some(changed) => put(&mut output, 4, u32::from(changed)),
                        None => return Err(invalid("unknown CDVD tray request")),
                    }
                    1
                }
                0x0c => state.snapshot.status,
                // sceCdBreak: whatever the drive is doing is abandoned and the error says so (ABRT)
                // until the next command. The drive reads at once, so a read in flight cannot be
                // taken back; the data and the drive's busy state are left to arrive.
                0x16 => {
                    state.snapshot.error = 1;
                    if !state.snapshot.pending && state.snapshot.initialized {
                        state.snapshot.status = if state.snapshot.tray_open {
                            OPEN
                        } else {
                            PAUSE
                        };
                    }
                    state.stream.started = false;
                    1
                }
                0x22 => {
                    need(input, 4)?;
                    let mode = word(input, 0);
                    if !(1..=2).contains(&mode) {
                        return Err(invalid("unknown CDVD media mode"));
                    }
                    state.snapshot.media_mode = mode;
                    1
                }
                _ => return Err(unsupported(self.sid, function)),
            },
            POFF if function == 1 => 1,
            SEARCH if function == 0 => {
                let (result, transfers) = self.search(input, disc, &mut state)?;
                extras = transfers;
                result
            }
            NCMD => match function {
                1 | 13 => {
                    let packet = *input
                        .first_chunk::<24>()
                        .ok_or_else(|| invalid("truncated CDVD RPC input"))?;
                    let iop = (function == 13).then_some(&mut *memory);
                    let (result, transfers, finished) =
                        self.read(&packet, iop, disc, &mut state)?;
                    extras = transfers;
                    completion = finished;
                    result
                }
                5..=8 => {
                    let lsn = if function == 5 {
                        need(input, 4)?;
                        word(input, 0)
                    } else {
                        state.snapshot.current_lsn
                    };
                    if state.snapshot.pending {
                        return Err(unsupported(self.sid, function));
                    } else if !state.snapshot.initialized
                        || state.snapshot.tray_open
                        || disc.is_none()
                    {
                        state.snapshot.error = NO_DISC;
                        0
                    } else if function == 5 && lsn >= disc.as_ref().unwrap().volume_sectors() {
                        state.snapshot.error = BAD_POSITION;
                        0
                    } else {
                        let status = match function {
                            5 | 8 => PAUSE,
                            6 => SPIN,
                            _ => STOP,
                        };
                        state.snapshot.status = if function == 5 { SEEK } else { status };
                        state.snapshot.pending = true;
                        state.snapshot.error = 0;
                        completion = Some(Completion::Control { status, lsn });
                        1
                    }
                }
                9 => {
                    let (result, transfers) = self.stream(input, disc, &mut state)?;
                    extras = transfers;
                    result
                }
                14 => {
                    if state.snapshot.initialized
                        && !state.snapshot.pending
                        && !state.snapshot.tray_open
                        && disc.is_some()
                        && state.snapshot.error == 0
                    {
                        2
                    } else {
                        6
                    }
                }
                _ => return Err(unsupported(self.sid, function)),
            },
            _ => return Err(unsupported(self.sid, function)),
        };
        put(&mut output, 0, result);
        memory.load(reply_address, &output)?;
        *self.drive.0.borrow_mut() = state;
        self.extras = extras;
        self.completions.push_back(completion);
        Ok(Some(reply_buffer))
    }
}
