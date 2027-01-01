//! PS2 direct boot with the core's own EE kernel and IOP BIOS. The disc stays
//! attached for sector reads. Slot 1 is the profile's per-game save.
use std::path::Path;
use std::time::{Duration, Instant};

use ps2::{Ps2, StopReason, cdvd_hle, iop_sio2::buttons as pad, mc::CARD_BYTES};
use solui::input::{Action, PLAYERS};

use super::{Core, buttons};

pub struct PlayStation2 {
    machine: Ps2,
    size: (usize, usize),
    picture: Vec<u16>,
    sound: Vec<i16>,
    stopped: Option<Result<(), String>>,
    visible: bool,
    latched: [u16; 2],
}

impl PlayStation2 {
    pub fn new(path: &Path) -> Result<Self, String> {
        let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let (program, mut disc) = ps2::host::read_input(path, true).map_err(|e| fail(&e))?;
        let mut profile = cdvd_hle::DriveProfile::default();
        let name = if let Some(reader) = &mut disc {
            profile.disc_type = Some(cdvd_hle::infer_disc_type(reader.as_mut()).map_err(|e| fail(&e))?);
            profile.rtc = Some(cdvd_hle::rtc_from_unix(super::unix_time() as i64));
            format!("cdrom0:\\{}", program.source.replace('/', "\\"))
        } else {
            format!("host:{}", path.file_name().unwrap_or_default().to_string_lossy())
        };
        let mut machine =
            Ps2::boot_elf_with_drive_profile(&program.bytes, name.as_bytes(), profile).map_err(|e| fail(&e))?;
        if let Some(disc) = disc {
            machine.attach_disc(disc).map_err(|e| fail(&e))?;
        }
        let card = std::env::var("SOLHOST_PS2_CARD").as_deref() != Ok("0");
        Ok(Self::from_machine(machine, card))
    }

    fn from_machine(mut machine: Ps2, card: bool) -> Self {
        if card {
            machine.connect_memcard(0);
        }
        Self {
            machine,
            size: (640, 448),
            picture: vec![0; 640 * 448],
            sound: Vec::new(),
            stopped: None,
            visible: false,
            latched: [0; 2],
        }
    }

    fn input(&mut self, pads: [u32; PLAYERS]) {
        use Action::*;
        let map = [
            (Accept, pad::CROSS),
            (Back, pad::CIRCLE),
            (X, pad::SQUARE),
            (Y, pad::TRIANGLE),
            (PrevTab, pad::L1),
            (NextTab, pad::R1),
            (PrevPage, pad::L2),
            (NextPage, pad::R2),
            (View, pad::SELECT),
            (Menu, pad::START),
            (Up, pad::UP),
            (Down, pad::DOWN),
            (Left, pad::LEFT),
            (Right, pad::RIGHT),
        ];
        // Even a short tap between two slow fields must reach the game's next pad poll.
        for (port, held) in self.latched.iter_mut().enumerate() {
            *held |= buttons(pads[port], &map);
            self.machine.set_pad_buttons(port as u8, !*held);
        }
    }

    fn finish_field(&mut self) {
        self.latched.fill(0);
        self.sound.clear();
        self.sound.extend(self.machine.drain_audio().into_iter().flatten());
        self.scanout();
    }

    fn scanout(&mut self) {
        // The game can turn both circuits off while it changes modes.
        let Ok(frame) = self.machine.frame() else {
            self.picture.fill(0);
            return;
        };
        if frame.pixels.is_empty() {
            return;
        }
        self.size = (frame.width as usize, frame.height as usize);
        self.picture.resize(frame.pixels.len(), 0);
        for (out, pixel) in self.picture.iter_mut().zip(frame.pixels) {
            *out = ((pixel & 0xf8) << 8 | (pixel >> 5) & 0x7e0 | (pixel >> 19) & 0x1f) as u16;
        }
        self.visible |= self.picture.iter().any(|&p| p != 0);
    }
}

impl Core for PlayStation2 {
    fn frame_hz(&self) -> u32 {
        match self.machine.video_timing().mode().map(|mode| mode.standard) {
            Some(ps2::video_timing::VideoStandard::Pal) => 50,
            _ => 60,
        }
    }

    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn aspect(&self) -> f64 {
        4.0 * self.size.1 as f64 / (3.0 * self.size.0 as f64)
    }

    fn lettered(&self) -> bool {
        false
    }

    fn takes_stick(&self) -> bool {
        true
    }

    fn set_players(&mut self, players: usize) {
        if players > 1 {
            self.machine.connect_pad(1);
        } else {
            self.machine.disconnect_pad(1);
            self.latched[1] = 0;
        }
    }

    fn sticks(&mut self, left: [(f32, f32); PLAYERS], right: [(f32, f32); PLAYERS]) {
        let axis = |v: f32| ((v.clamp(-1.0, 1.0) + 1.0) * 127.5).round() as u8;
        let stick = |(x, y)| (axis(x), axis(y));
        for n in 0..2 {
            self.machine.set_pad_sticks(n as u8, stick(left[n]), stick(right[n]));
        }
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    fn run_frame_players(&mut self, pads: [u32; PLAYERS]) {
        while !self.run_slice(pads) {}
    }

    fn run_slice(&mut self, pads: [u32; PLAYERS]) -> bool {
        self.input(pads);
        let field = self.machine.video_timing().fields();
        let start = Instant::now();
        while self.stopped.is_none() {
            // Stop on the vertical edge itself, even when a game switches between PAL and NTSC.
            let clocks = self
                .machine
                .video_timing()
                .next_event_clocks()
                .unwrap_or(4096)
                .min(4096);
            self.stopped = match self.machine.run(clocks).map(|result| result.reason) {
                Ok(StopReason::BudgetExhausted) => None,
                Ok(StopReason::Exited { status: 0 }) => Some(Ok(())),
                Ok(reason) => Some(Err(format!(
                    "PS2 stopped at {:#010x}: {reason:?}",
                    self.machine.cpu().pc
                ))),
                Err(e) => Some(Err(format!("PS2 stopped at {:#010x}: {e}", self.machine.cpu().pc))),
            };
            if self.machine.video_timing().fields() != field {
                self.finish_field();
                return true;
            }
            if start.elapsed() >= Duration::from_millis(40) {
                return false;
            }
        }
        true
    }

    fn startup_note(&self) -> Option<String> {
        (!self.visible).then(|| {
            let label = if solui::model::english() {
                "Starting PS2"
            } else {
                "Uruchamianie PS2"
            };
            let steps = self.machine.instructions();
            format!("{label} · EE {}.{:02} M", steps / 1_000_000, steps / 10_000 % 100)
        })
    }

    fn outcome(&self) -> Option<Result<(), String>> {
        self.stopped.clone()
    }

    fn picture(&self, out: &mut [u16]) {
        out.copy_from_slice(&self.picture);
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.sound, true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.machine.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.machine.load_state(data)?;
        self.stopped = None;
        self.latched.fill(0);
        self.sound.clear();
        self.picture.fill(0);
        self.visible = false;
        self.scanout();
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        Some(self.machine.memory().iop_hardware.sio2.card(0)?.image()?.to_vec())
    }

    fn load_sram(&mut self, data: &[u8]) {
        let _ = self.try_load_sram(data);
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        // A boot with the slot empty leaves the profile's image untouched,
        // even if the image would normally be set aside as invalid.
        if self.machine.memory().iop_hardware.sio2.card(0).is_some_and(|card| !card.is_present()) {
            return Ok(());
        }
        if data.len() == CARD_BYTES && self.machine.connect_memcard_image(0, data.to_vec()) {
            Ok(())
        } else {
            Err(format!(
                "PS2 memory card needs {CARD_BYTES} bytes, found {}",
                data.len()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_rate_follows_the_live_gs_standard() {
        let mut core = PlayStation2::from_machine(Ps2::new(0), false);
        assert_eq!(core.frame_hz(), 60);
        for (cmod, expected) in [(3, 50), (2, 60)] {
            core.machine.memory_mut().write_u64(0x1200_0010, cmod << 13).unwrap();
            core.machine.advance_clocks(1).unwrap();
            assert_eq!(core.frame_hz(), expected);
        }
    }

    #[test]
    fn both_ports_take_buttons_and_sticks_and_a_short_press_lasts_until_the_field() {
        let mut core = PlayStation2::from_machine(Ps2::new(0), true);
        core.set_players(2);
        core.sticks([(-1.0, 0.0); PLAYERS], [(1.0, -0.5); PLAYERS]);
        core.input([Action::Accept.bit() | Action::Menu.bit(), Action::Back.bit(), 0, 0]);
        core.input([0; PLAYERS]);
        let [one, two] = core.machine.memory().iop_hardware.sio2.pads();
        assert_eq!(one.buttons, !(pad::CROSS | pad::START));
        assert_eq!(two.buttons, !pad::CIRCLE);
        assert!(two.connected);
        assert_eq!(one.left_stick, (0, 128));
        assert_eq!(two.right_stick, (255, 64));
        core.finish_field();
        core.set_players(1);
        core.input([0; PLAYERS]);
        let [one, two] = core.machine.memory().iop_hardware.sio2.pads();
        assert_eq!(one.buttons, 0xffff);
        assert!(!two.connected);
    }

    #[test]
    fn a_card_round_trip_keeps_native_files_and_refuses_a_truncated_image() {
        let mut core = PlayStation2::from_machine(Ps2::new(0), true);
        let [card, _] = core.machine.memory_mut().iop_hardware.sio2.cards_mut();
        let mut save = card.mc_open(b"score", true, true).unwrap();
        card.mc_write(&mut save, 0, b"42").unwrap();
        let bytes = core.sram().unwrap();
        assert_eq!(bytes.len(), CARD_BYTES);
        drop(core);
        let mut restored = PlayStation2::from_machine(Ps2::new(0), true);
        restored.try_load_sram(&bytes).unwrap();
        assert!(restored.try_load_sram(&bytes[1..]).is_err());
        let [card, _] = restored.machine.memory_mut().iop_hardware.sio2.cards_mut();
        let save = card.mc_open(b"score", false, false).unwrap();
        assert_eq!(card.mc_read(&save, 0, 2), b"42");
    }

    #[test]
    fn a_state_restores_the_card_and_clears_the_previous_stop() {
        let mut source = PlayStation2::from_machine(Ps2::new(0), true);
        let mut card = source.sram().unwrap();
        card[1000] = 45;
        source.try_load_sram(&card).unwrap();
        let data = source.save_state();
        drop(source);
        let mut target = PlayStation2::from_machine(Ps2::new(0), true);
        assert!(target.supports_states() && target.state_has_sram());
        target.stopped = Some(Ok(()));
        target.sound.push(42);
        assert!(target.load_state(&data[..data.len() / 2]).is_err());
        assert_eq!(target.outcome(), Some(Ok(())));
        target.load_state(&data).unwrap();
        assert_eq!(target.outcome(), None);
        assert!(target.sound.is_empty());
        assert_eq!(target.sram(), Some(card));
    }

    #[test]
    fn booting_with_an_empty_slot_ignores_the_profile_card() {
        let mut core = PlayStation2::from_machine(Ps2::new(0), false);
        core.try_load_sram(&ps2::mc::formatted_image()).unwrap();
        core.try_load_sram(b"incomplete").unwrap();
        assert!(core.sram().is_none());
    }

    #[test]
    fn an_unhandled_trap_ends_the_session() {
        let mut machine = Ps2::new(0x1000);
        machine.memory_mut().write_u32(0x1000, 13).unwrap();
        let mut core = PlayStation2::from_machine(machine, true);
        assert!(core.run_slice([0; PLAYERS]));
        assert!(core.outcome().unwrap().unwrap_err().contains("Break"));
    }
}
