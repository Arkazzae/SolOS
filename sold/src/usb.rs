//! sold usb disk: the games' partition (/games, exFAT) on a computer as a
//! disk over the USB cable, while the frontend shows the steps (Dodaj gry ›
//! Kablem USB). The partition is unmounted first, so the console never
//! writes it while the computer does, then given to the USB gadget as a
//! removable disk: added to the development link's gadget beside its
//! network card, or as a gadget of its own. It prints, a line each:
//!
//!   ready       the disk is offered on the port
//!   attached    a computer took it (the gadget is configured)
//!   ejected     the computer ejected it
//!   unplugged   the cable went, or the computer cut the port (a desktop's
//!               "safely remove" powers the port off rather than ejecting)
//!   unclean     the computer left the volume dirty: it was not unmounted,
//!               the cable pulled mid-copy
//!   back        the partition checked (fsck.exfat) and mounted again
//!
//! and exits after back. Its input closed (the frontend left the screen)
//! ends it the same way. Not without a USB device controller: a port set as
//! a host port (release builds, for wired pads) has none.

use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

type Res<T> = Result<T, Box<dyn Error>>;

const GAMES: &str = "/games";
const GADGETS: &str = "/sys/kernel/config/usb_gadget";
/// The development link's gadget (S40usbgadget), when the build has one.
const DEV_GADGET: &str = "sol";
const FUNCTION: &str = "mass_storage.usb0";

pub fn disk() -> Res<()> {
    let udc = fs::read_dir("/sys/class/udc")?
        .flatten()
        .next()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .ok_or("no USB device controller: the port is a host port")?;
    let device = mounted(GAMES).ok_or("the games' partition is not mounted")?;
    let gadget = prepare()?;
    run("sync", &[])?;
    run("umount", &[GAMES]).map_err(|e| format!("the games' partition is busy: {e}"))?;
    if let Err(error) = gadget.offer(&udc, &device) {
        gadget.take_back(&udc).map_err(|cleanup| format!("{error}; USB cleanup failed, {GAMES} remains unmounted: {cleanup}"))?;
        remount(&device)?;
        return Err(error);
    }
    let mut out = std::io::stdout();
    say(&mut out, "ready");
    // The frontend closes the input to take the disk back.
    let closed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed);
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        flag.store(true, Ordering::Relaxed);
    });
    let udc_state = Path::new("/sys/class/udc").join(&udc).join("state");
    let file = gadget.path.join("functions").join(FUNCTION).join("lun.0/file");
    let mut attached = false;
    while !closed.load(Ordering::Relaxed) {
        // A computer that suspends the port still has the disk.
        let state = fs::read_to_string(&udc_state).unwrap_or_default();
        if state.trim() == "configured" && !attached {
            attached = true;
            say(&mut out, "attached");
        }
        if attached && fs::read_to_string(&file).is_ok_and(|f| f.trim().is_empty()) {
            say(&mut out, "ejected");
            break;
        }
        if attached && state.trim() == "not attached" {
            say(&mut out, "unplugged");
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    gadget.take_back(&udc)?;
    let unclean = dirty(&device);
    finish(&mut out, unclean, || remount(&device))
}

/// A status line for the frontend. It may be gone (its end of the pipe closed while the card was
/// shared), and that must not stop the cleanup: a failed write is ignored.
fn say(out: &mut impl Write, line: &str) {
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// The end of the command: the games' partition mounted again first, and only then is anything
/// reported.
fn finish(out: &mut impl Write, unclean: bool, remount: impl FnOnce() -> Res<()>) -> Res<()> {
    remount()?;
    if unclean {
        say(out, "unclean");
    }
    say(out, "back");
    Ok(())
}

/// The gadget the disk is in: the development link's, which keeps its
/// network card, or one made for it.
struct Gadget {
    path: PathBuf,
    own: bool,
}

/// Prepare the gadget before taking the games offline; no backing partition is attached yet.
fn prepare() -> Res<Gadget> {
    load("usb_f_mass_storage");
    configfs()?;
    let dev = Path::new(GADGETS).join(DEV_GADGET);
    if dev.is_dir() { Ok(Gadget { path: dev, own: false }) } else { make_gadget() }
}

/// A gadget of its own, for a build with no development link.
fn make_gadget() -> Res<Gadget> {
    load("libcomposite");
    let path = Path::new(GADGETS).join("sold");
    fs::create_dir_all(path.join("strings/0x409"))?;
    fs::create_dir_all(path.join("configs/c.1/strings/0x409"))?;
    fs::write(path.join("idVendor"), "0x1d6b")?;
    fs::write(path.join("idProduct"), "0x0104")?;
    fs::write(path.join("strings/0x409/manufacturer"), "Sol OS")?;
    fs::write(path.join("strings/0x409/product"), "Sol")?;
    fs::write(path.join("configs/c.1/strings/0x409/configuration"), "Gry")?;
    Ok(Gadget { path, own: true })
}

/// A module loaded, unless the kernel has it built in: the TrimUI's stock one has libcomposite
/// and the mass storage function so, with no module to load, and configfs says so should the
/// function be missing (its directory not made).
fn load(module: &str) {
    let _ = Command::new("modprobe").arg(module).stderr(Stdio::null()).status();
}

/// configfs mounted, where the gadgets are made: S40usbgadget mounts it for the Pis' development
/// link, which the TrimUI's stock kernel cannot make (no USB network function), so there nothing
/// has.
fn configfs() -> Res<()> {
    let at = Path::new(GADGETS).parent().unwrap_or(Path::new(GADGETS));
    if fs::read_to_string("/proc/mounts")?.lines().any(|l| l.split(' ').nth(1) == Some(&*at.to_string_lossy())) {
        return Ok(());
    }
    run("mount", &["-t", "configfs", "none", &at.to_string_lossy()])
}

impl Gadget {
    /// Off the port while its functions change. An already unbound controller needs no write:
    /// the TrimUI's kernel returns ENODEV when asked to disconnect it again.
    fn disconnect(&self) -> Res<()> {
        let file = self.path.join("UDC");
        if !fs::read_to_string(&file)?.trim().is_empty() {
            fs::write(file, "\n")?;
        }
        Ok(())
    }

    /// Offers the partition on the port, as a removable disk.
    fn offer(&self, udc: &str, device: &str) -> Res<()> {
        self.disconnect()?;
        let function = self.path.join("functions").join(FUNCTION);
        fs::create_dir_all(&function)?;
        fs::write(function.join("lun.0/removable"), "1")?;
        fs::write(function.join("lun.0/file"), device)?;
        let link = self.path.join("configs/c.1").join(FUNCTION);
        if fs::symlink_metadata(&link).is_err() {
            std::os::unix::fs::symlink(&function, &link)?;
        }
        fs::write(self.path.join("UDC"), udc)?;
        Ok(())
    }

    /// The disk off the port; the development link back as it was.
    fn take_back(&self, udc: &str) -> Res<()> {
        let path = &self.path;
        self.disconnect()?;
        for (file, directory) in [(path.join("configs/c.1").join(FUNCTION), false), (path.join("functions").join(FUNCTION), true)] {
            let result = if directory { fs::remove_dir(file) } else { fs::remove_file(file) };
            if let Err(error) = result {
                if error.kind() != std::io::ErrorKind::NotFound { return Err(error.into()); }
            }
        }
        if self.own {
            for dir in [path.join("configs/c.1/strings/0x409"), path.join("configs/c.1"), path.join("strings/0x409"), path.clone()] {
                fs::remove_dir(dir)?;
            }
        } else {
            fs::write(path.join("UDC"), udc)?;
        }
        Ok(())
    }
}

/// The partition checked and mounted where it was: a computer may have left
/// it unclean, the cable pulled mid-write.
fn remount(device: &str) -> Res<()> {
    let _ = Command::new("fsck.exfat").args(["-y", device]).stdout(Stdio::null()).status();
    run("mount", &["-t", "exfat", "-o", "noatime", device, GAMES])
}

/// Whether the exFAT volume is marked dirty: a computer that had it mounted
/// and did not unmount it.
fn dirty(device: &str) -> bool {
    let mut sector = [0; 108];
    fs::File::open(device).and_then(|mut f| f.read_exact(&mut sector)).is_ok() && volume_dirty(&sector)
}

/// The boot sector's VolumeDirty, bit 1 of VolumeFlags at byte 106.
fn volume_dirty(sector: &[u8; 108]) -> bool {
    &sector[3..11] == b"EXFAT   " && u16::from_le_bytes([sector[106], sector[107]]) & 2 != 0
}

/// The device mounted at a directory, from /proc/mounts.
pub(crate) fn mounted(dir: &str) -> Option<String> {
    let mounts = fs::read_to_string("/proc/mounts").ok()?;
    mounts.lines().find_map(|l| {
        let mut f = l.split_whitespace();
        let (device, at) = (f.next()?, f.next()?);
        (at == dir).then(|| device.to_owned())
    })
}

fn run(program: &str, args: &[&str]) -> Res<()> {
    let out = Command::new(program).args(args).output().map_err(|e| format!("{program}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim()).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dirty_volume() {
        let mut sector = [0; 108];
        sector[3..11].copy_from_slice(b"EXFAT   ");
        assert!(!volume_dirty(&sector));
        sector[106] = 0b010;
        assert!(volume_dirty(&sector));
        // Media failure alone is not dirty.
        sector[106] = 0b100;
        assert!(!volume_dirty(&sector));
        sector[3..11].copy_from_slice(b"NTFS    ");
        sector[106] = 0b010;
        assert!(!volume_dirty(&sector));
    }

    /// A frontend that died: every write to its end of the pipe fails.
    struct Gone;

    impl Write for Gone {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    /// What the frontend hears, and whether the games were mounted again by the first thing it heard.
    struct Heard<'a> {
        text: Vec<u8>,
        mounted: &'a std::cell::Cell<bool>,
        mounted_at_first: Option<bool>,
    }

    impl Write for Heard<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.mounted_at_first.get_or_insert(self.mounted.get());
            self.text.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_games_come_back_before_anything_is_said_even_to_a_frontend_that_is_gone() {
        let mounted = std::cell::Cell::new(false);
        let mut heard = Heard { text: Vec::new(), mounted: &mounted, mounted_at_first: None };
        finish(&mut heard, true, || Ok(mounted.set(true))).unwrap();
        assert_eq!((heard.text.as_slice(), heard.mounted_at_first), (&b"unclean\nback\n"[..], Some(true)));
        let mut heard = Heard { text: Vec::new(), mounted: &mounted, mounted_at_first: None };
        finish(&mut heard, false, || Ok(())).unwrap();
        assert_eq!(heard.text, b"back\n");
        // The pipe closed: the remount still happens and the command ends well.
        mounted.set(false);
        finish(&mut Gone, true, || Ok(mounted.set(true))).unwrap();
        assert!(mounted.get(), "a closed pipe stopped the remount");
        // A remount that fails is an error, and "back" is not said.
        let mut heard = Heard { text: Vec::new(), mounted: &mounted, mounted_at_first: None };
        assert!(finish(&mut heard, true, || Err("busy".into())).is_err());
        assert!(heard.text.is_empty());
    }

    #[test]
    fn failed_release_does_not_rebind_the_exported_disk() {
        let root = crate::data::scratch("usb-release");
        let path = root.join("gadget");
        fs::create_dir_all(path.join("configs/c.1").join(FUNCTION)).unwrap();
        fs::create_dir_all(path.join("functions").join(FUNCTION)).unwrap();
        let gadget = Gadget { path: path.clone(), own: false };
        fs::create_dir(path.join("UDC")).unwrap();
        assert!(gadget.take_back("controller").is_err(), "failed controller disconnect was ignored");
        assert!(path.join("configs/c.1").join(FUNCTION).exists(), "cleanup continued while the controller remained bound");
        fs::remove_dir(path.join("UDC")).unwrap();
        fs::write(path.join("UDC"), "controller").unwrap();
        // A link that cannot be removed stands for a failed configfs detach. Rebinding the
        // controller now would expose the same partition just before the caller mounts it.
        assert!(gadget.take_back("controller").is_err(), "cleanup failure was reported as safe to remount");
        assert_eq!(fs::read_to_string(path.join("UDC")).unwrap().trim(), "", "the disk was re-exported");
        assert!(path.join("functions").join(FUNCTION).exists(), "cleanup continued after the unlink failed");
        // Once the failure clears, retry from the already disconnected state and restore the
        // development network only after the mass-storage function has gone.
        let link = path.join("configs/c.1").join(FUNCTION);
        fs::remove_dir(&link).unwrap();
        std::os::unix::fs::symlink(path.join("functions").join(FUNCTION), &link).unwrap();
        gadget.take_back("controller").unwrap();
        assert!(!path.join("functions").join(FUNCTION).exists());
        assert!(fs::symlink_metadata(link).is_err());
        assert_eq!(fs::read_to_string(path.join("UDC")).unwrap(), "controller");
        fs::remove_dir_all(root).unwrap();
    }
}
