//! The game's sound through raw ALSA PCM ioctls: S16LE stereo for the handheld codec, or the
//! TV's HDMI. The kernel's ALSA PCM device of
//! the vc4 HDMI controller, driven by its ioctls (the console's image has no
//! alsa-lib). The controller takes only IEC 958 subframes: each sample is a
//! 32-bit word with its sync preamble, 24 bits of sound, the channel status
//! bit and parity, which alsa-lib's iec958 plugin would otherwise make.
//!
//! The cores make 48 kHz but run a little off the TV's 60 Hz (the NES at
//! 60.1 frames a second, the Game Boys at 59.7), so each frame's samples are
//! stretched to the 800 a refresh takes, a little more or less to keep the
//! device's queue at about 27 ms.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::raw::{c_long, c_ulong, c_void};

/// The samples a second.
const RATE: u32 = 48_000;
/// The frames (left and right) a refresh at 60 Hz takes.
const PER_REFRESH: f64 = RATE as f64 / 60.0;
/// The frames queued on the device just before a refresh's are added: one
/// late refresh leaves some still.
const TARGET: f64 = 1280.0;
/// How far the stretch may go to bring the queue back to it: 0.5 %, a
/// twelfth of a semitone.
const DRIFT: f64 = 0.005;

/// IEC 958 channel status, consumer: PCM, no copyright asserted, original,
/// 48 kHz (the bytes ALSA defaults to: AES0=0x04, AES1=0x82, AES3=0x02).
const STATUS: [u8; 24] = {
    let mut s = [0; 24];
    (s[0], s[1], s[3]) = (0x04, 0x82, 0x02);
    s
};

// From <sound/asound.h>.
const ACCESS_RW_INTERLEAVED: u32 = 3;
const FORMAT_IEC958_SUBFRAME_LE: u32 = 18;
const FORMAT_S16_LE: u32 = 2;
const PARAM_ACCESS: usize = 0;
const PARAM_FORMAT: usize = 1;
const PARAM_CHANNELS: usize = 10 - 8;
const PARAM_RATE: usize = 11 - 8;
const PARAM_PERIOD_SIZE: usize = 13 - 8;
const PARAM_BUFFER_SIZE: usize = 17 - 8;

#[repr(C)]
#[derive(Clone, Copy)]
struct Interval {
    min: u32,
    max: u32,
    /// openmin, openmax, integer, empty: bits 0 to 3.
    flags: u32,
}

#[repr(C)]
struct HwParams {
    flags: u32,
    masks: [[u32; 8]; 3],
    mres: [[u32; 8]; 5],
    intervals: [Interval; 12],
    ires: [Interval; 9],
    rmask: u32,
    cmask: u32,
    info: u32,
    msbits: u32,
    rate_num: u32,
    rate_den: u32,
    fifo_size: c_ulong,
    sync: [u8; 16],
    reserved: [u8; 48],
}

#[repr(C)]
struct Xferi {
    result: c_long,
    buf: *const c_void,
    frames: c_ulong,
}

const fn ioc(dir: c_ulong, nr: c_ulong, size: usize) -> c_ulong {
    dir << 30 | (size as c_ulong) << 16 | (b'A' as c_ulong) << 8 | nr
}
const HW_PARAMS: c_ulong = ioc(3, 0x11, size_of::<HwParams>());
const DELAY: c_ulong = ioc(2, 0x21, size_of::<c_long>());
const PREPARE: c_ulong = ioc(0, 0x40, 0);
const DROP: c_ulong = ioc(0, 0x43, 0);
const WRITEI_FRAMES: c_ulong = ioc(1, 0x50, size_of::<Xferi>());

fn ioctl<T>(file: &File, request: c_ulong, arg: *mut T) -> std::io::Result<()> {
    if unsafe { libc::ioctl(file.as_raw_fd(), request as libc::Ioctl, arg) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Format { Iec958, S16 }

impl Format {
    fn alsa(self) -> u32 { match self { Self::Iec958 => FORMAT_IEC958_SUBFRAME_LE, Self::S16 => FORMAT_S16_LE } }
    fn frame_bytes(self) -> usize { match self { Self::Iec958 => 8, Self::S16 => 4 } }
}

pub struct Sound {
    pcm: File,
    format: Format,
    /// Whether anything was queued yet: the device starts with the first
    /// frames, after a silence to keep its queue from running dry.
    started: bool,
    /// Where the next frame is in the channel status block (192 frames).
    frame: usize,
    /// The frames come in not yet stretched, the last of the frame before
    /// first, and how far along them the stretch is.
    input: Vec<[i16; 2]>,
    at: f64,
    out: Vec<u8>,
}

impl Sound {
    /// The sound of HDMI-A-port (1 or 2: the Pi 5 has a card for each), or
    /// why there is none.
    pub fn open(port: u32) -> Result<Sound, String> {
        let card = card(port).ok_or("no vc4-hdmi sound card")?;
        Self::on_card(card, Format::Iec958)
    }

    /// A handheld's stereo codec. Resolve its ALSA id exactly; never fall back to an unrelated card.
    pub fn codec(id: &str) -> Result<Sound, String> {
        let text = std::fs::read_to_string("/proc/asound/cards").map_err(|e| e.to_string())?;
        let card = cards(&text).into_iter().find(|(_, name)| *name == id).map(|(n, _)| n)
            .ok_or_else(|| format!("no sound card {id}"))?;
        Self::on_card(card, Format::S16)
    }

    fn on_card(card: u32, format: Format) -> Result<Sound, String> {
        let path = format!("/dev/snd/pcmC{card}D0p");
        let pcm = OpenOptions::new().write(true).open(&path).map_err(|e| format!("{path}: {e}"))?;
        let mut p: HwParams = unsafe { std::mem::zeroed() };
        p.masks = [[!0; 8]; 3];
        p.intervals = [Interval { min: 0, max: !0, flags: 0 }; 12];
        (p.rmask, p.info) = (!0, !0);
        let only = |bit: u32| {
            let mut mask = [0; 8];
            mask[bit as usize / 32] = 1 << (bit % 32);
            mask
        };
        p.masks[PARAM_ACCESS] = only(ACCESS_RW_INTERLEAVED);
        p.masks[PARAM_FORMAT] = only(format.alsa());
        let exactly = |n: u32| Interval { min: n, max: n, flags: 1 << 2 };
        p.intervals[PARAM_CHANNELS] = exactly(2);
        p.intervals[PARAM_RATE] = exactly(RATE);
        // The TrimUI's codec takes at most 8 periods (its hw_params' PERIODS: [1 8]; 16 of 256 frames
        // were refused, EINVAL, on the unit): the same buffer in 8 of 512 there.
        let period = match format { Format::Iec958 => 256, Format::S16 => 512 };
        p.intervals[PARAM_PERIOD_SIZE] = exactly(period);
        p.intervals[PARAM_BUFFER_SIZE] = exactly(4096);
        ioctl(&pcm, HW_PARAMS, &mut p).map_err(|e| format!("{path}: 48 kHz stereo {format:?}: {e}"))?;
        ioctl(&pcm, PREPARE, std::ptr::null_mut::<c_void>()).map_err(|e| format!("{path}: {e}"))?;
        Ok(Sound { pcm, format, started: false, frame: 0, input: vec![[0; 2]], at: 0.0, out: Vec::new() })
    }

    /// A frame's sound: its samples (left and right, or one channel),
    /// stretched to about `refreshes` refreshes' worth (1 for a 60 Hz frame,
    /// 1.2 for a 50 Hz one), queued on the device.
    pub fn play(&mut self, samples: &[i16], stereo: bool, refreshes: f64) {
        let before = self.input.len();
        if stereo {
            self.input.extend(samples.chunks_exact(2).map(|s| [s[0], s[1]]));
        } else {
            self.input.extend(samples.iter().map(|&s| [s, s]));
        }
        let came = (self.input.len() - before) as f64;
        if came == 0.0 {
            return;
        }
        if !self.started {
            self.silence(TARGET as usize);
            self.started = true;
        }
        // More frames than a refresh's while the queue is short, fewer while
        // it is long.
        let queued = match self.queued() {
            Some(n) => n as f64,
            None => {
                self.recover();
                TARGET
            }
        };
        let drift = ((TARGET - queued) / TARGET * DRIFT * 2.0).clamp(-DRIFT, DRIFT);
        let step = came / (PER_REFRESH * refreshes * (1.0 + drift));
        self.out.clear();
        while self.at + 1.0 < self.input.len() as f64 {
            let i = self.at as usize;
            let t = self.at - i as f64;
            let (a, b) = (self.input[i], self.input[i + 1]);
            let mix = |c: usize| (f64::from(a[c]) + (f64::from(b[c]) - f64::from(a[c])) * t).round() as i16;
            let samples = [mix(0), mix(1)];
            self.append(samples);
            self.at += step;
        }
        let used = self.at as usize;
        self.input.drain(..used);
        self.at -= used as f64;
        let out = std::mem::take(&mut self.out);
        self.write(&out);
        self.out = out;
    }

    /// A frame as two IEC 958 subframes: preamble (8 starts a block, 2 the
    /// left, 4 the right), the sample in bits 12 to 27 of the 24 from 4, the
    /// channel status bit (30), even parity over bits 4 to 31.
    fn encode(&mut self, [left, right]: [i16; 2]) -> [u32; 2] {
        let status = u32::from(STATUS[self.frame / 8] >> (self.frame % 8) & 1) << 30;
        let word = |sample: i16, preamble: u32| {
            let w = ((i32::from(sample) as u32) << 12 & 0x0fff_fff0) | status;
            w | ((w >> 4).count_ones() & 1) << 31 | preamble
        };
        let words = [word(left, if self.frame == 0 { 0x8 } else { 0x2 }), word(right, 0x4)];
        self.frame = (self.frame + 1) % 192;
        words
    }

    /// Stops at once, while the game stands still (its menu): the next
    /// frames start it again, after a silence.
    pub fn pause(&mut self) {
        let _ = ioctl(&self.pcm, DROP, std::ptr::null_mut::<c_void>());
        let _ = ioctl(&self.pcm, PREPARE, std::ptr::null_mut::<c_void>());
        self.started = false;
    }

    /// What is queued on the device, in milliseconds (0 after an underrun).
    pub fn queued_ms(&self) -> f64 {
        self.queued().map_or(0.0, |n| n as f64 * 1000.0 / f64::from(RATE))
    }

    /// The frames on the device not played yet; None after an underrun.
    fn queued(&self) -> Option<c_long> {
        let mut delay: c_long = 0;
        ioctl(&self.pcm, DELAY, &mut delay).ok().map(|()| delay)
    }

    /// After an underrun: ready again, with the queue filled with silence.
    fn recover(&mut self) {
        let _ = ioctl(&self.pcm, PREPARE, std::ptr::null_mut::<c_void>());
        self.silence(TARGET as usize);
    }

    fn append(&mut self, samples: [i16; 2]) {
        match self.format {
            Format::Iec958 => {
                let words = self.encode(samples);
                for word in words { self.out.extend_from_slice(&word.to_le_bytes()); }
            }
            Format::S16 => {
                for sample in samples { self.out.extend_from_slice(&sample.to_le_bytes()); }
            }
        }
    }

    fn silence(&mut self, frames: usize) {
        let playing = std::mem::take(&mut self.out);
        for _ in 0..frames { self.append([0, 0]); }
        let quiet = std::mem::replace(&mut self.out, playing);
        self.write(&quiet);
    }

    fn write(&mut self, bytes: &[u8]) {
        let stride = self.format.frame_bytes();
        let frames = bytes.len() / stride;
        let mut done = 0;
        let mut recovered = false;
        while done < frames {
            let mut x = Xferi {
                result: 0, buf: bytes[done * stride..].as_ptr().cast(), frames: (frames - done) as c_ulong,
            };
            match ioctl(&self.pcm, WRITEI_FRAMES, &mut x) {
                Ok(()) if x.result > 0 && x.result as usize <= frames - done => done += x.result as usize,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.raw_os_error() == Some(libc::EPIPE) && !recovered => {
                    recovered = true;
                    if ioctl(&self.pcm, PREPARE, std::ptr::null_mut::<c_void>()).is_err() { break; }
                }
                _ => break,
            }
        }
    }

}

impl Drop for Sound {
    /// Stops at once, not after what is queued.
    fn drop(&mut self) {
        let _ = ioctl(&self.pcm, DROP, std::ptr::null_mut::<c_void>());
    }
}

/// The ALSA card of HDMI-A-port: vc4hdmi on the Zero 2 W, vc4hdmi0 and 1 on
/// the Pi 5 (/proc/asound/cards: " 0 [vc4hdmi        ]: vc4-hdmi - …").
fn card(port: u32) -> Option<u32> {
    let cards = std::fs::read_to_string("/proc/asound/cards").ok()?;
    let ids = self::cards(&cards);
    let own = format!("vc4hdmi{}", port.saturating_sub(1));
    let any = || ids.iter().find(|(_, id)| id.starts_with("vc4hdmi"));
    ids.iter().find(|(_, id)| *id == own).or_else(any).map(|&(n, _)| n)
}

fn cards(text: &str) -> Vec<(u32, &str)> {
    text.lines().filter_map(|l| {
        let (n, rest) = l.trim_start().split_once(' ')?;
        let id = rest.trim_start().strip_prefix('[')?.split(']').next()?.trim();
        Some((n.parse().ok()?, id))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subframes_carry_preamble_sample_status_and_parity() {
        let mut sound = Sound {
            pcm: File::open("/dev/null").unwrap(),
            format: Format::Iec958,
            started: true,
            frame: 0,
            input: Vec::new(),
            at: 0.0,
            out: Vec::new(),
        };
        let [l, r] = sound.encode([-1, 0x1234]);
        assert_eq!(l & 0xf, 0x8);
        assert_eq!(r & 0xf, 0x4);
        assert_eq!(l >> 12 & 0xffff, 0xffff);
        assert_eq!(r >> 12 & 0xffff, 0x1234);
        // Frame 0: AES0 bit 0 is 0; frame 2 has its bit 2 (0x04).
        assert_eq!(l >> 30 & 1, 0);
        sound.encode([0, 0]);
        let [l, _] = sound.encode([0, 0]);
        assert_eq!((l & 0xf, l >> 30 & 1), (0x2, 1));
        for w in [l, r] {
            assert_eq!((w >> 4).count_ones() % 2, 0, "{w:08x}");
        }
    }

    #[test]
    fn the_codec_gets_signed_little_endian_stereo_without_hdmi_framing() {
        let mut sound = Sound {
            pcm: File::open("/dev/null").unwrap(), format: Format::S16, started: false,
            frame: 0, input: vec![], at: 0.0, out: Vec::new(),
        };
        for samples in [[i16::MIN, i16::MAX], [-1, 0], [0x1234, -0x1234]] { sound.append(samples); }
        assert_eq!(sound.out, [0x00, 0x80, 0xff, 0x7f, 0xff, 0xff, 0, 0, 0x34, 0x12, 0xcc, 0xed]);
        assert_eq!(sound.out.len() / sound.format.frame_bytes(), 3);
        let names = " 0 [vc4hdmi ]: vc4-hdmi\n 2 [audiocodec ]: sunxi-codec\n     another description\n";
        assert_eq!(cards(names), [(0, "vc4hdmi"), (2, "audiocodec")]);
    }
}
