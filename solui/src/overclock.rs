//! Overclocking, the console's side (Settings › Podkręcanie: model::Oc, screens::overclock;
//! docs/ui.md): the board's sensors, sol-oc, which writes the firmware's settings on the boot
//! partition, the mark of a trial start (/data/oc.trial, which sol-oc try leaves), and the
//! stability test such a start runs before the overclock may be kept.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// What the board's sensors say now: the ARM's top clock in MHz (cpufreq's, from the firmware; the
/// console runs at it, by the performance governor), the SoC's temperature in °C, the core's
/// voltage in mV and whether the supply's is too low (the firmware's rpi_volt). None, 0 or false
/// where the machine has no such sensor.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub mhz: u32,
    pub temp: Option<f32>,
    pub mv: Option<u32>,
    pub low_power: bool,
}

/// Reads the sensors under root (/ on the console).
pub fn read(root: &Path) -> Reading {
    let number = |path: PathBuf| std::fs::read_to_string(path).ok()?.trim().parse::<i64>().ok();
    let mhz = number(root.join("sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq")).map_or(0, |khz| (khz / 1000) as u32);
    let temp = number(root.join("sys/class/thermal/thermal_zone0/temp")).map(|m| m as f32 / 1000.0);
    let volt = std::fs::read_dir(root.join("sys/class/hwmon"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|dir| std::fs::read_to_string(dir.join("name")).is_ok_and(|n| n.trim() == "rpi_volt"));
    let (mv, low_power) = match volt {
        Some(dir) => (number(dir.join("in0_input")).map(|v| v as u32), number(dir.join("in0_lcrit_alarm")) == Some(1)),
        None => (None, false),
    };
    Reading { mhz, temp, mv, low_power }
}

/// Runs sol-oc with a command: what it prints, or why it failed (its last line).
pub fn sol_oc(command: &str) -> Result<String, String> {
    let out = std::process::Command::new("sol-oc").arg(command).output().map_err(|e| format!("sol-oc: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(err.lines().last().unwrap_or("sol-oc failed").to_owned())
}

/// The clock oc.txt keeps for the next starts, in MHz (0 for none), as sol-oc status says it.
pub fn kept() -> Option<u32> {
    sol_oc("status").ok()?.split_whitespace().next()?.parse().ok()
}

/// The mark sol-oc try leaves in the data directory for the start it makes: the clock on trial.
pub fn trial_mark(data: &Path) -> PathBuf {
    data.join("oc.trial")
}

/// The clock a trial start was made for, if this start or one before it was one: the mark stays
/// until the trial ends (end_trial), so a start after one that hung finds it.
pub fn trial(data: &Path) -> Option<u32> {
    std::fs::read_to_string(trial_mark(data)).ok()?.trim().parse().ok()
}

/// The trial over, passed or not: its mark taken away.
pub fn end_trial(data: &Path) {
    let mark = trial_mark(data);
    if let Err(e) = std::fs::remove_file(&mark).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
        eprintln!("solui: {}: {e}", mark.display());
    }
}

/// One line about a trial in the data directory's oc.log, for whether this board holds the clock
/// (docs/ui.md, on making it the standard).
pub fn log(data: &Path, line: &str) {
    use std::io::Write;
    let path = data.join("oc.log");
    let wrote = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| writeln!(f, "{line}"));
    if let Err(e) = wrote {
        eprintln!("solui: {}: {e}", path.display());
    }
}

/// The words each core of the stability test works through: 4 MB, more than the L2 cache holds.
pub const TEST_WORDS: usize = 1 << 20;

/// The stability test: each core works the same rounds, each a sum that must come out the same every
/// time (words filled, then walked at random, each read and written over, and floating point), and
/// each round's sum is checked against another core's. A clock the chip cannot hold gives a wrong
/// sum before it hangs. It runs until stopped.
pub struct Test {
    stop: Arc<AtomicBool>,
    wrong: Arc<AtomicBool>,
    rounds: Arc<AtomicU32>,
    threads: Vec<JoinHandle<()>>,
}

impl Test {
    /// Starts it on as many cores, over as many words each (a power of two).
    pub fn start(cores: usize, words: usize) -> Test {
        assert!(words.is_power_of_two());
        let (stop, wrong, rounds) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
        let sums = Arc::new(Mutex::new(Vec::<u64>::new()));
        let threads = (0..cores.max(1))
            .map(|_| {
                let (stop, wrong, rounds, sums) = (stop.clone(), wrong.clone(), rounds.clone(), sums.clone());
                std::thread::spawn(move || {
                    let mut words = vec![0u32; words];
                    let mut r = 0u32;
                    while !stop.load(Ordering::Relaxed) {
                        let sum = round(r, &mut words);
                        let mut sums = sums.lock().unwrap();
                        match sums.get(r as usize) {
                            Some(&other) if other != sum => wrong.store(true, Ordering::Relaxed),
                            Some(_) => {}
                            None => sums.push(sum),
                        }
                        drop(sums);
                        rounds.fetch_add(1, Ordering::Relaxed);
                        r += 1;
                    }
                })
            })
            .collect();
        Test { stop, wrong, rounds, threads }
    }

    /// Whether a core's sum differed from another's.
    pub fn wrong(&self) -> bool {
        self.wrong.load(Ordering::Relaxed)
    }

    /// The rounds all cores have finished so far.
    pub fn rounds(&self) -> u32 {
        self.rounds.load(Ordering::Relaxed)
    }

    /// Stops it, once each core's round is done.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

/// Round r: the words filled from r (xorshift), walked in an order their own values pick, each read
/// and written over, then a run of floating point; the sum of it all.
#[inline(never)]
fn round(r: u32, words: &mut [u32]) -> u64 {
    let mut x = r.wrapping_mul(0x9e37_79b9) | 1;
    for w in words.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *w = x;
    }
    let mask = words.len() - 1;
    let (mut at, mut sum) = (0, u64::from(r));
    for _ in 0..words.len() {
        let w = words[at];
        sum = sum.rotate_left(7) ^ u64::from(w).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        words[at] = w.rotate_left(3) ^ sum as u32;
        at = (w as usize ^ (sum >> 32) as usize) & mask;
    }
    let mut f = f64::from(r) + 1.5;
    for k in 0..words.len() / 8 {
        f = (f * 1.000_001 + (k as f64).sqrt()) % 1.0e6;
    }
    sum ^ f.to_bits()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensors_are_read_where_the_board_has_them() {
        let root = std::env::temp_dir().join(format!("solui-oc-{}", std::process::id()));
        let put = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        assert_eq!(read(&root), Reading::default(), "a PC with none");
        put("sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq", "1300000\n");
        put("sys/class/thermal/thermal_zone0/temp", "47234\n");
        put("sys/class/hwmon/hwmon0/name", "cpu_thermal\n");
        put("sys/class/hwmon/hwmon1/name", "rpi_volt\n");
        put("sys/class/hwmon/hwmon1/in0_input", "1256\n");
        put("sys/class/hwmon/hwmon1/in0_lcrit_alarm", "0\n");
        assert_eq!(read(&root), Reading { mhz: 1300, temp: Some(47.234), mv: Some(1256), low_power: false });
        put("sys/class/hwmon/hwmon1/in0_lcrit_alarm", "1\n");
        assert!(read(&root).low_power);

        // A trial's mark: there until the trial ends.
        put("data/oc.trial", "1300\n");
        assert_eq!((trial(&root.join("data")), trial(&root.join("data"))), (Some(1300), Some(1300)));
        end_trial(&root.join("data"));
        assert_eq!(trial(&root.join("data")), None);
        end_trial(&root.join("data"));
        log(&root.join("data"), "1300 MHz: passed");
        log(&root.join("data"), "1300 MHz: wrong");
        assert_eq!(std::fs::read_to_string(root.join("data/oc.log")).unwrap(), "1300 MHz: passed\n1300 MHz: wrong\n");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_round_comes_out_the_same_every_time() {
        let (mut a, mut b) = (vec![0u32; 1 << 12], vec![7u32; 1 << 12]);
        assert_eq!(round(3, &mut a), round(3, &mut b), "whatever the words held before");
        assert_ne!(round(3, &mut a), round(4, &mut b));
        let test = Test::start(4, 1 << 12);
        while test.rounds() < 40 {
            std::thread::yield_now();
        }
        assert!(!test.wrong(), "the cores agree");
        test.stop();
    }
}
