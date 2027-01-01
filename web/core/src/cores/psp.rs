use super::{Clock, Core, buttons, rgb565};
use crate::pad::*;
use psp::{
    Psp, buttons as pad,
    host::{
        disc_fs::DiscFs,
        iso,
        memory_stick::{Stick, Storage},
        player::Player,
    },
};
use std::io::{Read, Seek};

use psp::console_crypto::{Error, Host};

// The browser owns one virtual PSP per Memory Stick. Supply host entropy
// and retain its identity across restarts just as the console host does.
struct Identity([u8; 16]);

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Identity")
    }
}

fn random(bytes: &mut [u8]) -> Result<(), Error> {
    #[cfg(target_arch = "wasm32")]
    {
        #[link(wasm_import_module = "sol")]
        unsafe extern "C" {
            fn fill_random(ptr: *mut u8, len: usize);
        }
        // The import fills this buffer synchronously and never retains its pointer.
        unsafe { fill_random(bytes.as_mut_ptr(), bytes.len()) };
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(bytes))
        .map_err(|e| Error::Backend(e.to_string()))
}

impl Host for Identity {
    fn fill_random(&mut self, out: &mut [u8]) -> Result<(), Error> {
        random(out)
    }
    fn per_console_key(&mut self) -> Result<[u8; 16], Error> {
        Ok(self.0)
    }
}

pub struct Portable {
    player: Player,
    stick: Stick,
    identity: [u8; 16],
    error: Option<String>,
    needs_clock: bool,
}

impl Portable {
    pub fn new(mut source: impl Read + Seek + std::fmt::Debug + 'static) -> Result<Self, String> {
        let program = iso::read_program(&mut source).map_err(|e| e.to_string())?;
        let mut psp = Psp::boot_elf(&program.bytes).map_err(|e| e.to_string())?;
        let mut identity = [0; 16];
        random(&mut identity).map_err(|e| e.to_string())?;
        psp.attach_console_crypto(Box::new(Identity(identity)))
            .map_err(|e| e.to_string())?;
        let stick = Stick::default();
        let disc = DiscFs::from_reader(source).map_err(|e| e.to_string())?;
        psp.attach_filesystem(Box::new(Storage {
            disc,
            stick: stick.clone(),
        }))?;
        Ok(Self {
            player: Player::new(psp)?,
            stick,
            identity,
            error: None,
            needs_clock: true,
        })
    }
}

impl Core for Portable {
    fn size(&self) -> (usize, usize) {
        (480, 272)
    }
    fn frame_hz(&self) -> f64 {
        60_000.0 / 1001.0
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        let held = pads[0];
        let map = [
            (SOUTH, pad::CROSS),
            (EAST, pad::CIRCLE),
            (WEST, pad::SQUARE),
            (NORTH, pad::TRIANGLE),
            (L1, pad::L),
            (R1, pad::R),
            (START, pad::START),
            (SELECT, pad::SELECT),
            (UP, pad::UP),
            (DOWN, pad::DOWN),
            (LEFT, pad::LEFT),
            (RIGHT, pad::RIGHT),
        ];
        let nub = [
            ((held >> 16) as u8) ^ 128,
            (((held >> 24) as i8).saturating_neg() as u8) ^ 128,
        ];
        if let Err(e) = self.player.run_frame(buttons(held, &map), nub.into()) {
            self.error = Some(e);
        } else if self.player.exited() {
            self.error = Some("PSP program exited".into());
        }
    }

    fn set_clock(&mut self, now: Clock) {
        if self.needs_clock {
            let offset = (now.local as i64 - now.utc as i64) / 60;
            self.error = self
                .player
                .psp
                .set_rtc(now.utc, offset as i32)
                .err()
                .map(String::from);
            self.needs_clock = false;
        }
    }

    fn picture(&self, out: &mut [u8]) {
        for (dst, &pixel) in out.chunks_exact_mut(4).zip(&self.player.picture) {
            dst.copy_from_slice(&rgb565(pixel));
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.player.sound, true)
    }
    fn sample_hz(&self) -> u32 {
        48_000
    }
    fn fault(&self) -> Option<String> {
        self.error.clone()
    }
    fn save_state(&self) -> Vec<u8> {
        self.player.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.player.load_state(data)?;
        self.error = None;
        self.needs_clock = false;
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        Some(self.stick.save(self.identity))
    }
    fn load_sram(&mut self, data: &[u8]) {
        self.error = self
            .stick
            .load(data)
            .and_then(|identity| {
                self.player
                    .psp
                    .attach_console_crypto(Box::new(Identity(identity)))
                    .map_err(|e| e.to_string())?;
                self.identity = identity;
                Ok(())
            })
            .err();
    }
}
