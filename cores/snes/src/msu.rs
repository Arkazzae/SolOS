//! MSU-1 revision 2. See https://zumi.neocities.org/stuff/msu1_notes/.
//! Media reads finish synchronously, so neither busy flag needs a delay.
//! The SNES sees only the eight ports and a stereo signal mixed with the APU.

use crate::Snes;
use savestate::{BadState, State, state};
use std::sync::Arc;

/// One immutable MSU data or track file. Reads are positional so machine
/// clones and restored snapshots never share a mutable file cursor.
pub trait MsuReader: Send + Sync {
    fn byte_len(&self) -> u64;
    /// Return true if the entire requested range was read.
    fn read_at(&self, offset: u64, out: &mut [u8]) -> bool;
}

/// Host-supplied media. The data file may be empty. Audio files are
/// requested only on selection or when restoring a selected track.
pub trait MsuMedia: Send + Sync {
    fn data(&self) -> &dyn MsuReader;
    fn track(&self, number: u16) -> Option<Arc<dyn MsuReader>>;
}

impl Snes {
    /// Attach MSU-1 media before loading a state or running the game.
    pub fn set_msu1(&mut self, device: Option<Msu1>) {
        self.bus.msu = device.map(Box::new);
    }
}

// One small read-ahead window per stream, including for files larger than
// the address space of the handheld. Only the logical positions are saved.
#[derive(Clone, Default)]
struct Window {
    offset: u64,
    bytes: Vec<u8>,
}

impl Window {
    fn cached(&self, offset: u64) -> Option<&[u8]> {
        self.bytes
            .get(usize::try_from(offset.checked_sub(self.offset)?).ok()?..)
    }

    fn fetch<const N: usize>(&mut self, reader: &dyn MsuReader, offset: u64) -> Option<[u8; N]> {
        if let Some(bytes) = self.cached(offset).and_then(|b| b.get(..N)) {
            return bytes.try_into().ok();
        }
        let size = reader.byte_len().saturating_sub(offset).min(16 * 1024) as usize;
        if size < N {
            return None;
        }
        self.offset = offset;
        self.bytes.resize(size, 0);
        if !reader.read_at(offset, &mut self.bytes) {
            self.bytes.clear();
            return None;
        }
        self.bytes[..N].try_into().ok()
    }
}

#[derive(Clone)]
struct Track {
    reader: Arc<dyn MsuReader>,
    window: Window,
    frames: u32,
    start_loop: u32,
}

impl Track {
    fn open(reader: Arc<dyn MsuReader>) -> Option<Self> {
        let bytes = reader.byte_len().checked_sub(8)?;
        if bytes == 0 || bytes % 4 != 0 {
            return None;
        }
        let frames = u32::try_from(bytes / 4).ok()?;
        let mut window = Window::default();
        let header = window.fetch::<8>(reader.as_ref(), 0)?;
        if &header[..4] != b"MSU1" {
            return None;
        }
        let point = u32::from_le_bytes(header[4..].try_into().unwrap());
        let start_loop = if point < frames { point } else { 0 };
        Some(Self {
            reader,
            window,
            frames,
            start_loop,
        })
    }

    fn sample(&mut self, index: u32) -> Option<[i16; 2]> {
        let [a, b, c, d] = self
            .window
            .fetch(self.reader.as_ref(), 8 + u64::from(index) * 4)?;
        Some([i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])])
    }
}

#[derive(Clone, Default)]
struct Position {
    frame: u32,
    phase: u16,
}
state!(Position { frame, phase });

#[derive(Clone, Default)]
struct Registers {
    seek: [u8; 4],
    address: u32,
    select: [u8; 2],
    selected: Option<u16>,
    position: Position,
    resume: Option<(u16, Position)>,
    volume: u8,
    playing: bool,
    repeat: bool,
    error: bool,
}
state!(Registers {
    seek,
    address,
    select,
    selected,
    position,
    resume,
    volume,
    playing,
    repeat,
    error
});

/// Read-only 32-bit data stream and a single 44.1 kHz PCM player.
#[derive(Clone)]
pub struct Msu1 {
    media: Arc<dyn MsuMedia>,
    data: Window,
    track: Option<Track>,
    regs: Registers,
}

impl State for Msu1 {
    fn save(&self, out: &mut Vec<u8>) {
        self.regs.save(out);
        self.media.data().byte_len().save(out);
        if let Some(track) = &self.track {
            (track.frames, track.start_loop).save(out);
        }
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        let mut regs = Registers::default();
        regs.load(input)?;
        let mut size = 0u64;
        size.load(input)?;
        if size != self.media.data().byte_len()
            || regs.position.phase >= PHASES
            || regs.resume.as_ref().is_some_and(|(_, p)| p.phase >= PHASES)
        {
            return Err(BadState);
        }
        let track = if let Some(number) = regs.selected {
            let mut shape = (0u32, 0u32);
            shape.load(input)?;
            let track = self
                .media
                .track(number)
                .and_then(Track::open)
                .ok_or(BadState)?;
            if regs.error
                || shape != (track.frames, track.start_loop)
                || regs.position.frame >= track.frames
            {
                return Err(BadState);
            }
            Some(track)
        } else {
            if regs.playing || regs.repeat || regs.position.frame != 0 || regs.position.phase != 0 {
                return Err(BadState);
            }
            None
        };
        self.regs = regs;
        self.track = track;
        Ok(())
    }
}

// Exactly 441 input frames per 320 stereo frames from the DSP.
const STEP: u16 = 441;
const PHASES: u16 = (crate::SAMPLE_HZ / 100) as u16;

impl Msu1 {
    pub fn new(media: impl MsuMedia + 'static) -> Self {
        Self {
            media: Arc::new(media),
            data: Window::default(),
            track: None,
            regs: Registers::default(),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.track = None;
        self.regs = Registers::default();
    }

    pub(crate) fn peek(&self, port: u16) -> u8 {
        match port {
            0x2000 => {
                let r = &self.regs;
                2 | u8::from(r.error) << 3 | u8::from(r.playing) << 4 | u8::from(r.repeat) << 5
            }
            0x2001 => {
                let pos = u64::from(self.regs.address);
                if let Some(&v) = self.data.cached(pos).and_then(|b| b.first()) {
                    return v;
                }
                let mut byte = [0];
                let data = self.media.data();
                if pos < data.byte_len() && data.read_at(pos, &mut byte) {
                    byte[0]
                } else {
                    0
                }
            }
            _ => b"S-MSU1"[usize::from(port - 0x2002)],
        }
    }

    pub(crate) fn read(&mut self, port: u16) -> u8 {
        if port != 0x2001 {
            return self.peek(port);
        }
        let address = self.regs.address;
        if let Some([byte]) = self.data.fetch(self.media.data(), u64::from(address)) {
            self.regs.address = address.wrapping_add(1);
            byte
        } else {
            0
        }
    }

    pub(crate) fn write(&mut self, port: u16, value: u8) {
        let r = &mut self.regs;
        match port {
            0x2000..=0x2003 => {
                r.seek[usize::from(port & 3)] = value;
                if port == 0x2003 {
                    r.address = u32::from_le_bytes(r.seek);
                }
            }
            0x2004 => r.select[0] = value,
            0x2005 => {
                r.select[1] = value;
                let number = u16::from_le_bytes(r.select);
                r.playing = false;
                r.repeat = false;
                r.position = Position::default();
                self.track = self.media.track(number).and_then(Track::open);
                r.selected = self.track.as_ref().map(|_| number);
                r.error = self.track.is_none();
                if let Some(track) = &self.track
                    && let Some((saved, p)) = &r.resume
                    && *saved == number
                {
                    if p.frame < track.frames {
                        r.position = p.clone();
                    }
                    r.resume = None;
                }
            }
            0x2006 => r.volume = value,
            0x2007 if self.track.is_some() => {
                r.playing = value & 1 != 0;
                r.repeat = value & 2 != 0;
                // Revision 2 has one bookmark. Stopping with bit 2 set
                // keeps this position through a switch to another track.
                if !r.playing && value & 4 != 0 {
                    r.resume = r.selected.map(|n| (n, r.position.clone()));
                }
            }
            _ => {}
        }
    }

    /// Interpolate between adjacent source frames, including across a loop.
    /// Keep the fractional cursor on pause, across frames and on Quick Resume.
    pub(crate) fn mix(&mut self, pcm: &mut [i16]) {
        let r = &mut self.regs;
        if !r.playing {
            return;
        }
        let Some(track) = &mut self.track else { return };
        let p = &mut r.position;
        for pair in pcm.chunks_exact_mut(2) {
            let next = if p.frame + 1 < track.frames {
                p.frame + 1
            } else if r.repeat {
                track.start_loop
            } else {
                p.frame
            };
            let (Some(a), Some(b)) = (track.sample(p.frame), track.sample(next)) else {
                self.track = None;
                r.selected = None;
                r.playing = false;
                r.repeat = false;
                r.error = true;
                r.position = Position::default();
                return;
            };
            for i in 0..2 {
                let sample = (i32::from(a[i]) * i32::from(PHASES - p.phase)
                    + i32::from(b[i]) * i32::from(p.phase))
                    / i32::from(PHASES);
                let mixed = i32::from(pair[i]) + sample * i32::from(r.volume) / 255;
                pair[i] = mixed.clamp(-32768, 32767) as i16;
            }
            p.phase += STEP;
            let advance = u32::from(p.phase / PHASES);
            p.phase %= PHASES;
            let remaining = track.frames - p.frame;
            if advance < remaining {
                p.frame += advance;
            } else if r.repeat {
                p.frame =
                    track.start_loop + (advance - remaining) % (track.frames - track.start_loop);
            } else {
                r.playing = false;
                *p = Position::default();
                return;
            }
        }
    }
}

#[cfg(test)]
#[path = "msu_tests.rs"]
mod tests;
