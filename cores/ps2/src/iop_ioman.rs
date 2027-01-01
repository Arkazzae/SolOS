//! Native ioman, the IOP's file manager: `open`, `close`, `read` and `lseek`
//! (exports 4, 5, 6 and 8) on the devices of a retail boot, `tty` and the
//! disc's `cdrom`, and `AddDrv`/`DelDrv` (20, 21) for drivers modules bring.
//! Own implementation after ps2sdk's open ioman and the `cdrom` driver of
//! its cdvdman:
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/ioman/src/ioman.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/cdvd/cdvdman/src/cdvdman.c>
//!
//! Sixteen descriptors. ioman's start leaves `tty00:` open as 0 (read and
//! write) and 1 (write), so the first file gets 2. `tty` answers 0 to
//! everything. A `cdrom` file opens read-only whatever the mode asks; reads
//! stop at its end, and its lseek is cdvdman's: SEEK_END is the size minus
//! the offset, and a position past the end becomes the end. Names are found
//! as cdvdman finds them (`;1` optional), plus its raw
//! `sce_cdvd_lsn<LSN>_size<BYTES>` files. A device nobody added gives
//! ENODEV, as ioman does. `rom0:ROMVER` serves the console's BIOS version
//! string. Disc reads finish at once: no seek time yet.
//!
//! `mcs0:` and `mcs1:` are the memory card behind SIO2 as a native file
//! layer: saves are created, written and read in MCMAN's own directory
//! format (the `mc` module), the root directory, MCMAN's 31-name limit and
//! epoch stamps, with remove and root-directory listing. They are no device-table entry, so a
//! module's AddDrv or DelDrv can neither replace nor remove them, and a
//! FILEIO write reads its payload from EE RAM using the SDK's pointer and unaligned prefix.
//!
//! Sixteen device slots, `tty`, `rom` and `cdrom` in the first three, as
//! ioman, romdrv and cdvdman add them at boot. A module's driver (MCMAN's
//! `mc`) takes the first free slot; the BIOS runs its `init` and `deinit` as
//! guest code in the caller's thread and tells this module the outcome. Its
//! name is read once, at AddDrv.
//!
//! What a retail console has but this does not is an error, not a made-up
//! answer: the second DVD layer (`cdrom1:`), streaming opens
//! (mode bit 0x40000000, cdvdman's sceCdSt reads), and files on a device a
//! module added, whose operations are guest code this does not call yet.
use crate::disc_fs::{DiscError, DiscFs, FileEntry};
use crate::mc::{DirEntry, McError, MemoryCard, Save};
use std::fmt;

pub const VERSION: u16 = 0x0101;
pub const ORDINALS: &[u16] = &[4, 5, 6, 7, 8, 20, 21];

pub const ENOENT: i32 = -2;
pub const EIO: i32 = -5;
pub const EBADF: i32 = -9;
pub const EACCES: i32 = -13;
pub const EBUSY: i32 = -16;
pub const ENODEV: i32 = -19;
pub const ENOTDIR: i32 = -20;
pub const EISDIR: i32 = -21;
pub const EINVAL: i32 = -22;
pub const EMFILE: i32 = -24;
pub const ENOSPC: i32 = -28;

const FILES: usize = 16;
const DEVICES: usize = 16;
const O_RDONLY: u32 = 1;
const O_WRONLY: u32 = 2;
const O_RDWR: u32 = 3;
const O_CREAT: u32 = 0x0200;
const O_TRUNC: u32 = 0x0400;
/// cdvdman's stream read (sceCdSt) instead of ordinary reads.
const MODE_STREAM: u32 = 0x4000_0000;
/// With MODE_STREAM clear: read through cdvdman's file cache on the host,
/// which only a cache path set by sceCdCacheInit enables.
const MODE_CACHE: u32 = 0x1000_0000;
/// Only the start of a name reaches cdvdman's 128-byte copy of it.
const NAME_BYTES: usize = 127;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported(&'static str),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "native IOP ioman {self:?}")
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum File {
    Tty { mode: u32 },
    Disc { entry: FileEntry, position: u32 },
    Rom { position: u32 },
    /// A save on the card in PORT's slot, opened as `mcs0:` or `mcs1:`.
    Card {
        port: u8,
        save: Save,
        position: u32,
        mode: u32,
    },
    /// `mcs0:`/`mcs1:` opened with dopen: dread walks the root directory
    /// from INDEX.
    Dir { port: u8, index: u32 },
}

/// A listed entry as io_common's `io_dirent_t`: the io_stat_t of mode, attr,
/// size and three 8-byte stamps with the size's high half, then the 256-byte
/// name and the private word, zero as the caller never gets one back.
fn dirent_bytes(entry: &DirEntry) -> Vec<u8> {
    let mut bytes = vec![0u8; 300];
    // Classic ioman reports SCE_STM permissions/type, not MCMAN's Exists/Closed/internal bits.
    let mode = (entry.mode & (0x0f | 0x1800)) | if entry.mode & 0x20 != 0 { 0x20 } else { 0x10 };
    bytes[0..4].copy_from_slice(&mode.to_le_bytes());
    bytes[4..8].copy_from_slice(&entry.attr.to_le_bytes());
    bytes[8..12].copy_from_slice(&entry.size.to_le_bytes());
    bytes[12..20].copy_from_slice(&entry.stamp); // ctime
    // The memory-card driver has no access timestamp; leave atime zero.
    bytes[28..36].copy_from_slice(&entry.modified); // mtime
    // 36..40: hisize, zero — a save is under 4 GiB.
    let name = &entry.name[..entry.name.len().min(255)];
    bytes[40..40 + name.len()].copy_from_slice(name);
    bytes
}

/// What a card file error costs the caller, in ioman's errno money.
fn card_errno(error: McError) -> i32 {
    match error {
        McError::NoCard => ENODEV,
        McError::NotFound => ENOENT,
        McError::IsDirectory => EISDIR,
        McError::Name => EINVAL,
        McError::NoSpace => ENOSPC,
        McError::Io => EIO,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Driver {
    Tty,
    Rom,
    Cdrom,
    /// A module's `iop_io_device_t`, at this IOP address.
    Guest(u32),
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Device {
    name: Vec<u8>,
    driver: Driver,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Ioman {
    files: [Option<File>; FILES],
    devices: [Option<Device>; DEVICES],
}

impl Default for Ioman {
    fn default() -> Self {
        Self::new()
    }
}

/// `device[unit]:file` split the way ioman splits it: the device name
/// without its trailing digits, those digits as the unit, and the file part.
fn split_path(name: &[u8]) -> Option<(&[u8], u32, &[u8])> {
    let name = &name[name.iter().take_while(|&&b| b == b' ').count()..];
    let colon = name.iter().position(|&b| b == b':')?;
    let (device, file) = (&name[..colon], &name[colon + 1..]);
    let digits = device
        .iter()
        .rev()
        .take_while(|b| b.is_ascii_digit())
        .count();
    let (device, unit) = device.split_at(device.len() - digits);
    Some((device, leading_number(unit), file))
}

/// strtol's value of the digits NAME starts with (0 if none), as cdvdman
/// reads the numbers of an `sce_cdvd_lsn` name.
fn leading_number(name: &[u8]) -> u32 {
    name.iter()
        .take_while(|b| b.is_ascii_digit())
        .fold(0u32, |n, &b| {
            n.wrapping_mul(10).wrapping_add(u32::from(b - b'0'))
        })
}

impl Ioman {
    /// As ioman leaves itself after its start.
    pub fn new() -> Self {
        let mut files: [Option<File>; FILES] = Default::default();
        files[0] = Some(File::Tty { mode: O_RDWR });
        files[1] = Some(File::Tty { mode: O_WRONLY });
        let mut devices: [Option<Device>; DEVICES] = Default::default();
        for (slot, (name, driver)) in [
            (&b"tty"[..], Driver::Tty),
            (b"rom", Driver::Rom),
            (b"cdrom", Driver::Cdrom),
        ]
        .into_iter()
        .enumerate()
        {
            devices[slot] = Some(Device {
                name: name.to_vec(),
                driver,
            });
        }
        Self { files, devices }
    }

    /// AddDrv's first half: the slot the device at DEVICE (an IOP address)
    /// takes under NAME, before its driver's `init` runs; None when all are
    /// used, and AddDrv gives -1 without calling it.
    pub fn add_device(&mut self, name: &[u8], device: u32) -> Option<usize> {
        let slot = self.devices.iter().position(Option::is_none)?;
        self.devices[slot] = Some(Device {
            name: name.to_vec(),
            driver: Driver::Guest(device),
        });
        Some(slot)
    }

    /// AddDrv's second half, once `init` returned RESULT: a negative one
    /// takes the device out again. AddDrv's own result.
    pub fn device_initialized(&mut self, slot: usize, result: i32) -> i32 {
        if result < 0 {
            self.devices[slot] = None;
            -1
        } else {
            0
        }
    }

    /// DelDrv's lookup: the first slot named NAME, with the module's device
    /// address when its `deinit` is guest code (None for the boot devices,
    /// whose `deinit` does nothing to undo).
    pub fn find_device(&self, name: &[u8]) -> Option<(usize, Option<u32>)> {
        self.devices.iter().enumerate().find_map(|(slot, device)| {
            let device = device.as_ref().filter(|d| d.name == name)?;
            let guest = match device.driver {
                Driver::Guest(address) => Some(address),
                _ => None,
            };
            Some((slot, guest))
        })
    }

    /// DelDrv's end, after any `deinit`; DelDrv then gives 0.
    pub fn remove_device(&mut self, slot: usize) {
        self.devices[slot] = None;
    }

    /// A descriptor, or a negative errno, for NAME (`device[unit]:file`,
    /// without its NUL) opened with MODE, over DISC and the two CARD slots.
    pub fn open(
        &mut self,
        disc: Option<&mut DiscFs>,
        cards: [&mut MemoryCard; 2],
        name: &[u8],
        mode: u32,
    ) -> Result<i32, Error> {
        let Some(slot) = self.files.iter().position(Option::is_none) else {
            return Ok(EMFILE);
        };
        let Some((device, unit, file)) = split_path(name) else {
            return Ok(ENODEV);
        };
        let driver = self
            .devices
            .iter()
            .flatten()
            .find(|d| d.name == device)
            .map(|d| d.driver);
        let opened = match driver {
            Some(Driver::Tty) => File::Tty { mode },
            Some(Driver::Cdrom) => match open_disc(disc, unit, file, mode)? {
                Ok(file) => file,
                Err(code) => return Ok(code),
            },
            Some(Driver::Rom) => match open_rom(unit, file, mode)? {
                Ok(file) => file,
                Err(code) => return Ok(code),
            },
            Some(Driver::Guest(_)) => {
                return Err(Error::Unsupported(
                    "files on a device a module added (its operations are guest code)",
                ));
            }
            None if device == b"mcs" && unit < 2 => {
                match cards[unit as usize].mc_open(file, mode & O_CREAT != 0, mode & O_TRUNC != 0) {
                    Ok(save) => File::Card {
                        port: unit as u8,
                        save,
                        position: 0,
                        mode,
                    },
                    Err(error) => return Ok(card_errno(error)),
                }
            }
            None => return Ok(ENODEV),
        };
        if let File::Card { port, save, .. } = &opened {
            self.share_card_save(*port, *save);
        }
        self.files[slot] = Some(opened);
        Ok(slot as i32)
    }

    fn share_card_save(&mut self, port: u8, current: Save) {
        for file in self.files.iter_mut().flatten() {
            if let File::Card { port: other_port, save, .. } = file
                && *other_port == port && save.entry == current.entry
            {
                *save = current;
            }
        }
    }

    pub fn close(&mut self, fd: i32) -> i32 {
        match self.slot(fd) {
            Some(slot) => {
                self.files[slot] = None;
                0
            }
            None => EBADF,
        }
    }

    /// ioman's `remove`: a card save goes away. A device whose driver has no
    /// remove op gives -1 and a device nobody added ENODEV, as ioman does.
    pub fn remove(&mut self, cards: [&mut MemoryCard; 2], name: &[u8]) -> i32 {
        let Some((device, unit, file)) = split_path(name) else {
            return ENODEV;
        };
        if device == b"mcs" && unit < 2 {
            let save = match cards[unit as usize].mc_open(file, false, false) {
                Ok(save) => save,
                Err(error) => return card_errno(error),
            };
            // MCMAN denies removing a file with a live handle. Its clusters must not be
            // handed to another save while the old descriptor can still write into them.
            if self.files.iter().flatten().any(|f| matches!(f, File::Card { port, save: open, .. }
                if u32::from(*port) == unit && open.entry == save.entry))
            {
                return EACCES;
            }
            return match cards[unit as usize].mc_remove(file) {
                Ok(()) => 0,
                Err(error) => card_errno(error),
            };
        }
        let known = self.devices.iter().flatten().any(|d| d.name == device);
        if known {
            -1
        } else {
            ENODEV
        }
    }

    /// ioman's `dopen`: the card's root directory to list. A file part is
    /// ENOTDIR; the disc has no listing here yet.
    pub fn dopen(
        &mut self,
        cards: [&mut MemoryCard; 2],
        name: &[u8],
    ) -> Result<i32, Error> {
        let Some(slot) = self.files.iter().position(Option::is_none) else {
            return Ok(EMFILE);
        };
        let Some((device, unit, file)) = split_path(name) else {
            return Ok(ENODEV);
        };
        if file.iter().any(|&b| b != b'\\' && b != b'/') {
            return Ok(ENOTDIR);
        }
        if device != b"mcs" || unit >= 2 {
            let known = self.devices.iter().flatten().any(|d| d.name == device);
            return if known {
                Err(Error::Unsupported(
                    "a directory listing of the disc (cdvdman's dopen is guest-side work here)",
                ))
            } else {
                Ok(ENODEV)
            };
        }
        if !cards[unit as usize].is_present() {
            return Ok(ENODEV);
        }
        self.files[slot] = Some(File::Dir {
            port: unit as u8,
            index: 0,
        });
        Ok(slot as i32)
    }

    /// One `io_dirent_t` of bytes and the result: 1 for an entry, 0 past the
    /// last, or a negative errno.
    pub fn dread(&mut self, cards: [&mut MemoryCard; 2], fd: i32) -> (i32, Vec<u8>) {
        let Some(slot) = self.slot(fd) else {
            return (EBADF, Vec::new());
        };
        let File::Dir { port, index } = self.files[slot].as_mut().unwrap() else {
            return (EBADF, Vec::new());
        };
        let entries = match cards[*port as usize].mc_list() {
            Ok(entries) => entries,
            Err(error) => return (card_errno(error), Vec::new()),
        };
        let Some(entry) = entries.get(*index as usize) else {
            return (0, Vec::new());
        };
        *index += 1;
        (1, dirent_bytes(entry))
    }

    /// The bytes read and the result: their count, or a negative errno with
    /// no bytes. The position moves past what was read.
    pub fn read(
        &mut self,
        disc: Option<&mut DiscFs>,
        cards: [&mut MemoryCard; 2],
        fd: i32,
        size: i32,
    ) -> (i32, Vec<u8>) {
        let Some(slot) = self.slot(fd) else {
            return (EBADF, Vec::new());
        };
        let (entry, position) = match self.files[slot].as_mut().unwrap() {
            File::Tty { mode } if *mode & O_RDONLY != 0 => return (0, Vec::new()),
            File::Tty { .. } => return (EBADF, Vec::new()),
            File::Dir { .. } => return (EBADF, Vec::new()),
            File::Card {
                port,
                save,
                position,
                mode,
            } => {
                if *mode & O_RDONLY == 0 {
                    return (EBADF, Vec::new());
                }
                if size < 0 {
                    return (EINVAL, Vec::new());
                }
                let bytes = cards[*port as usize].mc_read(save, *position, size as usize);
                *position += bytes.len() as u32;
                return (bytes.len() as i32, bytes);
            }
            File::Rom { position } => {
                let data = ROMVER_DATA;
                if size < 0 {
                    return (EINVAL, Vec::new());
                }
                let available = (*position as usize).min(data.len());
                let remaining = &data[available..];
                let to_read = (size as usize).min(remaining.len());
                *position += to_read as u32;
                return (to_read as i32, remaining[..to_read].to_vec());
            }
            File::Disc { entry, position } => (entry, position),
        };
        if size < 0 {
            return (EINVAL, Vec::new());
        }
        let Some(disc) = disc else {
            return (EBUSY, Vec::new());
        };
        // Past the end (a negative seek), cdvdman reads outside the file.
        if *position > entry.size {
            return (EIO, Vec::new());
        }
        let mut bytes = vec![0; (size as u32).min(entry.size - *position) as usize];
        match disc.read_at(entry, u64::from(*position), &mut bytes) {
            Ok(count) => {
                bytes.truncate(count);
                *position += count as u32;
                (count as i32, bytes)
            }
            Err(_) => (EIO, Vec::new()),
        }
    }

    /// The count of bytes written, or a negative errno. CLAIMED is what the
    /// caller announced: `tty` accepts that many without looking, a card
    /// write needs all of them in hand, and nothing else takes any.
    pub fn write(
        &mut self,
        cards: [&mut MemoryCard; 2],
        fd: i32,
        bytes: &[u8],
        claimed: i32,
    ) -> i32 {
        let Some(slot) = self.slot(fd) else {
            return EBADF;
        };
        let result = match self.files[slot].as_mut().unwrap() {
            File::Tty { mode } if *mode & (O_WRONLY | O_RDWR) != 0 => claimed,
            File::Card {
                port,
                save,
                position,
                mode,
            } => {
                if *mode & O_WRONLY == 0 {
                    return EBADF;
                }
                if bytes.len() as i32 != claimed {
                    return EINVAL;
                }
                match cards[*port as usize].mc_write(save, *position, bytes) {
                    Ok(count) => {
                        *position += count as u32;
                        count as i32
                    }
                    Err(error) => card_errno(error),
                }
            }
            File::Tty { .. } | File::Disc { .. } | File::Rom { .. } | File::Dir { .. } => EBADF,
        };
        if result >= 0
            && let Some(File::Card { port, save, .. }) = self.files[slot].as_ref()
        {
            self.share_card_save(*port, *save);
        }
        result
    }

    /// The new position, or a negative errno. cdvdman also returns, and
    /// keeps, a position before the start: the caller sees it as an error.
    pub fn lseek(&mut self, fd: i32, offset: i32, whence: u32) -> i32 {
        let Some(slot) = self.slot(fd) else {
            return EBADF;
        };
        if whence > 2 {
            return EINVAL;
        }
        let (size, position) = match self.files[slot].as_mut().unwrap() {
            File::Tty { .. } => return 0,
            File::Dir { .. } => return EBADF,
            File::Rom { position } => (ROMVER_DATA.len() as i32, position),
            File::Disc { entry, position } => (entry.size as i32, position),
            File::Card { save, position, .. } => {
                // MCMAN's McSeek adds the offset at SEEK_END, permits holes, and clamps below zero.
                let wanted = match whence {
                    0 => offset,
                    1 => (*position as i32).wrapping_add(offset),
                    _ => (save.size as i32).wrapping_add(offset),
                }.max(0);
                *position = wanted as u32;
                return wanted;
            }
        };
        let wanted = match whence {
            0 => offset,
            1 => (*position as i32).wrapping_add(offset),
            _ => size.wrapping_sub(offset),
        };
        let wanted = if wanted > size { size } else { wanted };
        *position = wanted as u32;
        wanted
    }

    fn slot(&self, fd: i32) -> Option<usize> {
        let slot = usize::try_from(fd).ok()?;
        self.files.get(slot)?.as_ref().map(|_| slot)
    }
}

/// cdvdman's `cdrom_open`: the file, or a negative errno.
fn open_disc(
    disc: Option<&mut DiscFs>,
    unit: u32,
    name: &[u8],
    mode: u32,
) -> Result<Result<File, i32>, Error> {
    if unit >= 2 {
        return Ok(Err(ENOENT));
    }
    let name = &name[..name.len().min(NAME_BYTES)];
    let entry = if let Some(rest) = name.strip_prefix(b"sce_cdvd_lsn") {
        let Some(split) = rest.iter().position(|&b| b == b'_') else {
            return Ok(Err(ENOENT));
        };
        if unit == 1 {
            return Err(Error::Unsupported("cdrom1: (the second DVD layer)"));
        }
        // cdvdman skips "_size" without checking it.
        FileEntry {
            name: String::from_utf8_lossy(name).into_owned(),
            extent: leading_number(rest),
            size: leading_number(rest.get(split + 5..).unwrap_or_default()),
            is_directory: false,
            recording_date: [0; 7],
            flags: 0,
        }
    } else {
        let Some(disc) = disc else {
            return Ok(Err(EBUSY));
        };
        if unit == 1 {
            return Err(Error::Unsupported("cdrom1: (the second DVD layer)"));
        }
        let Ok(path) = std::str::from_utf8(name) else {
            return Ok(Err(ENOENT));
        };
        match disc.find(path) {
            Ok(entry) if !entry.is_directory => entry,
            Ok(_) => return Ok(Err(ENOENT)),
            Err(DiscError::Backend(_)) => return Ok(Err(EIO)),
            Err(_) => return Ok(Err(ENOENT)),
        }
    };
    if mode & MODE_STREAM != 0 {
        return Err(Error::Unsupported("streaming opens (sceCdSt reads)"));
    }
    if mode & (MODE_STREAM | MODE_CACHE) == MODE_CACHE {
        return Ok(Err(ENODEV));
    }
    Ok(Ok(File::Disc { entry, position: 0 }))
}

const ROMVER_DATA: &[u8] = b"0160AC20010427\n\0";

/// romdrv's `rom_open`: synthetic firmware files, or a negative errno.
fn open_rom(unit: u32, name: &[u8], _mode: u32) -> Result<Result<File, i32>, Error> {
    if unit != 0 {
        return Ok(Err(ENODEV));
    }
    let name = &name[..name.len().min(NAME_BYTES)];
    let path = name.strip_prefix(b"/").unwrap_or(name);
    let path = path.strip_prefix(b"\\").unwrap_or(path);
    if path.eq_ignore_ascii_case(b"ROMVER") {
        Ok(Ok(File::Rom { position: 0 }))
    } else {
        Ok(Err(ENOENT))
    }
}
