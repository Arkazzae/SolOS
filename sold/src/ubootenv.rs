//! U-Boot's environment, as the TrimUI Smart Pro's stock U-Boot keeps it (docs/ui.md): two copies, the
//! partitions env and env-redund, each in the redundant form: a CRC-32 of the data, a flag byte, then
//! key=value strings, NUL apart, ending in two NULs and padded with zeros to 128 KiB. U-Boot takes the
//! copy whose CRC holds, the one with the newer flag (a counter) when both do. sold reads it to tell
//! which system slot starts, and writes it to start the other one (update.rs). The board's image makes
//! the first one with external/board/tsp/tsp-image.py, in the same form.

use std::fs;
use std::io::Write;
use std::path::Path;

/// Each copy's size (the stock env.img's).
pub const SIZE: usize = 0x20000;

#[derive(Clone, Debug, PartialEq)]
pub struct Env {
    pub flag: u8,
    pub vars: Vec<(String, String)>,
}

impl Env {
    /// One copy, if its CRC holds.
    pub fn parse(bytes: &[u8]) -> Option<Env> {
        if bytes.len() < 7 {
            return None;
        }
        let crc = u32::from_le_bytes(bytes[..4].try_into().ok()?);
        let data = &bytes[5..];
        if crc32(data) != crc {
            return None;
        }
        let end = data.windows(2).position(|w| w == [0, 0]).unwrap_or(data.len());
        let vars = data[..end]
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .filter_map(|s| {
                let text = String::from_utf8_lossy(s);
                let (k, v) = text.split_once('=')?;
                Some((k.to_owned(), v.to_owned()))
            })
            .collect();
        Some(Env { flag: bytes[4], vars })
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// Sets a variable, in its place if it is there, else at the end.
    pub fn set(&mut self, key: &str, value: &str) {
        match self.vars.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = value.to_owned(),
            None => self.vars.push((key.to_owned(), value.to_owned())),
        }
    }

    /// The copy's bytes, SIZE long.
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let mut data = Vec::with_capacity(SIZE - 5);
        for (k, v) in &self.vars {
            data.extend_from_slice(k.as_bytes());
            data.push(b'=');
            data.extend_from_slice(v.as_bytes());
            data.push(0);
        }
        data.push(0);
        if data.len() > SIZE - 5 {
            return Err(format!("U-Boot's environment is too large ({} B)", data.len()));
        }
        data.resize(SIZE - 5, 0);
        let mut out = Vec::with_capacity(SIZE);
        out.extend_from_slice(&crc32(&data).to_le_bytes());
        out.push(self.flag);
        out.extend_from_slice(&data);
        Ok(out)
    }
}

/// The copy U-Boot takes of the two: the one whose CRC holds; of two, the newer flag (counting on
/// from 255 to 0), the first when they are the same. U-Boot's env_import_redund.
pub fn current(first: Option<Env>, second: Option<Env>) -> Option<Env> {
    if second_is_current(first.as_ref(), second.as_ref()) { second } else { first }
}

fn second_is_current(first: Option<&Env>, second: Option<&Env>) -> bool {
    match (first, second) {
        (Some(a), Some(b)) => (a.flag == 0xff && b.flag == 0) || (b.flag > a.flag && !(b.flag == 0xff && a.flag == 0)),
        (None, Some(_)) => true,
        _ => false,
    }
}

fn read_copy(path: &Path) -> Option<Env> {
    fs::read(path).ok().and_then(|bytes| Env::parse(&bytes[..bytes.len().min(SIZE)]))
}

/// The environment the board starts with, from its two partitions.
pub fn read(first: &Path, second: &Path) -> Option<Env> {
    current(read_copy(first), read_copy(second))
}

/// Writes an environment to both copies, its flag the next. Replace the older or invalid copy
/// first, so that a power cut leaves the current one whole until its replacement is synced.
pub fn write(first: &Path, second: &Path, env: &Env) -> Result<(), Box<dyn std::error::Error>> {
    let mut next = env.clone();
    next.flag = env.flag.wrapping_add(1);
    let bytes = next.to_bytes()?;
    let order = if second_is_current(read_copy(first).as_ref(), read_copy(second).as_ref()) {
        [first, second]
    } else {
        [second, first]
    };
    for path in order {
        let mut out = fs::OpenOptions::new().write(true).open(path)?;
        out.write_all(&bytes)?;
        out.sync_all()?;
    }
    Ok(())
}

/// CRC-32 (IEEE 802.3, reflected), as zlib and U-Boot compute it.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(flag: u8) -> Env {
        let vars = [("bootdelay", "0"), ("boot_partition", "boot"), ("mmc_root", "/dev/mmcblk0p5")];
        Env { flag, vars: vars.iter().map(|&(k, v)| (k.into(), v.into())).collect() }
    }

    #[test]
    fn the_crc_is_zlibs() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(&[]), 0);
    }

    /// The same bytes as tsp-image.py writes for these lines: its CRC over the zero-padded data,
    /// computed with Python's zlib.crc32 (2026-11-02).
    #[test]
    fn a_copy_is_tsp_image_pys_form() {
        let bytes = env(1).to_bytes().unwrap();
        assert_eq!(bytes.len(), SIZE);
        assert_eq!(&bytes[..5], &[0xe8, 0x7a, 0xbd, 0x06, 1]);
        assert_eq!(&bytes[5..23], b"bootdelay=0\0boot_p");
        assert_eq!(Env::parse(&bytes), Some(env(1)));
        let mut broken = bytes.clone();
        broken[100] ^= 1;
        assert_eq!(Env::parse(&broken), None, "a copy whose CRC fails is not one");
    }

    #[test]
    fn u_boot_takes_the_newer_whole_copy() {
        assert_eq!(current(Some(env(4)), Some(env(5))).unwrap().flag, 5);
        assert_eq!(current(Some(env(5)), Some(env(4))).unwrap().flag, 5);
        assert_eq!(current(Some(env(255)), Some(env(0))).unwrap().flag, 0, "the counter goes on past 255");
        assert_eq!(current(Some(env(0)), Some(env(255))).unwrap().flag, 0);
        assert_eq!(current(Some(env(7)), Some(env(7))).unwrap(), env(7));
        assert_eq!(current(None, Some(env(3))).unwrap().flag, 3);
        assert_eq!(current(None, None), None);
    }

    #[test]
    fn writing_switches_both_copies() {
        let dir = std::env::temp_dir().join(format!("sold-ubootenv-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("env"), dir.join("env-redund"));
        fs::write(&a, env(1).to_bytes().unwrap()).unwrap();
        fs::write(&b, env(1).to_bytes().unwrap()).unwrap();
        let mut now = read(&a, &b).unwrap();
        now.set("boot_partition", "boot-b");
        now.set("sol_slot", "b");
        write(&a, &b, &now).unwrap();
        let after = read(&a, &b).unwrap();
        assert_eq!((after.flag, after.get("boot_partition"), after.get("sol_slot")), (2, Some("boot-b"), Some("b")));
        assert_eq!(after.get("bootdelay"), Some("0"), "the rest kept, in its order");
        // A power cut after the second copy: U-Boot takes it, the newer.
        fs::write(&a, env(1).to_bytes().unwrap()).unwrap();
        assert_eq!(read(&a, &b).unwrap().get("boot_partition"), Some("boot-b"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writing_keeps_the_only_valid_copy_until_its_replacement_is_whole() {
        let dir = std::env::temp_dir().join(format!("sold-ubootenv-recovery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (first, second) = (dir.join("env"), dir.join("env-redund"));
        // An unreadable first copy stands for a previous interrupted write. Its replacement
        // cannot be written either; the only valid second copy must not be touched first.
        fs::create_dir(&first).unwrap();
        let old = env(5).to_bytes().unwrap();
        fs::write(&second, &old).unwrap();
        let mut next = read(&first, &second).unwrap();
        next.set("boot_partition", "boot-b");
        assert!(write(&first, &second, &next).is_err());
        assert!(fs::read(&second).unwrap() == old, "the sole valid copy was overwritten before another was made");
        fs::remove_dir_all(dir).unwrap();
    }
}
