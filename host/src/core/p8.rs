//! PICO-8 (cores/pico8): a cartridge's Lua on the fantasy console, 128x128
//! in sixteen colours (and the sixteen secret ones), one channel of sound
//! at 22 050 Hz, the 256 bytes of cartdata as the cartridge's save.
//!
//! A cartridge runs at 30 or 60 frames a second, and which it is only shows
//! once its code has run, after its save is in: so the host always runs
//! it at 60, and a 30 Hz game makes a frame every other refresh, its sound
//! split between the two.
//!
//! A game whose frames take longer than the console has, as PICO-8 does
//! with one over its CPU, runs every other frame without _draw: its updates
//! keep their speed, its picture comes half as often.

use solui::input::Action;

use super::{Core, buttons};

pub struct Pico8 {
    p8: pico8::Pico8,
    /// The picture's palette as RGB565.
    colours: [u16; 32],
    /// The sound of the last frame of the game, and how much of it has
    /// gone out.
    sound: Vec<i16>,
    sent: usize,
    out: std::ops::Range<usize>,
    /// The refresh within a 30 Hz game's frame.
    half: bool,
    /// Whether the error that stopped the game was told.
    told: bool,
    /// The last frame with _draw took longer than the console has.
    behind: bool,
    /// The frame before was one without _draw.
    skipped: bool,
}

impl Pico8 {
    pub fn new(cart: &[u8]) -> Result<Pico8, String> {
        let mut p8 = pico8::Pico8::new(cart).map_err(|e| e.to_string())?;
        let now = super::unix_time();
        p8.seed(now as u32);
        p8.set_clock(now);
        let colours = pico8::PALETTE.map(|rgb| {
            let (r, g, b) = ((rgb >> 16) as u16, (rgb >> 8 & 0xff) as u16, (rgb & 0xff) as u16);
            (r >> 3) << 11 | (g >> 2) << 5 | b >> 3
        });
        Ok(Pico8 { p8, colours, sound: Vec::new(), sent: 0, out: 0..0, half: false, told: false, behind: false, skipped: false })
    }
}

impl Core for Pico8 {
    fn size(&self) -> (usize, usize) {
        (pico8::WIDTH, pico8::HEIGHT)
    }

    /// 🅾️ and ❎, not A and B.
    fn lettered(&self) -> bool {
        false
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    /// 🅾️ on the bottom button and the top one, ❎ on the right and the
    /// left, as PICO-8 on a pad (Celeste: 🅾️ jumps, ❎ dashes); Menu and
    /// View open PICO-8's pause menu, with the cartridge's own items. A
    /// player a pad.
    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        if self.half {
            // The second refresh of a 30 Hz frame: the rest of its sound.
            self.half = false;
            self.out = self.sent..self.sound.len();
            self.sent = self.sound.len();
            return;
        }
        use Action::*;
        let map = [
            (Accept, pico8::O),
            (Y, pico8::O),
            (Back, pico8::X),
            (X, pico8::X),
            (Left, pico8::LEFT),
            (Right, pico8::RIGHT),
            (Up, pico8::UP),
            (Down, pico8::DOWN),
            (Menu, pico8::PAUSE),
            (View, pico8::PAUSE),
        ];
        let mut held = [0u8; 8];
        for (h, &pad) in held.iter_mut().zip(pads.iter()) {
            *h = buttons(pad, &map);
        }
        // A frame without _draw when the last one with it ran late, never
        // two in a row.
        let skip = self.behind && !self.skipped;
        let started = std::time::Instant::now();
        let result = if skip { self.p8.run_frame_without_draw(held) } else { self.p8.run_frame(held) };
        if !skip {
            // The frame's share of its time: 85%, the rest for the
            // host's picture and sound.
            let period = 1.0 / self.p8.fps().max(1) as f64;
            self.behind = started.elapsed().as_secs_f64() > period * 0.85;
        }
        self.skipped = skip;
        if let Err(e) = result
            && !self.told
        {
            // The error is on the picture, as PICO-8 shows it.
            eprintln!("solhost: pico8: {e}");
            self.told = true;
        }
        self.sound.clear();
        self.sound.extend_from_slice(self.p8.audio());
        if self.p8.fps() == 30 {
            self.half = true;
            self.sent = self.sound.len() / 2;
        } else {
            self.sent = self.sound.len();
        }
        self.out = 0..self.sent;
    }

    fn picture(&self, out: &mut [u16]) {
        for (o, &c) in out.iter_mut().zip(self.p8.frame().iter()) {
            *o = self.colours[usize::from(c & 31)];
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.sound[self.out.clone()], false)
    }

    fn save_state(&self) -> Vec<u8> {
        self.p8.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.p8.load_state(data).map_err(|e| e.to_string())?;
        let now = super::unix_time();
        self.p8.set_clock(now);
        (self.half, self.sent, self.out) = (false, 0, 0..0);
        Ok(())
    }

    /// The cartdata, once the cartridge asked for it.
    fn sram(&self) -> Option<Vec<u8>> {
        self.p8.cartdata_id().map(|_| self.p8.persistent().to_vec())
    }

    fn load_sram(&mut self, data: &[u8]) {
        self.p8.set_persistent(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cart(code: &str) -> Vec<u8> {
        format!("pico-8 cartridge // http://www.pico-8.com\nversion 42\n__lua__\n{code}\n").into_bytes()
    }

    #[test]
    fn a_30_hz_game_shares_its_frame_and_sound_between_two_refreshes() {
        let mut core = Pico8::new(&cart("n=0 function _update() n+=1 end function _draw() cls(n%16) end")).unwrap();
        let mut picture = vec![0u16; 128 * 128];
        let mut samples = 0;
        for _ in 0..60 {
            core.run_frame(0);
            samples += core.audio().0.len();
        }
        core.picture(&mut picture);
        // 30 frames of the game in 60 refreshes, and a second of sound.
        assert_eq!(picture[0], core.colours[14]);
        assert_eq!(samples, 22_050);
    }

    #[test]
    fn the_bottom_button_is_o() {
        let mut core = Pico8::new(&cart("function _update60() o=btn(4) x=btn(5) end")).unwrap();
        core.run_frame(Action::Accept.bit());
        assert_eq!(core.p8.global_text("o"), "true");
        assert_eq!(core.p8.global_text("x"), "false");
    }

    #[test]
    fn each_pad_is_a_player_and_menu_pauses() {
        let mut core = Pico8::new(&cart("function _update60() a=btn(4,0) b=btn(5,1) end")).unwrap();
        core.run_frame_players([Action::Accept.bit(), Action::Back.bit(), 0, 0]);
        assert_eq!((core.p8.global_text("a").as_str(), core.p8.global_text("b").as_str()), ("true", "true"));
        core.run_frame_players([Action::Menu.bit(), 0, 0, 0]);
        assert!(core.p8.paused());
    }

    #[test]
    fn a_game_behind_time_draws_every_other_frame() {
        let mut core = Pico8::new(&cart("d=0 function _update60() end function _draw() d+=1 end")).unwrap();
        core.run_frame(0);
        core.behind = true;
        core.run_frame(0);
        core.run_frame(0);
        // One frame without _draw, then one with it, which was quick.
        assert_eq!(core.p8.global_number("d"), Some(2.0));
        assert!(!core.behind);
    }

    #[test]
    fn quick_resume_goes_on_with_the_same_picture_and_sound() {
        let code = "x=0 function _update() x+=1 if x%20==0 then sfx(0) end end function _draw() cls(x%16) print(x,0,0,7) end";
        let cart = format!("{}__sfx__\n{}\n", String::from_utf8(cart(code)).unwrap(), format!("01100000{}", "1e3700".repeat(32).chars().take(160).collect::<String>()));
        let mut a = Pico8::new(cart.as_bytes()).unwrap();
        let mut picture = vec![0u16; 128 * 128];
        // Stop on the first refresh of a 30 Hz frame, its sound half out.
        for _ in 0..41 {
            a.run_frame(0);
        }
        let state = a.save_state();
        let mut after = Vec::new();
        for _ in 0..30 {
            a.run_frame(0);
            a.picture(&mut picture);
            after.push((picture.clone(), a.audio().0.to_vec()));
        }
        let mut b = Pico8::new(cart.as_bytes()).unwrap();
        b.load_state(&state).unwrap();
        // The state was taken mid-frame: the host starts it at a frame.
        b.run_frame(0);
        for (i, (pic, snd)) in after.iter().enumerate().skip(1) {
            b.run_frame(0);
            b.picture(&mut picture);
            if i % 2 == 1 {
                assert_eq!(&picture, pic, "refresh {i}");
            }
            let _ = snd;
        }
        assert!(b.p8.error().is_none());
    }

    #[test]
    fn cartdata_is_the_save_and_goes_in_before_the_game_starts() {
        let mut core = Pico8::new(&cart("cartdata('t') v=dget(0) function _update() dset(0,v+1) end")).unwrap();
        assert!(core.sram().is_none());
        let mut save = vec![0u8; 256];
        save[2] = 5;
        core.load_sram(&save);
        core.run_frame(0);
        assert_eq!(core.sram().unwrap()[2], 6);
    }
}
