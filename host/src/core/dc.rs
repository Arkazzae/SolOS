//! Dreamcast GD-ROM, four Maple ports and a per-game VMU in A1.
use std::path::Path;
use std::time::{Duration, Instant};

use dreamcast::{Dreamcast, Stop, maple};
use solui::input::{Action, PLAYERS};

use super::{Core, buttons};

#[path = "../../../cores/dreamcast/play.rs"]
mod play;

pub struct Player {
    dc: Dreamcast,
    size: (usize, usize),
    pixels: Vec<u16>,
    sound: Vec<i16>,
    stopped: Option<Result<(), String>>,
    visible: bool,
    card_loaded: bool,
    triggers: [(u8, u8); PLAYERS],
}

impl Player {
    pub fn new(path: &Path) -> Result<Self, String> {
        Ok(Self::from_machine(play::open(path)?))
    }

    fn from_machine(dc: Dreamcast) -> Self {
        Self {
            dc,
            size: (640, 480),
            pixels: vec![0; 640 * 480],
            sound: Vec::new(),
            stopped: None,
            visible: false,
            card_loaded: false,
            triggers: [(0, 0); PLAYERS],
        }
    }

    fn input(&mut self, pads: [u32; PLAYERS]) {
        use Action::*;
        for ((pad, held), (lt, rt)) in self.dc.m.pads.iter_mut().zip(pads).zip(self.triggers) {
            // Keep taps seen during a partial frame until the game polls Maple.
            pad.buttons |= buttons::<u16>(
                held,
                &[
                    (Accept, maple::A),
                    (Back, maple::B),
                    (X, maple::X),
                    (Y, maple::Y),
                    (Menu, maple::START),
                    (Up, maple::UP),
                    (Down, maple::DOWN),
                    (Left, maple::LEFT),
                    (Right, maple::RIGHT),
                ],
            );
            // The input layer also presents an analog trigger as a button.
            // Keep its travel and allow a shoulder button to press it fully.
            let travel = |axis, page: Action, tab: Action| {
                if held & tab.bit() != 0 || (axis == 0 && held & page.bit() != 0) { 255 } else { axis }
            };
            pad.left_trigger = pad.left_trigger.max(travel(lt, PrevPage, PrevTab));
            pad.right_trigger = pad.right_trigger.max(travel(rt, NextPage, NextTab));
        }
    }

    fn finish_frame(&mut self) {
        let m = &mut self.dc.m;
        for pad in &mut m.pads {
            pad.buttons = 0;
            pad.left_trigger = 0;
            pad.right_trigger = 0;
        }
        self.sound.clear();
        std::mem::swap(&mut self.sound, &mut m.aica.s.audio);
        // Before the game sets up video, keep a blank screen at the initial size.
        if let Some(size) = m.scan_rgb565(&mut self.pixels) {
            self.size = size;
            self.visible |= self.pixels.iter().any(|&p| p != 0);
        }
    }
}

impl Core for Player {
    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn aspect(&self) -> f64 {
        4.0 * self.size.1 as f64 / (3.0 * self.size.0 as f64)
    }

    fn square_aspect(&self) -> f64 {
        1.0
    }

    fn frame_hz(&self) -> u32 {
        self.dc.m.holly.frame_hz()
    }

    fn lettered(&self) -> bool {
        false
    }

    fn set_players(&mut self, players: usize) {
        for (i, pad) in self.dc.m.pads.iter_mut().enumerate() {
            pad.connected = i < players.max(1);
        }
    }

    fn triggers(&mut self, at: [(u8, u8); PLAYERS]) {
        self.triggers = at;
    }

    fn takes_stick(&self) -> bool {
        true
    }

    fn sticks(&mut self, left: [(f32, f32); PLAYERS], _: [(f32, f32); PLAYERS]) {
        let axis = |v: f32| (128.0 + v * 128.0).round() as u8;
        for (pad, (x, y)) in self.dc.m.pads.iter_mut().zip(left) {
            pad.stick = [axis(x), axis(y)];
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
        let start = Instant::now();
        let frame = self.dc.m.holly.frames;
        while self.stopped.is_none() {
            match self.dc.run_until_refresh(250_000) {
                Stop::Budget => {
                    if self.dc.m.holly.frames != frame {
                        self.finish_frame();
                        return true;
                    }
                    if start.elapsed() >= Duration::from_millis(32) {
                        return false;
                    }
                }
                Stop::System(_) => self.stopped = Some(Ok(())),
                Stop::Exception { expevt, spc, tea, .. } => {
                    self.stopped = Some(Err(format!(
                        "SH-4 exception {expevt:#x} at {spc:#010x}, TEA {tea:#010x}"
                    )));
                }
            }
        }
        true
    }

    fn startup_note(&self) -> Option<String> {
        (!self.visible).then(|| format!("Dreamcast · SH-4 {} M", self.dc.m.cycles / 1_000_000))
    }

    fn outcome(&self) -> Option<Result<(), String>> {
        self.stopped.clone()
    }

    fn picture(&self, out: &mut [u16]) {
        out.copy_from_slice(&self.pixels);
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.sound, true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.dc.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.dc.load_state(data).map_err(|_| "invalid Dreamcast save state".to_owned())?;
        self.stopped = None;
        self.sound.clear();
        self.card_loaded = true;
        self.size = self.dc.m.scan_rgb565(&mut self.pixels).unwrap_or_else(|| {
            self.pixels = vec![0; 640 * 480];
            (640, 480)
        });
        self.visible = self.pixels.iter().any(|&p| p != 0);
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.dc.m.vmus[0].as_ref().filter(|v| self.card_loaded || v.dirty).map(|v| v.data.clone())
    }

    fn load_sram(&mut self, data: &[u8]) {
        let _ = self.try_load_sram(data);
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        let card = self.dc.m.vmus[0].as_mut().ok_or("missing Dreamcast VMU in A1")?;
        if data.len() != card.data.len() {
            return Err(format!("expected a 128 KiB VMU, got {} bytes", data.len()));
        }
        card.data.copy_from_slice(data);
        card.dirty = false;
        self.card_loaded = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    #[test]
    fn four_ports_have_independent_sticks_and_latched_buttons() {
        let mut p = Player::from_machine(play::machine());
        p.set_players(3);
        p.sticks(
            [(-1.0, 0.0), (0.25, 1.0), (0.0, 0.0), (0.0, 0.0)],
            [(0.0, 0.0); PLAYERS],
        );
        p.triggers([(0, 137), (0, 0), (0, 0), (0, 0)]);
        p.input([Accept.bit() | NextPage.bit(), Left.bit(), Menu.bit(), 0]);
        p.input([X.bit(), PrevTab.bit(), 0, 0]);
        let pads = p.dc.m.pads;
        assert_eq!(pads.map(|p| p.connected), [true, true, true, false]);
        assert_eq!(pads[0].stick, [0, 128]);
        assert_eq!(pads[1].stick, [160, 255]);
        assert_eq!(pads[0].buttons, maple::A | maple::X);
        assert_eq!(pads[0].right_trigger, 137);
        assert_eq!(pads[1].left_trigger, 255);
        assert_eq!(pads[1].buttons, maple::LEFT);
        assert_eq!(pads[2].buttons, maple::START);
        p.finish_frame();
        assert_eq!(p.dc.m.pads[0].buttons, 0);
        assert_eq!(p.dc.m.pads[0].right_trigger, 0);
    }

    #[test]
    fn keeps_vmu_bytes_and_rejects_truncated_imports() {
        let mut p = Player::from_machine(play::machine());
        assert!(p.sram().is_none());
        let mut card = maple::Vmu::formatted().data;
        card[1000] = 45;
        p.try_load_sram(&card).unwrap();
        assert!(p.try_load_sram(&card[..65536]).is_err());
        assert_eq!(p.sram(), Some(card));
    }

    #[test]
    fn states_restore_the_vmu_across_launches() {
        let mut p = Player::from_machine(play::machine());
        assert!(p.supports_states());
        assert!(p.state_has_sram());
        assert!(!p.dc.m.async_render);
        let mut card = maple::Vmu::formatted().data;
        card[1000] = 45;
        p.try_load_sram(&card).unwrap();
        let state = p.save_state();
        let mut resumed = Player::from_machine(play::machine());
        resumed.sound.push(42);
        resumed.load_state(&state).unwrap();
        assert!(resumed.sound.is_empty());
        assert!(!resumed.dc.m.async_render);
        assert!(resumed.load_state(&state[..state.len() / 2]).is_err());
        assert_eq!(resumed.sram(), Some(card));
    }

    #[test]
    #[ignore = "requires SOL_DC_DISCS/crazy-taxi.chd (USA), run in release mode"]
    fn crazy_taxi_arcade() {
        drive("crazy-taxi", 23, 2100, |frame| {
            let mut pad = 0;
            if (180..=1320).contains(&frame) && frame % 60 < 18 {
                pad |= Accept.bit();
            }
            if (750..=1020).contains(&frame) && (30..48).contains(&(frame % 60)) {
                pad |= Menu.bit();
            }
            if frame >= 1380 {
                pad |= NextPage.bit();
            }
            let steer = if (1750..1770).contains(&frame) { 0.33 } else { 0.0 };
            (pad, steer)
        });
    }

    #[test]
    #[ignore = "requires SOL_DC_DISCS/crazy-taxi-2.chd (USA), run in release mode"]
    fn crazy_taxi_2_around_apple() {
        drive("crazy-taxi-2", 20, 2220, |frame| {
            // Select A1, move from No to Yes, then choose Around Apple,
            // Play by Normal Rules and the first driver.
            let mut pad = 0;
            if (60..=1936).contains(&frame) && frame % 60 < 16 {
                pad |= Accept.bit();
            }
            if (225..248).contains(&frame) {
                pad |= Up.bit();
            }
            if (925..=1481).contains(&frame) && (25..42).contains(&(frame % 60)) {
                pad |= Menu.bit();
            }
            if (1980..2034).contains(&frame) {
                pad |= Back.bit();
            }
            if frame >= 1980 {
                pad |= NextPage.bit();
            }
            let steer = if (2300..2320).contains(&frame) { 0.25 } else { 0.0 };
            (pad, steer)
        });
    }

    fn drive(game: &str, blocks: usize, start: usize, input: impl Fn(usize) -> (u32, f32)) {
        let path = Path::new(&std::env::var_os("SOL_DC_DISCS").unwrap()).join(format!("{game}.chd"));
        let mut player = Player::new(&path).unwrap();
        let mut started = Instant::now();
        let mut changes = 0;
        let mut last = Vec::new();
        let mut peak = 0;
        let mut driving = None;
        for frame in 1..=start + 1200 {
            let (pad, steer) = input(frame);
            player.sticks([(steer, 0.0); PLAYERS], [(0.0, 0.0); PLAYERS]);
            player.run_frame(pad);
            assert_eq!(player.outcome(), None);
            if frame == start {
                driving = Some(Instant::now());
            }
            if frame > start {
                assert_eq!(player.size(), (640, 480));
                if player.pixels != last {
                    changes += 1;
                    last.clone_from(&player.pixels);
                }
                for v in player.audio().0 {
                    peak = peak.max(v.unsigned_abs());
                }
            }
            if frame % 120 == 0 {
                let dc = &player.dc;
                eprintln!(
                    "{frame} in {:.3}s pc {:08x}, {}M idle, {} renders, peak {peak}",
                    started.elapsed().as_secs_f64(),
                    dc.cpu.pc,
                    dc.idle_cycles / 1_000_000,
                    dc.m.renders
                );
                eprintln!(
                    "render work {:?}, wait {:?}, audio {:?}",
                    dc.m.time_render_work, dc.m.time_render, dc.m.time_aica
                );
                started = Instant::now();
                if let Some(dir) = std::env::var_os("SOL_DC_CAPTURE") {
                    let picture = crate::saves::Frame {
                        pixels: &player.pixels,
                        size: player.size(),
                    };
                    std::fs::write(
                        Path::new(&dir).join(format!("{game}-{frame:04}.ppm")),
                        crate::saves::ppm(&picture, 0),
                    )
                    .unwrap();
                }
            }
        }
        let seconds = driving.unwrap().elapsed().as_secs_f64();
        eprintln!(
            "1200 driving refreshes in {seconds:.3}s, {changes} picture changes, {:.1} Hz",
            1200.0 / seconds
        );
        // The Arcade HUD has a yellow countdown at the top left. This also
        // rejects the moving attract sequence, which needs no input to reach.
        let yellow = player
            .pixels
            .chunks_exact(640)
            .take(100)
            .flat_map(|row| &row[..160])
            .filter(|&&p| p >> 11 >= 26 && (p >> 5 & 63) >= 48 && p & 31 < 8)
            .count();
        assert!(yellow > 500, "missing Arcade countdown ({yellow} pixels)");
        let card = player.sram().unwrap();
        assert_eq!(player.dc.m.vmus[0].as_ref().unwrap().free_blocks(), 200 - blocks);
        assert!(peak > 0, "no sound while driving");
        // A render-done interrupt one refresh late halves the game's clock.
        assert!(changes > 1000, "{changes} picture changes in 1200 refreshes");
        // Resume mid-drive in a fresh player. Check the next video and sound
        // against uninterrupted execution, with the same disc still mounted.
        let mut resumed = Player::new(&path).unwrap();
        resumed.load_state(&player.save_state()).unwrap();
        for _ in 0..8 {
            player.run_frame(NextPage.bit());
            resumed.run_frame(NextPage.bit());
            assert_eq!(resumed.outcome(), None);
            assert!(resumed.pixels == player.pixels);
            assert!(resumed.audio().0 == player.audio().0);
        }
        assert_eq!(resumed.sram(), player.sram());

        let mut reboot = Player::new(&path).unwrap();
        reboot.try_load_sram(&card).unwrap();
        // The sequel prompts for the card even when it contains a save.
        for _ in 0..420 {
            let frame = reboot.dc.m.holly.frames;
            reboot.run_frame(if game == "crazy-taxi-2" && (180..200).contains(&frame) { Accept.bit() } else { 0 });
        }
        assert_eq!(reboot.outcome(), None);
        let vmu = reboot.dc.m.vmus[0].as_ref().unwrap();
        assert_eq!(vmu.data, card);
        assert!(!vmu.dirty, "existing file should not be recreated");
        assert!(reboot.dc.m.maple_commands.get(&(0, 11, 1)).is_some_and(|&n| n as usize >= blocks));
    }
}
