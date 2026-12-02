//! Zasoby: what the board is doing, sampled every second while the WebUI screen is open and kept for the
//! last two minutes, so the page has a whole chart the moment it opens. From /proc/stat (each core),
//! /proc/meminfo, the thermal zone, the CPU's clock (cpufreq), each process in /proc, and on a Raspberry Pi
//! the firmware's throttling flags (the GET_THROTTLED mailbox tag over /dev/vcio).

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{Web, q};

/// Two minutes of seconds.
const KEEP: usize = 120;

#[derive(Default)]
pub(super) struct Stats {
    /// CPU in % over all cores, temperature in °C (NAN when the board has no sensor), memory in use in MB.
    samples: VecDeque<(f32, f32, u32)>,
    cores: Vec<f32>,
    mhz: u32,
    total_mb: u32,
    uptime: u64,
    /// The firmware's flags (bit 0 under-voltage now, 2 throttled now, 16 and 18 the same since boot); none
    /// on a board that has no such thing.
    throttled: Option<u32>,
    /// Each named program's share of the board's CPU in % and MB; what is left is the system's.
    procs: Vec<(String, f32, u32)>,
}

/// Each core's busy and all jiffies, the "cpu0 ..." lines of /proc/stat.
fn core_times(stat: &str) -> Vec<(u64, u64)> {
    stat.lines()
        .filter(|l| l.starts_with("cpu") && !l.starts_with("cpu "))
        .map(|l| {
            let f: Vec<u64> = l.split_whitespace().skip(1).filter_map(|n| n.parse().ok()).collect();
            let idle = f.get(3).copied().unwrap_or(0) + f.get(4).copied().unwrap_or(0);
            let all: u64 = f.iter().take(8).sum();
            (all.saturating_sub(idle), all)
        })
        .collect()
}

/// A process's name, and the CPU jiffies and resident pages from /proc/PID/stat, whose name may hold spaces.
fn proc_stat(stat: &str) -> Option<(String, u64, u64)> {
    let name = stat.get(stat.find('(')? + 1..stat.rfind(')')?)?.to_owned();
    let rest: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
    // After the name: state is first, utime the 12th, stime the 13th, rss the 22nd.
    let number = |i: usize| rest.get(i)?.parse::<u64>().ok();
    Some((name, number(11)? + number(12)?, number(21)?))
}

/// MB in use: all but what the kernel says is available.
fn memory(meminfo: &str) -> (u32, u32) {
    let kb = |key: &str| meminfo.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0);
    let (total, available) = (kb("MemTotal:"), kb("MemAvailable:"));
    (((total - available.min(total)) / 1024) as u32, (total / 1024) as u32)
}

/// The processes running now: by name, their CPU jiffies and resident MB.
fn processes() -> HashMap<String, (u64, u64)> {
    let mut out: HashMap<String, (u64, u64)> = HashMap::new();
    for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let pid = entry.file_name();
        if !pid.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some((name, jiffies, pages)) = fs::read_to_string(entry.path().join("stat")).ok().as_deref().and_then(proc_stat) else { continue };
        let at = out.entry(name).or_default();
        at.0 += jiffies;
        at.1 += pages * 4096 / 1048576;
    }
    out
}

/// The firmware's throttling flags, asked through the VideoCore mailbox (linux/raspberrypi/vcio.h):
/// None on a board without it, or where the firmware does not answer.
fn throttled() -> Option<u32> {
    use std::os::fd::AsRawFd;
    // _IOWR(100, 0, char *), the pointer's size being the board's.
    const IOWR: libc::c_ulong = (3 << 30) | ((std::mem::size_of::<*mut libc::c_char>() as libc::c_ulong) << 16) | (100 << 8);
    let vcio = fs::OpenOptions::new().read(true).write(true).open("/dev/vcio").ok()?;
    // size, request, tag GET_THROTTLED, its value buffer's size, its size used, the value, the end.
    let mut message: [u32; 7] = [28, 0, 0x0003_0046, 4, 0, 0, 0];
    // SAFETY: the ioctl fills the message, which lives until it returns.
    let answered = unsafe { libc::ioctl(vcio.as_raw_fd(), IOWR as _, message.as_mut_ptr()) };
    (answered == 0 && message[1] == 0x8000_0000).then_some(message[5])
}

/// Samples the board from now on, once a second, in a thread of its own.
pub(super) fn sample(stats: Arc<Mutex<Stats>>) {
    std::thread::spawn(move || {
        let mut last_cores: Vec<(u64, u64)> = Vec::new();
        let mut last_procs: HashMap<String, (u64, u64)> = HashMap::new();
        let mut last_all = 0;
        loop {
            let cores = core_times(&fs::read_to_string("/proc/stat").unwrap_or_default());
            let shares: Vec<f32> = cores
                .iter()
                .zip(last_cores.iter().chain(std::iter::repeat(&(0, 0))))
                .map(|(&(busy, all), &(was_busy, was_all))| {
                    let (b, a) = (busy.saturating_sub(was_busy), all.saturating_sub(was_all));
                    if a == 0 { 0.0 } else { b as f32 * 100.0 / a as f32 }
                })
                .collect();
            let cpu = if shares.is_empty() { 0.0 } else { shares.iter().sum::<f32>() / shares.len() as f32 };
            let all: u64 = cores.iter().map(|c| c.1).sum();
            let procs = processes();
            let delta = all.saturating_sub(last_all).max(1) as f32;
            let share = |name: &str| {
                procs.get(name).map(|&(j, mb)| (j.saturating_sub(last_procs.get(name).map_or(0, |p| p.0)) as f32 * 100.0 / delta, mb as u32))
            };
            let named: Vec<(String, f32, u32)> = ["solui", "sold"].iter().filter_map(|&n| share(n).map(|(c, m)| (n.to_owned(), c, m))).collect();
            let temp = fs::read_to_string("/sys/class/thermal/thermal_zone0/temp")
                .ok()
                .and_then(|t| t.trim().parse::<f32>().ok())
                .map_or(f32::NAN, |t| t / 1000.0);
            let mhz = fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq")
                .ok()
                .and_then(|t| t.trim().parse::<u32>().ok())
                .map_or(0, |k| k / 1000);
            let (used, total_mb) = memory(&fs::read_to_string("/proc/meminfo").unwrap_or_default());
            let uptime = fs::read_to_string("/proc/uptime").ok().and_then(|t| t.split('.').next()?.parse().ok()).unwrap_or(0);
            let flags = throttled();
            {
                let mut s = stats.lock().unwrap();
                // The first pass has no earlier one to tell a second's work from.
                if !last_cores.is_empty() {
                    s.samples.push_back((cpu, temp, used));
                    if s.samples.len() > KEEP {
                        s.samples.pop_front();
                    }
                    s.cores = shares;
                    s.procs = named;
                }
                (s.mhz, s.total_mb, s.uptime, s.throttled) = (mhz, total_mb, uptime, flags);
            }
            (last_cores, last_procs, last_all) = (cores, procs, all);
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

pub(super) fn json(web: &Web) -> String {
    let s = web.stats.lock().unwrap();
    let list = |f: &dyn Fn(&(f32, f32, u32)) -> String| s.samples.iter().map(f).collect::<Vec<_>>().join(",");
    let number = |v: f32| if v.is_finite() { format!("{v:.1}") } else { "null".into() };
    let procs: Vec<String> = s.procs.iter().map(|(n, c, m)| format!("[{},{},{m}]", q(n), number(*c))).collect();
    format!(
        "{{\"cpu\":[{}],\"temp\":[{}],\"ram\":[{}],\"cores\":[{}],\"mhz\":{},\"totalMb\":{},\"uptime\":{},\"throttled\":{},\"procs\":[{}]}}",
        list(&|x| number(x.0)),
        list(&|x| number(x.1)),
        list(&|x| x.2.to_string()),
        s.cores.iter().map(|&c| number(c)).collect::<Vec<_>>().join(","),
        s.mhz,
        s.total_mb,
        s.uptime,
        s.throttled.map_or("null".into(), |t| t.to_string()),
        procs.join(",")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cores_are_read_from_proc_stat() {
        let stat = "cpu  10 0 10 100 0 0 0 0 0 0\ncpu0 5 0 5 80 10 0 0 0 0 0\ncpu1 1 1 1 1 0 0 0 0 0 0\nintr 1 2 3\n";
        assert_eq!(core_times(stat), [(10, 100), (3, 4)]);
    }

    #[test]
    fn a_process_name_may_hold_anything() {
        let stat = "123 (my (odd) name) S 1 123 123 0 -1 4194560 100 0 0 0 7 3 0 0 20 0 1 0 500 1000000 321 4294967295";
        assert_eq!(proc_stat(stat), Some(("my (odd) name".to_owned(), 10, 321)));
    }

    #[test]
    fn memory_is_all_but_what_is_available() {
        let meminfo = "MemTotal:  434000 kB\nMemFree:  1000 kB\nMemAvailable:  258000 kB\n";
        assert_eq!(memory(meminfo), (171, 423));
    }
}
