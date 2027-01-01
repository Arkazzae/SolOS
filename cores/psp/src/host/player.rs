//! Frame boundaries shared by the console and browser. A snapshot includes
//! the dialog, the last displayed image and the exact position in the mixer.
//! The caller owns the disc and the Memory Stick through the attached filesystem.
use crate::{Psp, StopReason, codecs::Codecs, host::dialogs::Dialogs};
use savestate::snapshot::{decode, encode};
use std::collections::VecDeque;

const FORMAT: &[u8; 8] = b"SOLPLY01";
pub const FRAME_US: f64 = 1_001_000.0 / 60.0;
const FRAME_BUDGET: u64 = 20_000_000;
const QUEUE_LIMIT: usize = 12_000;
const PIXELS: usize = 480 * 272;

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Playback {
    until: f64,
    frames: u64,
    queued: VecDeque<[i16; 2]>,
    dialogs: Dialogs,
}

pub struct Player {
    pub psp: Psp,
    pub picture: Vec<u16>,
    pub sound: Vec<i16>,
    playback: Playback,
    exited: bool,
}

impl Player {
    /// Pass a freshly booted PSP with media and clock already attached.
    pub fn new(mut psp: Psp) -> Result<Self, String> {
        psp.attach_atrac_decoder(Box::new(Codecs)).map_err(|e| e.to_string())?;
        psp.attach_mp3_decoder(Box::new(Codecs)).map_err(|e| e.to_string())?;
        psp.attach_mpeg_decoder(Box::new(Codecs)).map_err(|e| e.to_string())?;
        psp.set_pause_for_dialogs(false);
        Ok(Self {
            psp,
            picture: vec![0; PIXELS],
            sound: Vec::new(),
            playback: Playback::default(),
            exited: false,
        })
    }

    pub fn exited(&self) -> bool {
        self.exited
    }

    /// The buttons are crate::buttons. The nub is centred on (128, 128).
    pub fn run_frame(&mut self, held: u32, nub: (u8, u8)) -> Result<(), String> {
        self.sound.clear();
        if self.exited {
            return Ok(());
        }
        let play = &mut self.playback;
        self.psp.set_input(held, nub.0, nub.1);
        play.dialogs.update(&mut self.psp, held).map_err(|e| format!("PSP dialog: {e}"))?;
        play.until += FRAME_US;
        let result = self.psp.run_until(play.until as u64, FRAME_BUDGET)
            .map_err(|e| format!("PSP stopped: {e}"))?;
        match result.reason {
            StopReason::BudgetExhausted => {}
            StopReason::Exited { status: 0 } => {
                self.exited = true;
                return Ok(());
            }
            reason => return Err(format!("PSP stopped at {:#010x}: {reason:?}", self.psp.cpu().pc)),
        }

        // Hand off exactly 800 or 801 stereo samples. Retain at most a quarter
        // second of queued audio so a burst cannot grow into a long delay.
        play.queued.extend(self.psp.drain_audio(48_000));
        let excess = play.queued.len().saturating_sub(QUEUE_LIMIT);
        play.queued.drain(..excess);
        let due = |frames: u64| (frames as f64 * FRAME_US * 0.048) as u64;
        let handed = due(play.frames);
        play.frames += 1;
        for _ in handed..due(play.frames) {
            self.sound.extend(play.queued.pop_front().unwrap_or([0; 2]));
        }

        // The GE detaches a failed GPU so the next frame can use software.
        if let Err(e) = self.scanout() {
            eprintln!("PSP picture: {e}");
        }
        Ok(())
    }

    fn scanout(&mut self) -> Result<(), crate::ge::GeError> {
        if !self.playback.dialogs.showing() {
            self.psp.frame_rgb565(&mut self.picture)?;
        } else if let Some(mut frame) = self.psp.frame()?
            && frame.width == 480 && frame.height == 272
        {
            self.playback.dialogs.composite(&mut frame);
            for (o, p) in self.picture.iter_mut().zip(frame.rgba.chunks_exact(4)) {
                *o = (u16::from(p[0]) >> 3) << 11 | (u16::from(p[1]) >> 2) << 5 | u16::from(p[2]) >> 3;
            }
        }
        Ok(())
    }

    pub fn save_state(&self) -> Vec<u8> {
        encode(FORMAT, &(&self.psp, &self.playback, &self.picture))
    }

    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let (machine, playback, picture): (Psp, Playback, Vec<u16>) = decode(FORMAT, data)?;
        if picture.len() != PIXELS || playback.queued.len() > QUEUE_LIMIT
            || !playback.until.is_finite() || playback.until < 0.0 || playback.frames == u64::MAX
        {
            return Err("invalid PSP playback state".into());
        }
        self.psp.restore(machine)?;
        self.playback = playback;
        self.picture = picture;
        self.sound.clear();
        self.exited = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{io, kernel::Kernel, memory::USER_BASE};

    #[derive(Debug)]
    struct Stick(u8);

    impl io::FileSystem for Stick {
        fn stat(&mut self, _: &str) -> Result<io::FileInfo, u32> {
            Ok(io::FileInfo { size: 1, is_directory: false })
        }

        fn read(&mut self, _: &str, _: u64, bytes: &mut [u8]) -> Result<usize, u32> {
            bytes[0] = self.0;
            Ok(1)
        }
    }

    fn session(current_save: u8) -> Player {
        let mut machine = Psp::new(USER_BASE);
        let mut kernel = Kernel::boot(&mut machine.cpu, &mut machine.memory, &[], 0).unwrap();
        // Keep this test independent of interpreter speed.
        kernel.clock_us = 100_000;
        machine.kernel = Some(kernel);
        machine.attach_filesystem(Box::new(Stick(current_save))).unwrap();
        Player::new(machine).unwrap()
    }

    #[test]
    fn a_fresh_session_recovers_the_lcd_and_mixer_but_keeps_its_live_stick() {
        let mut game = session(1);
        game.run_frame(0, (128, 128)).unwrap();
        game.picture[19] = 0x5678;
        game.playback.queued.push_front([2222, -1111]);
        let state = game.save_state();
        game.run_frame(0, (128, 128)).unwrap();
        let mut resumed = session(2);
        resumed.load_state(&state).unwrap();
        assert_eq!(resumed.picture[19], 0x5678);
        assert!(resumed.sound.is_empty());
        resumed.run_frame(0, (128, 128)).unwrap();
        assert_eq!(&resumed.sound[..2], &[2222, -1111]);
        assert_eq!(game.sound, resumed.sound);
        let io = &mut resumed.psp.kernel.as_mut().unwrap().io;
        let mut saved = [0];
        io.filesystem_mut().unwrap().read("ms0:/game", 0, &mut saved).unwrap();
        assert_eq!(saved, [2]);
    }
}
