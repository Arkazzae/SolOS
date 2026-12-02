//! A sound card's controls (ALSA's mixer) by their names, through the control device's ioctls
//! (sound/asound.h), with no alsa-lib: the handheld's volume is its codec's `digital volume` and
//! `DAC volume` (docs/ui.md). The structures' sizes are those of every kernel from 4.9 on (4.9 kept a
//! timestamp in the value's reserved bytes and the dimensions in the info's), so the ioctls' numbers
//! are the same.

use std::ffi::c_long;
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{Mode, OFlags};
use rustix::ioctl::{Opcode, Updater, ioctl, opcode};

/// SNDRV_CTL_ELEM_IFACE_MIXER.
const IFACE_MIXER: i32 = 2;
/// SNDRV_CTL_ELEM_TYPE_*.
const TYPE_BOOLEAN: i32 = 1;
const TYPE_INTEGER: i32 = 2;
const NAME_LEN: usize = 44;

#[repr(C)]
#[derive(Clone, Copy)]
struct ElemId {
    numid: u32,
    iface: i32,
    device: u32,
    subdevice: u32,
    name: [u8; NAME_LEN],
    index: u32,
}

#[repr(C)]
struct ElemList {
    offset: u32,
    space: u32,
    used: u32,
    count: u32,
    pids: *mut ElemId,
    reserved: [u8; 50],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Integer {
    min: c_long,
    max: c_long,
    step: c_long,
}

#[repr(C)]
union InfoValue {
    integer: Integer,
    integer64: [i64; 3],
    reserved: [u8; 128],
}

#[repr(C)]
struct ElemInfo {
    id: ElemId,
    kind: i32,
    access: u32,
    count: u32,
    owner: i32,
    value: InfoValue,
    reserved: [u8; 64],
}

#[repr(C)]
union Values {
    integer: [c_long; 128],
    integer64: [i64; 64],
    bytes: [u8; 512],
}

#[repr(C)]
struct ElemValue {
    id: ElemId,
    indirect: u32,
    value: Values,
    reserved: [u8; 128],
}

const ELEM_LIST: Opcode = opcode::read_write::<ElemList>(b'U', 0x10);
const ELEM_INFO: Opcode = opcode::read_write::<ElemInfo>(b'U', 0x11);
const ELEM_READ: Opcode = opcode::read_write::<ElemValue>(b'U', 0x12);
const ELEM_WRITE: Opcode = opcode::read_write::<ElemValue>(b'U', 0x13);

/// A control's range and how many values it has (one a channel).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub min: i64,
    pub max: i64,
    pub count: u32,
}

pub struct Mixer {
    fd: OwnedFd,
}

impl Mixer {
    /// The card whose id is `card` (/sys/class/sound/cardN/id, as `audiocodec`), else the first.
    pub fn open_card(card: &str) -> io::Result<Mixer> {
        let named = std::fs::read_dir("/sys/class/sound")?.flatten().find_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let n = name.strip_prefix("card")?;
            (std::fs::read_to_string(e.path().join("id")).ok()?.trim() == card).then(|| n.to_owned())
        });
        Mixer::open(Path::new(&format!("/dev/snd/controlC{}", named.as_deref().unwrap_or("0"))))
    }

    /// A control device; read only where it cannot be written.
    pub fn open(path: &Path) -> io::Result<Mixer> {
        let flags = OFlags::CLOEXEC;
        let fd = rustix::fs::open(path, OFlags::RDWR | flags, Mode::empty())
            .or_else(|_| rustix::fs::open(path, OFlags::RDONLY | flags, Mode::empty()))?;
        Ok(Mixer { fd })
    }

    /// The names of its mixer's controls.
    pub fn names(&self) -> io::Result<Vec<String>> {
        let mut list = ElemList { offset: 0, space: 0, used: 0, count: 0, pids: std::ptr::null_mut(), reserved: [0; 50] };
        // SAFETY: ELEM_LIST reads and writes a struct snd_ctl_elem_list; with no space it writes no ids.
        unsafe { ioctl(&self.fd, Updater::<ELEM_LIST, ElemList>::new(&mut list)) }?;
        let mut ids = vec![id(""); list.count as usize];
        (list.space, list.pids) = (list.count, ids.as_mut_ptr());
        // SAFETY: as above, with room for `space` ids at `pids`.
        unsafe { ioctl(&self.fd, Updater::<ELEM_LIST, ElemList>::new(&mut list)) }?;
        ids.truncate(list.used as usize);
        Ok(ids.iter().filter(|i| i.iface == IFACE_MIXER).map(|i| name(&i.name)).collect())
    }

    /// A control's range, by its name.
    pub fn range(&self, control: &str) -> io::Result<Range> {
        // SAFETY: plain data, all zeros is a valid value.
        let mut info: ElemInfo = unsafe { std::mem::zeroed() };
        info.id = id(control);
        // SAFETY: ELEM_INFO reads the id and writes the rest of a struct snd_ctl_elem_info.
        unsafe { ioctl(&self.fd, Updater::<ELEM_INFO, ElemInfo>::new(&mut info)) }?;
        match info.kind {
            // SAFETY: an integer control's info holds its integer range.
            TYPE_INTEGER => {
                let i = unsafe { info.value.integer };
                Ok(Range { min: i.min as i64, max: i.max as i64, count: info.count })
            }
            TYPE_BOOLEAN => Ok(Range { min: 0, max: 1, count: info.count }),
            _ => Err(io::Error::new(io::ErrorKind::Unsupported, format!("{control}: not a number or a switch"))),
        }
    }

    /// A control's values, one a channel.
    pub fn get(&self, control: &str) -> io::Result<Vec<i64>> {
        let count = self.range(control)?.count as usize;
        let mut value = value(control);
        // SAFETY: ELEM_READ reads the id and writes the values of a struct snd_ctl_elem_value.
        unsafe { ioctl(&self.fd, Updater::<ELEM_READ, ElemValue>::new(&mut value)) }?;
        // SAFETY: a number's or a switch's values are longs.
        Ok(unsafe { value.value.integer }[..count.min(128)].iter().map(|&v| v as i64).collect())
    }

    /// Sets every channel of a control, kept in its range.
    pub fn set(&self, control: &str, to: i64) -> io::Result<()> {
        let range = self.range(control)?;
        let mut value = value(control);
        let to = to.clamp(range.min, range.max) as c_long;
        // SAFETY: a number's or a switch's values are longs.
        unsafe { value.value.integer[..(range.count as usize).min(128)].fill(to) };
        // SAFETY: ELEM_WRITE reads a struct snd_ctl_elem_value.
        unsafe { ioctl(&self.fd, Updater::<ELEM_WRITE, ElemValue>::new(&mut value)) }
            .map_err(|e| io::Error::new(io::Error::from(e).kind(), format!("{control}: {e}")))
    }

    /// Sets a control at a share of its range, 0–100; reversed, 100 is its least (the TrimUI's
    /// digital volume, whose 0 is the loudest).
    pub fn set_percent(&self, control: &str, percent: u8, reversed: bool) -> io::Result<()> {
        let range = self.range(control)?;
        self.set(control, at_percent(range, percent, reversed))
    }
}

/// The value at a share of a range, rounded.
pub fn at_percent(range: Range, percent: u8, reversed: bool) -> i64 {
    let p = i64::from(percent.min(100));
    let p = if reversed { 100 - p } else { p };
    range.min + ((range.max - range.min) * p + 50) / 100
}

fn id(name: &str) -> ElemId {
    let mut id = ElemId { numid: 0, iface: IFACE_MIXER, device: 0, subdevice: 0, name: [0; NAME_LEN], index: 0 };
    let bytes = name.as_bytes();
    let n = bytes.len().min(NAME_LEN - 1);
    id.name[..n].copy_from_slice(&bytes[..n]);
    id
}

fn value(control: &str) -> ElemValue {
    // SAFETY: plain data, all zeros is a valid value.
    let mut value: ElemValue = unsafe { std::mem::zeroed() };
    value.id = id(control);
    value
}

fn name(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structures_are_the_kernels_size() {
        let long = size_of::<c_long>();
        assert_eq!(size_of::<ElemId>(), 64);
        assert_eq!(size_of::<ElemInfo>(), 272);
        // 128 longs of values: 1024 bytes on a 64-bit kernel.
        assert_eq!(size_of::<ElemValue>(), 64 + 8 + 128 * long + 128);
        assert_eq!(size_of::<ElemList>(), 16 + size_of::<usize>() + 50 + if long == 8 { 6 } else { 2 });
    }

    #[test]
    fn shares_of_a_range() {
        // The TrimUI's digital volume, 0 the loudest (NextUI sets it at 100 − the volume).
        let digital = Range { min: 0, max: 63, count: 1 };
        assert_eq!(at_percent(digital, 100, true), 0);
        assert_eq!(at_percent(digital, 0, true), 63);
        assert_eq!(at_percent(digital, 40, true), 38);
        assert_eq!(at_percent(Range { min: -10, max: 10, count: 2 }, 50, false), 0);
    }

    /// This machine's first card, read only: its controls list and read as numbers in their range.
    /// Nothing is written. Skipped where there is no card.
    #[test]
    fn reads_a_real_cards_controls() {
        let Ok(mixer) = Mixer::open(Path::new("/dev/snd/controlC0")) else { return };
        let names = mixer.names().expect("the controls' names");
        let mut read = 0;
        for n in &names {
            if let (Ok(range), Ok(values)) = (mixer.range(n), mixer.get(n)) {
                assert_eq!(values.len(), range.count as usize, "{n}");
                assert!(values.iter().all(|v| (range.min..=range.max).contains(v)), "{n}: {values:?} out of {range:?}");
                read += 1;
            }
        }
        assert!(names.is_empty() || read > 0, "no control of {names:?} read");
    }
}
