//! A sampling profiler, off unless `XBOX_SAMPLES=FILE` is set: SIGPROF every millisecond of CPU time
//! records the interrupted PC and LR of whichever thread took it, and the file gets one
//! `pc lr` line per sample (hex) after a `base` line with where the executable was loaded, for
//! `llvm-symbolizer`. A PIE's slide is that base. `FILE.maps` keeps /proc/self/maps.

use std::sync::atomic::{AtomicUsize, Ordering};
const MOST: usize = 1 << 21;
static PCS: [AtomicUsize; MOST] = [const { AtomicUsize::new(0) }; MOST];
static LRS: [AtomicUsize; MOST] = [const { AtomicUsize::new(0) }; MOST];
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ON: AtomicUsize = AtomicUsize::new(0);
#[repr(C)]
struct TimeVal {
    sec: isize,
    usec: isize,
}
#[repr(C)]
struct ITimerVal {
    interval: TimeVal,
    value: TimeVal,
}
// musl's `struct sigaction`: handler, 128 bytes of mask, flags, restorer.
#[repr(C)]
struct SigAction {
    handler: usize,
    mask: [u32; 32],
    flags: i32,
    restorer: usize,
}
unsafe extern "C" {
    fn sigaction(sig: i32, act: *const SigAction, old: *mut SigAction) -> i32;
    fn setitimer(which: i32, new: *const ITimerVal, old: *mut ITimerVal) -> i32;
}
extern "C" fn handler(_sig: i32, _info: usize, context: *const u8) {
    let i = COUNT.fetch_add(1, Ordering::Relaxed);
    if i >= MOST {
        return;
    }
    // Offsets into the ucontext of musl: aarch64's mcontext starts at 176 with the fault
    // address, then x0..x30 (x30 is the link register) at 184, sp at 432 and pc at 440.
    unsafe {
        #[cfg(target_arch = "aarch64")]
        {
            PCS[i].store(*(context.add(440) as *const u64) as usize, Ordering::Relaxed);
            LRS[i].store(*(context.add(424) as *const u64) as usize, Ordering::Relaxed);
        }
        #[cfg(target_arch = "arm")]
        {
            PCS[i].store(*(context.add(92) as *const u32) as usize, Ordering::Relaxed);
            LRS[i].store(*(context.add(88) as *const u32) as usize, Ordering::Relaxed);
        }
        #[cfg(target_arch = "x86_64")]
        {
            PCS[i].store(*(context.add(168) as *const u64) as usize, Ordering::Relaxed);
            let rsp = *(context.add(160) as *const u64) as usize;
            LRS[i].store(*(rsp as *const u64) as usize, Ordering::Relaxed);
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "arm", target_arch = "x86_64")))]
        let _ = context;
    }
}
pub fn start() {
    if std::env::var_os("XBOX_SAMPLES").is_none() {
        return;
    }
    ON.store(1, Ordering::Relaxed);
    // SA_SIGINFO | SA_RESTART.
    let act = SigAction { handler: handler as usize, mask: [0; 32], flags: 4 | 0x1000_0000, restorer: 0 };
    let timer = ITimerVal {
        interval: TimeVal { sec: 0, usec: 1000 },
        value: TimeVal { sec: 0, usec: 1000 },
    };
    unsafe {
        sigaction(27, &act, std::ptr::null_mut());
        setitimer(2, &timer, std::ptr::null_mut());
    }
}
pub fn finish() {
    if ON.load(Ordering::Relaxed) == 0 {
        return;
    }
    let Ok(path) = std::env::var("XBOX_SAMPLES") else { return };
    let n = COUNT.load(Ordering::Relaxed).min(MOST);
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let base = maps
        .lines()
        .find(|l| l.ends_with(&exe) && l.split_whitespace().nth(2) == Some("00000000"))
        .and_then(|l| usize::from_str_radix(l.split('-').next()?, 16).ok())
        .unwrap_or(0);
    let mut out = format!("base {base:x}\n");
    for i in 0..n {
        out += &format!("{:x} {:x}\n", PCS[i].load(Ordering::Relaxed), LRS[i].load(Ordering::Relaxed));
    }
    let _ = std::fs::write(format!("{path}.maps"), &maps);
    let _ = std::fs::write(path, out);
}
