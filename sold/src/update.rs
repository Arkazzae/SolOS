//! A system update from a file (make update writes it; the web panel takes
//! it): the build goes into the system slot that is not running, as the
//! development deploy puts it (external/board/common/deploy.sh), and the Pi
//! then starts it once on trial (sol-reboot "0 tryboot"). S90slot commits the
//! slot once the frontend has drawn its first frame and is still the same
//! process two seconds later; the watchdog brings back the old one if it
//! does not get there.
//!
//! The file is a tar, read as it comes so the root filesystem never waits
//! in memory or on the card:
//!
//!   board            the board it is for (/etc/sol-board), first
//!   version          its version, as Settings show it (/etc/sol-version)
//!   slot.txt         the firmware's config, @SLOT@ for the slot
//!   cmdline.txt.in   the kernel's command line, @ROOT@ for the slot's root
//!   boot/...         the boot partition's files; boot/a/ the slot's own
//!   rootfs.squashfs  the root filesystem, last, written straight to the slot
//!
//! The TrimUI Smart Pro (BOARD tsp, docs/ui.md) starts its slots through
//! U-Boot's environment instead: slots p5 and p6, a boot image for each (boot
//! and boot-b, made with the card), the environment in p3 and p4. Its update
//! is board, version and rootfs.squashfs; once the slot is written, the
//! environment points boot_partition and the root at it (ubootenv.rs), keeps
//! the running slot as the good one (sol_good_part, sol_good_root) and marks
//! a trial (sol_trial=1), and a plain reboot starts it. The environment's
//! sol_try (external/board/tsp/env.txt) turns the mark to 2 as it starts the
//! new slot and goes back to the good one if it finds 2: a slot that hangs is
//! reset by the watchdog into the old one. A slot that starts is committed by
//! S90slot (sold slot commit) as it starts, with no wait for the frontend, and
//! that clears the mark.
//!
//! SOL_DISK (/dev/mmcblk0, partitions p1 to p6), SOL_BOOT (a directory used
//! as the mounted boot partition) and SOL_CMDLINE move them, for tests on a
//! PC.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

type Res<T> = Result<T, Box<dyn Error>>;

/// Whether a board starts its slots through U-Boot's environment rather than the Pis' tryboot.
fn uboot(board: &str) -> bool {
    board == "tsp"
}

/// The kernel's command line (SOL_CMDLINE for tests on a PC).
fn cmdline() -> Res<String> {
    Ok(match std::env::var_os("SOL_CMDLINE") {
        Some(text) => text.to_string_lossy().into_owned(),
        None => fs::read_to_string("/proc/cmdline")?,
    })
}

/// The root the kernel mounted: the last root= on its command line, a later one overriding an
/// earlier. The TrimUI's U-Boot puts its own arguments before the boot image's, and its root= can
/// name the other slot (its mmc_root, which it makes from root_partition at each start: seen on
/// the unit, 2026-11-03), so a root= merely being there says nothing.
fn running_root(cmdline: &str) -> Option<&str> {
    cmdline.split_whitespace().filter_map(|w| w.strip_prefix("root=")).last()
}

/// The other slot than the running one: its letter and its root partition (the Pis' p2 and p3,
/// U-Boot's p5 and p6).
fn slots(uboot: bool) -> Res<(char, u32)> {
    let cmdline = cmdline()?;
    let disk = disk();
    let (a, b) = if uboot { (5, 6) } else { (2, 3) };
    let running = running_root(&cmdline);
    if running == Some(format!("{disk}p{a}").as_str()) {
        Ok(('b', b))
    } else if running == Some(format!("{disk}p{b}").as_str()) {
        Ok(('a', a))
    } else {
        Err("cannot tell which system slot is running".into())
    }
}

/// A slot on U-Boot's card: its boot image's partition, its root and the root's partition name
/// (root_partition, from which the stock U-Boot makes mmc_root).
fn uboot_slot(slot: char) -> (&'static str, String, &'static str) {
    let disk = disk();
    if slot == 'a' { ("boot", format!("{disk}p5"), "rootfs-a") } else { ("boot-b", format!("{disk}p6"), "rootfs-b") }
}

/// Names a slot as U-Boot's current one: its boot image, its root and its root's partition.
fn point_uboot(env: &mut crate::ubootenv::Env, slot: char) {
    let (boot, root, rootpart) = uboot_slot(slot);
    env.set("boot_partition", boot);
    env.set("mmc_root", &root);
    env.set("nand_root", &root);
    env.set("root_partition", rootpart);
}

/// Points U-Boot's environment at a slot, on trial: its boot image and its root.
fn switch_uboot(slot: char) -> Res<()> {
    let disk = disk();
    let (first, second) = (PathBuf::from(format!("{disk}p3")), PathBuf::from(format!("{disk}p4")));
    let mut env = crate::ubootenv::read(&first, &second).ok_or("U-Boot's environment cannot be read")?;
    if env.get("bootcmd").is_none() {
        return Err("U-Boot's environment has no bootcmd: not touching it".into());
    }
    // The slot running now (the other, as slots() chose this one) is the one to go back to,
    // should the new one not start; env.txt's sol_try_2 goes back to it.
    let (good_part, good_root, good_rootpart) = uboot_slot(if slot == 'a' { 'b' } else { 'a' });
    env.set("sol_good_part", good_part);
    env.set("sol_good_root", &good_root);
    env.set("sol_good_rootpart", good_rootpart);
    point_uboot(&mut env, slot);
    env.set("sol_trial", "1");
    crate::ubootenv::write(&first, &second, &env)
}

/// sold slot commit: the slot running has started, so a trial of it ends (S90slot, on a board
/// started by U-Boot): its mark is cleared and it is the good slot from now on. A trial U-Boot
/// gave up on (the old slot running again) is cleared too. Nothing is written when there is no
/// trial; on a board with tryboot (the Pis' S90slot commits itself) it does nothing.
pub fn commit() -> Res<()> {
    if !uboot(&running_board()) && std::env::var_os("SOL_DISK").is_none() {
        return Ok(());
    }
    let _held = lock_update()?;
    let disk = disk();
    let (first, second) = (PathBuf::from(format!("{disk}p3")), PathBuf::from(format!("{disk}p4")));
    let mut env = crate::ubootenv::read(&first, &second).ok_or("U-Boot's environment cannot be read")?;
    if env.get("sol_trial").is_none_or(str::is_empty) {
        return Ok(());
    }
    let cmdline = cmdline()?;
    let running = running_root(&cmdline).unwrap_or("");
    // The slot on trial is the boot image U-Boot was told to start (boot_partition, which U-Boot
    // leaves as it is; its mmc_root it makes again from root_partition).
    let slot = if env.get("boot_partition") == Some("boot-b") { 'b' } else { 'a' };
    let (part, root, rootpart) = uboot_slot(slot);
    if running == root {
        env.set("sol_good_part", part);
        env.set("sol_good_root", &root);
        env.set("sol_good_rootpart", rootpart);
        point_uboot(&mut env, slot);
        println!("committed {root}");
    } else {
        // The slot that did start is the one to stay on: U-Boot still names the failed one, and
        // with the mark gone nothing would bring it back from there.
        let Some(back) = ['a', 'b'].into_iter().find(|&s| uboot_slot(s).1 == running) else {
            return Err(format!("cannot tell which system slot is running ({running:?}): leaving U-Boot's environment as it is").into());
        };
        point_uboot(&mut env, back);
        println!("the trial of {root} did not start; back on the good slot, {running}");
    }
    env.vars.retain(|(k, _)| k != "sol_trial");
    crate::ubootenv::write(&first, &second, &env)
}

fn disk() -> String {
    std::env::var("SOL_DISK").unwrap_or_else(|_| "/dev/mmcblk0".into())
}

/// The board running: BOARD= in /etc/sol-board (the boot scripts' settings
/// of the board), else the board's model as its device tree names it.
pub fn running_board() -> String {
    let text = fs::read_to_string("/etc/sol-board").unwrap_or_default();
    if let Some(board) = text.lines().find_map(|l| l.strip_prefix("BOARD=")) {
        return board.trim().to_owned();
    }
    let model = fs::read_to_string("/proc/device-tree/model").unwrap_or_default();
    if model.contains("Zero 2") {
        "zero2w".into()
    } else if model.contains("Raspberry Pi 5") {
        "rpi5".into()
    } else {
        model.trim_end_matches('\0').to_owned()
    }
}

/// The bytes a partition holds.
fn room(part: u32) -> u64 {
    let disk = disk();
    let name = Path::new(&disk).file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let sectors = fs::read_to_string(format!("/sys/class/block/{name}p{part}/size")).ok().and_then(|s| s.trim().parse::<u64>().ok());
    // A file standing in for the partition, in tests: as large as it is.
    sectors.map(|s| s * 512).or_else(|| fs::metadata(format!("{disk}p{part}")).ok().map(|m| m.len())).unwrap_or(0)
}

/// One writer per card, including separate sold processes. The open file retains the lock.
fn lock_update() -> Res<fs::File> {
    let path = match std::env::var_os("SOL_DISK") {
        Some(disk) => {
            let mut path = disk;
            path.push(".update.lock");
            PathBuf::from(path)
        }
        None => PathBuf::from("/run/sol-update.lock"),
    };
    let file = fs::OpenOptions::new().create(true).append(true).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err("a system update is already in progress".into()),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// A completed update. Keep it until reboot so another upload cannot begin while reboot waits.
#[derive(Debug)]
pub struct AppliedUpdate {
    pub version: String,
    _held: fs::File,
}

/// Reads the update and writes it into the other slot. The caller retains the result until it
/// reboots into it. `progress` hears the root filesystem's bytes written as they go.
pub fn apply(file: impl Read, progress: impl FnMut(u64)) -> Res<AppliedUpdate> {
    let held = lock_update()?;
    let version = apply_archive(file, progress)?;
    Ok(AppliedUpdate { version, _held: held })
}

fn apply_archive(file: impl Read, mut progress: impl FnMut(u64)) -> Res<String> {
    // The slot to write, once the board says how it starts its slots.
    let mut target: Option<(char, u32)> = None;
    let mut archive = tar::Archive::new(file);
    let (mut board, mut version, mut slot_txt, mut cmdline) = (None, String::new(), None, None);
    let mut boot: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
    let mut rootfs = false;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let name = path.to_string_lossy().trim_start_matches("./").to_owned();
        if !entry.header().entry_type().is_file() {
            continue;
        }
        if board.is_none() && name != "board" {
            return Err("not a Sol OS update: it does not start with its board".into());
        }
        let small = |entry: &mut tar::Entry<_>| -> Res<String> {
            let mut text = String::new();
            entry.take(64 << 10).read_to_string(&mut text)?;
            Ok(text)
        };
        match name.as_str() {
            "board" => {
                let wanted = small(&mut entry)?.trim().to_owned();
                let ours = running_board();
                if std::env::var_os("SOL_DISK").is_none() && wanted != ours {
                    return Err(format!("this update is for {wanted}, the console is {ours}").into());
                }
                target = Some(slots(uboot(&wanted))?);
                board = Some(wanted);
            }
            "version" => version = small(&mut entry)?.trim().to_owned(),
            "slot.txt" => slot_txt = Some(small(&mut entry)?),
            "cmdline.txt.in" => cmdline = Some(small(&mut entry)?),
            "rootfs.squashfs" => {
                let Some((_, part)) = target else { return Err("not a Sol OS update: no board".into()) };
                let size = entry.header().size()?;
                if size > room(part) {
                    return Err(format!("the system ({size} B) does not fit its slot ({} B)", room(part)).into());
                }
                let mut magic = [0u8; 4];
                entry.read_exact(&mut magic)?;
                if &magic != b"hsqs" {
                    return Err("the root filesystem is not squashfs".into());
                }
                let mut out = fs::OpenOptions::new().write(true).open(format!("{}p{part}", disk()))?;
                out.write_all(&magic)?;
                let (mut buf, mut done) = (vec![0u8; 1 << 20], 4u64);
                loop {
                    let n = entry.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&buf[..n])?;
                    done += n as u64;
                    progress(done * 100 / size.max(1));
                }
                out.sync_all()?;
                rootfs = true;
            }
            _ => {
                if let Some(rest) = name.strip_prefix("boot/") {
                    // Only the packer's shared top-level files and a/'s slot files belong here.
                    // A leading slash after boot/ makes Path::join absolute; another slot's
                    // directory could overwrite the running system instead of the trial one.
                    if rest.split('/').any(|p| matches!(p, "" | "." | ".."))
                        || matches!(rest, "a" | "b")
                        || (rest.contains('/') && !rest.starts_with("a/"))
                    {
                        return Err(format!("invalid boot path in the update: {name:?}").into());
                    }
                    let mut bytes = Vec::new();
                    entry.take(64 << 20).read_to_end(&mut bytes)?;
                    boot.insert(PathBuf::from(rest), bytes);
                }
            }
        }
    }
    let Some((slot, part)) = target else { return Err("not a Sol OS update: no board".into()) };
    if board.as_deref().is_some_and(uboot) {
        if !rootfs {
            return Err("the update is not whole: the root filesystem is missing".into());
        }
        switch_uboot(slot)?;
        return Ok(version);
    }
    let (Some(slot_txt), Some(cmdline), true) = (slot_txt, cmdline, rootfs) else {
        return Err("the update is not whole: slot.txt, cmdline.txt.in or the root filesystem is missing".into());
    };
    write_boot(slot, part, &slot_txt, &cmdline, &boot)?;
    Ok(version)
}

/// The slot's files on the boot partition, its kernel's command line and
/// the trial config (tryboot.txt); the firmware's files beside them, but
/// config.txt, which stays the running slot's until the new one commits,
/// and the overclock the console keeps (oc.txt, sol-oc) when it has one.
fn write_boot(slot: char, part: u32, slot_txt: &str, cmdline: &str, boot: &BTreeMap<PathBuf, Vec<u8>>) -> Res<()> {
    let (dir, mounted) = match std::env::var_os("SOL_BOOT") {
        Some(dir) => (PathBuf::from(dir), false),
        None => {
            let ok = Command::new("mount").args(["-t", "vfat", "-o", "quiet", &format!("{}p1", disk()), "/boot"]).status()?;
            if !ok.success() {
                return Err("cannot mount the boot partition".into());
            }
            (PathBuf::from("/boot"), true)
        }
    };
    let written = (|| -> Res<()> {
        let own = dir.join(slot.to_string());
        if own.exists() {
            fs::remove_dir_all(&own)?;
        }
        for (path, bytes) in boot {
            // The slot's own files come as a/; the firmware's at the top, shared by both slots.
            let (to, shared) = match path.strip_prefix("a") {
                Ok(rest) => (own.join(rest), false),
                Err(_) if matches!(path.to_str(), Some("config.txt" | "tryboot.txt")) => continue,
                Err(_) if path.to_str() == Some("oc.txt") && dir.join(path).exists() => continue,
                Err(_) => (dir.join(path), true),
            };
            fs::create_dir_all(to.parent().unwrap_or(&dir))?;
            if shared { replace_whole(&to, bytes)? } else { fs::write(&to, bytes)? }
        }
        fs::create_dir_all(&own)?;
        fs::write(own.join("cmdline.txt"), cmdline.replace("@ROOT@", &format!("{}p{part}", disk())))?;
        replace_whole(&dir.join("tryboot.txt"), slot_txt.replace("@SLOT@", &slot.to_string()).as_bytes())?;
        Ok(())
    })();
    // SAFETY: sync takes no arguments.
    unsafe { libc::sync() };
    if mounted {
        let _ = Command::new("umount").arg("/boot").status();
    }
    written
}

/// A file of the boot partition that both slots start from, written whole or not at all. These
/// files have no second copy and almost never change between builds, so bytes already there are
/// left alone; others go to a file of their own, are synced, and take the old one's place in one
/// rename (as S90slot does config.txt). A power cut then leaves the old file or the new, never a
/// truncated one that neither slot can start from.
fn replace_whole(to: &Path, bytes: &[u8]) -> Res<()> {
    if fs::read(to).is_ok_and(|have| have == bytes) {
        return Ok(());
    }
    let mut name = to.file_name().ok_or("a boot file has no name")?.to_owned();
    name.push(".new");
    let new = to.with_file_name(name);
    let mut file = fs::File::create(&new)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&new, to)?;
    Ok(())
}

/// What starts the slot just written, for sold update's message.
pub fn how_it_starts() -> &'static str {
    if on_trial() { "sol-reboot \"0 tryboot\" starts it on trial" } else { "reboot starts it" }
}

/// Whether the slot just written starts on trial, falling back to the running one if it does not
/// come up (the Pis' tryboot); U-Boot's environment starts it for good (docs/ui.md). For what the
/// WebUI promises.
pub fn on_trial() -> bool {
    !uboot(&running_board())
}

/// Starts the new slot: the card's partitions read-only first, as the
/// development deploy does, then the Pis' firmware's tryboot (on trial), or
/// on a board whose U-Boot already points at it, a plain reboot.
pub fn reboot() {
    for dir in ["/games", "/data"] {
        let _ = Command::new("mount").args(["-o", "remount,ro", dir]).status();
    }
    if uboot(&running_board()) {
        let _ = Command::new("reboot").status();
    } else {
        let _ = Command::new("sol-reboot").arg("0 tryboot").status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (name, bytes) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(bytes.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, name, *bytes).unwrap();
        }
        b.into_inner().unwrap()
    }

    // One test, as it sets the process's environment.
    #[test]
    fn an_update_fills_the_other_slot() {
        let dir = crate::data::scratch("update");
        let disk = dir.join("mmcblk0");
        fs::write(dir.join("mmcblk0p3"), vec![0u8; 4096]).unwrap();
        fs::create_dir_all(dir.join("boot/a")).unwrap();
        fs::write(dir.join("boot/config.txt"), "os_prefix=a/\n").unwrap();
        // SAFETY: no other test reads these.
        unsafe {
            std::env::set_var("SOL_DISK", &disk);
            std::env::set_var("SOL_BOOT", dir.join("boot"));
            std::env::set_var("SOL_CMDLINE", format!("console=tty1 root={}p2 rootwait", disk.display()));
        }
        let mut rootfs = b"hsqs".to_vec();
        rootfs.resize(2000, 7);
        let pack = |firmware: &[u8]| {
            tar(&[
                ("board", b"zero2w\n"),
                ("version", b"Sol 0.2 \xc2\xb7 abc1234\n"),
                ("slot.txt", b"os_prefix=@SLOT@/\n"),
                ("cmdline.txt.in", b"root=@ROOT@ rootwait\n"),
                ("boot/start_cd.elf", firmware),
                ("boot/config.txt", b"never written"),
                ("boot/oc.txt", b"# none\n"),
                ("boot/a/zImage", b"kernel"),
                ("boot/a/overlays/x.dtbo", b"overlay"),
                ("rootfs.squashfs", &rootfs),
            ])
        };
        let good = pack(b"firmware");
        let mut seen = Vec::new();
        assert_eq!(apply(&good[..], |p| seen.push(p)).unwrap().version, "Sol 0.2 · abc1234");
        assert_eq!(seen.last(), Some(&100));
        assert_eq!(&fs::read(dir.join("mmcblk0p3")).unwrap()[..2000], &rootfs[..]);
        assert_eq!(fs::read_to_string(dir.join("boot/b/zImage")).unwrap(), "kernel");
        assert_eq!(fs::read_to_string(dir.join("boot/b/overlays/x.dtbo")).unwrap(), "overlay");
        assert_eq!(fs::read_to_string(dir.join("boot/b/cmdline.txt")).unwrap(), format!("root={}p3 rootwait\n", disk.display()));
        assert_eq!(fs::read_to_string(dir.join("boot/tryboot.txt")).unwrap(), "os_prefix=b/\n");
        assert_eq!(fs::read_to_string(dir.join("boot/config.txt")).unwrap(), "os_prefix=a/\n", "the running slot's");
        assert_eq!(fs::read_to_string(dir.join("boot/start_cd.elf")).unwrap(), "firmware");
        // The overclock: the update's on a card with none, the console's own kept from then on.
        assert_eq!(fs::read_to_string(dir.join("boot/oc.txt")).unwrap(), "# none\n");
        fs::write(dir.join("boot/oc.txt"), "arm_freq=1300\n").unwrap();
        // The shared files have no second copy. The same bytes again are not written (their
        // modification time, set far back, stays); different bytes replace the file whole, through
        // a file of its own that is gone afterwards.
        let shared = ["start_cd.elf", "tryboot.txt"].map(|name| dir.join("boot").join(name));
        let long_ago = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        for file in &shared {
            fs::File::options().write(true).open(file).unwrap().set_modified(long_ago).unwrap();
        }
        let before = shared.clone().map(|file| fs::metadata(file).unwrap().ino());
        apply(&good[..], |_| ()).unwrap();
        for (file, ino) in shared.iter().zip(before) {
            let now = fs::metadata(file).unwrap();
            assert_eq!((now.ino(), now.modified().unwrap()), (ino, long_ago), "{file:?} was written again, unchanged");
        }
        assert_eq!(fs::read_to_string(dir.join("boot/oc.txt")).unwrap(), "arm_freq=1300\n", "the console's own");
        apply(&pack(b"firmware 2")[..], |_| ()).unwrap();
        assert_eq!(fs::read_to_string(&shared[0]).unwrap(), "firmware 2");
        assert_ne!(fs::metadata(&shared[0]).unwrap().ino(), before[0], "a changed file was written in place");
        assert_eq!(fs::read_to_string(&shared[1]).unwrap(), "os_prefix=b/\n");
        let mut left: Vec<_> = fs::read_dir(dir.join("boot")).unwrap().flatten().map(|e| e.file_name()).collect();
        left.sort();
        assert_eq!(left, ["a", "b", "config.txt", "oc.txt", "start_cd.elf", "tryboot.txt"], "files left over on the boot partition");

        // Not an update, a root filesystem that is not squashfs, one too large: nothing is booted.
        assert!(apply(&tar(&[("rootfs.squashfs", &rootfs)])[..], |_| ()).is_err());
        let wrong = tar(&[("board", b"zero2w"), ("slot.txt", b""), ("cmdline.txt.in", b""), ("rootfs.squashfs", b"ext4....")]);
        assert!(apply(&wrong[..], |_| ()).is_err());
        let large = vec![b'h'; 8192];
        let mut large = large;
        large[..4].copy_from_slice(b"hsqs");
        let too_big = tar(&[("board", b"zero2w"), ("slot.txt", b""), ("cmdline.txt.in", b""), ("rootfs.squashfs", &large)]);
        assert!(apply(&too_big[..], |_| ()).is_err());
        let cut = tar(&[("board", b"zero2w"), ("rootfs.squashfs", &rootfs)]);
        assert!(apply(&cut[..], |_| ()).is_err(), "no slot.txt");

        // A raw tar name can contain separators append_data would normalize. In particular,
        // stripping "boot/" must never turn its remainder into an absolute destination.
        let outside = dir.join("outside");
        for name in [format!("boot/{}", outside.display()), "boot/b/zImage".into(), "boot/a/../../outside".into()] {
            let mut archive = tar::Builder::new(Vec::new());
            for (path, bytes) in [
                ("board", &b"zero2w"[..]), ("slot.txt", b"os_prefix=@SLOT@/\n"),
                ("cmdline.txt.in", b"root=@ROOT@ rootwait\n"), (name.as_str(), b"planted"),
                ("rootfs.squashfs", rootfs.as_slice()),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(bytes.len() as u64);
                header.set_mode(0o644);
                header.as_gnu_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
                header.set_cksum();
                archive.append(&header, bytes).unwrap();
            }
            let malformed = archive.into_inner().unwrap();
            assert!(apply(&malformed[..], |_| ()).is_err(), "accepted unsafe boot path {name:?}");
            assert!(!outside.exists(), "update escaped its boot partition");
            assert_eq!(fs::read(dir.join("boot/b/zImage")).unwrap(), b"kernel");
        }

        // Two browser requests (or a CLI update beside one) must not stream into one slot together.
        struct PausedRead {
            bytes: std::io::Cursor<Vec<u8>>,
            started: Option<std::sync::mpsc::Sender<()>>,
            release: std::sync::mpsc::Receiver<()>,
        }
        impl Read for PausedRead {
            fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
                if let Some(started) = self.started.take() {
                    started.send(()).unwrap();
                    self.release.recv().unwrap();
                }
                self.bytes.read(bytes)
            }
        }
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let reader = PausedRead { bytes: std::io::Cursor::new(good.clone()), started: Some(started_tx), release: release_rx };
        let first = std::thread::spawn(move || apply(reader, |_| ()).map_err(|e| e.to_string()));
        started_rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();
        let again = good.clone();
        let second = std::thread::spawn(move || {
            finished_tx.send(apply(&again[..], |_| ()).map_err(|e| e.to_string())).unwrap();
        });
        let result = finished_rx.recv_timeout(std::time::Duration::from_secs(2));
        release_tx.send(()).unwrap();
        first.join().unwrap().unwrap();
        second.join().unwrap();
        assert!(result.expect("a concurrent update must be refused without waiting").unwrap_err().contains("in progress"));
        let pending = apply(&good[..], |_| ()).unwrap();
        assert!(apply(&good[..], |_| ()).unwrap_err().to_string().contains("in progress"), "reboot is still pending");
        assert!(commit().unwrap_err().to_string().contains("in progress"), "slot commit must not race an update");
        drop(pending);
        apply(&good[..], |_| ()).unwrap(); // Dropping the completed update releases its lock.

        // The TrimUI Smart Pro, running slot A (p5): slot B (p6) written, U-Boot's environment in
        // p3 and p4 pointed at its boot image, its root and its root's partition. The kernel's
        // command line is U-Boot's arguments, then the boot image's: the last root= is the one.
        let (a, b) = (format!("{}p5", disk.display()), format!("{}p6", disk.display()));
        let read = || crate::ubootenv::read(&dir.join("mmcblk0p3"), &dir.join("mmcblk0p4")).unwrap();
        let both = |u_boot: &str, image: &str| format!("console=ttyS0,115200 root={u_boot} ro gpt=1 root={image} rootfstype=squashfs ro");
        fs::write(dir.join("mmcblk0p6"), vec![0u8; 4096]).unwrap();
        let first = crate::ubootenv::Env {
            flag: 1,
            vars: [("bootdelay", "0"), ("bootcmd", "run setargs_mmc boot_normal"), ("boot_partition", "boot"), ("mmc_root", a.as_str()),
                   ("root_partition", "rootfs-a")]
                .iter()
                .map(|&(k, v)| (k.into(), v.into()))
                .collect(),
        };
        fs::write(dir.join("mmcblk0p3"), first.to_bytes().unwrap()).unwrap();
        fs::write(dir.join("mmcblk0p4"), first.to_bytes().unwrap()).unwrap();
        // SAFETY: as above.
        unsafe { std::env::set_var("SOL_CMDLINE", both(&a, &a)) };
        let tsp = tar(&[("board", b"tsp\n"), ("version", b"Sol 0.3\n"), ("rootfs.squashfs", &rootfs)]);
        assert_eq!(apply(&tsp[..], |_| ()).unwrap().version, "Sol 0.3");
        assert_eq!(&fs::read(dir.join("mmcblk0p6")).unwrap()[..2000], &rootfs[..]);
        let env = read();
        assert_eq!((env.get("boot_partition"), env.get("mmc_root"), env.get("root_partition"), env.flag), (Some("boot-b"), Some(b.as_str()), Some("rootfs-b"), 2));
        assert_eq!((env.get("sol_trial"), env.get("sol_good_part"), env.get("sol_good_root"), env.get("sol_good_rootpart")),
                   (Some("1"), Some("boot"), Some(a.as_str()), Some("rootfs-a")));
        assert_eq!(env.get("bootdelay"), Some("0"));
        // The new slot started (U-Boot turned the mark to 2), U-Boot's own root= naming slot A as
        // on the unit (an environment from before root_partition was set), the boot image's slot B:
        // S90slot commits slot B, and puts U-Boot's names right.
        let mut started = env.clone();
        started.set("sol_trial", "2");
        started.set("mmc_root", &a);
        started.set("root_partition", "rootfs-a");
        crate::ubootenv::write(&dir.join("mmcblk0p3"), &dir.join("mmcblk0p4"), &started).unwrap();
        // SAFETY: as above.
        unsafe { std::env::set_var("SOL_CMDLINE", both(&a, &b)) };
        commit().unwrap();
        let done = read();
        assert_eq!((done.get("sol_trial"), done.get("sol_good_part"), done.get("sol_good_root"), done.get("sol_good_rootpart")),
                   (None, Some("boot-b"), Some(b.as_str()), Some("rootfs-b")));
        assert_eq!((done.get("mmc_root"), done.get("nand_root"), done.get("root_partition")), (Some(b.as_str()), Some(b.as_str()), Some("rootfs-b")));
        let flag = done.flag;
        commit().unwrap();
        assert_eq!(read().flag, flag, "nothing to commit: nothing written");
        // The next update goes to slot A, the one not running, whatever U-Boot's root= says.
        fs::write(dir.join("mmcblk0p5"), vec![0u8; 4096]).unwrap();
        assert_eq!(apply(&tsp[..], |_| ()).unwrap().version, "Sol 0.3");
        assert_eq!(&fs::read(dir.join("mmcblk0p5")).unwrap()[..2000], &rootfs[..]);
        let next = read();
        assert_eq!((next.get("boot_partition"), next.get("mmc_root"), next.get("root_partition")), (Some("boot"), Some(a.as_str()), Some("rootfs-a")));
        assert_eq!((next.get("sol_good_part"), next.get("sol_good_root")), (Some("boot-b"), Some(b.as_str())));
        // A trial that did not start, the mark left at 2 and slot B still running: the mark is
        // cleared, the good slot kept.
        let mut gave_up = next.clone();
        gave_up.set("sol_trial", "2");
        crate::ubootenv::write(&dir.join("mmcblk0p3"), &dir.join("mmcblk0p4"), &gave_up).unwrap();
        commit().unwrap();
        let after = read();
        assert_eq!((after.get("sol_trial"), after.get("sol_good_root")), (None, Some(b.as_str())));
        // U-Boot is pointed at the slot that runs, or it would start the failed one again with no
        // mark and no way back.
        assert_eq!((after.get("boot_partition"), after.get("mmc_root"), after.get("nand_root"), after.get("root_partition")),
                   (Some("boot-b"), Some(b.as_str()), Some(b.as_str()), Some("rootfs-b")));
        // A root that is neither slot: nothing is written and the mark stays, for U-Boot's own
        // fallback to settle.
        crate::ubootenv::write(&dir.join("mmcblk0p3"), &dir.join("mmcblk0p4"), &gave_up).unwrap();
        // SAFETY: as above.
        unsafe { std::env::set_var("SOL_CMDLINE", "console=ttyS0,115200 quiet") };
        assert!(commit().unwrap_err().to_string().contains("cannot tell"));
        let unknown = read();
        assert_eq!((unknown.get("sol_trial"), unknown.get("boot_partition")), (Some("2"), Some("boot")));
        // SAFETY: as above.
        unsafe { std::env::set_var("SOL_CMDLINE", both(&a, &b)) };
        assert!(apply(&tar(&[("board", b"tsp"), ("version", b"x")])[..], |_| ()).is_err(), "no root filesystem");
    }
}
