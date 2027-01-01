//! Map gamepads to the light guns in port 2. Draw reticles over the
//! converted RGB565 frame so they never enter the PPU or a save state.

use snes::{Justifier, Mapper, SuperScope};
use solui::input::{Action, PLAYERS};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Scope,
    Blue,
    Both,
}

#[derive(Clone, Copy)]
struct Pointer {
    x: f32,
    y: f32,
    velocity: (f32, f32),
    offscreen: bool,
}

impl Pointer {
    fn aim(self) -> Option<(u16, u16)> {
        (!self.offscreen).then_some((self.x.round() as u16, self.y.round() as u16))
    }

    fn step(&mut self, pad: u32, lines: usize) {
        use Action::*;
        let held = |action: Action| i8::from(pad & action.bit() != 0);
        let dx = f32::from(held(Right) - held(Left)) * 2.0;
        let dy = f32::from(held(Down) - held(Up)) * 2.0;
        self.x = (self.x + self.velocity.0 + dx).clamp(0.0, 255.0);
        self.y = (self.y + self.velocity.1 + dy).clamp(0.0, lines.saturating_sub(1) as f32);
        self.offscreen = pad & (PrevPage.bit() | Back.bit()) != 0;
    }
}

pub(super) struct Guns {
    mode: Mode,
    pointers: [Pointer; 2],
}

impl Guns {
    pub fn new(mode: Option<&str>, mapper: Mapper) -> Option<Self> {
        let mode = match mode {
            Some("scope") => Mode::Scope,
            Some("justifier") => Mode::Blue,
            Some("justifiers") => Mode::Both,
            None if mapper == Mapper::Obc1 => Mode::Scope,
            _ => return None,
        };
        let pointer = |x| Pointer {
            x,
            y: 112.0,
            velocity: (0.0, 0.0),
            offscreen: false,
        };
        let pointers = [
            pointer(if mode == Mode::Both { 96.0 } else { 128.0 }),
            pointer(160.0),
        ];
        Some(Self { mode, pointers })
    }

    fn count(&self) -> usize {
        if self.mode == Mode::Both { 2 } else { 1 }
    }

    pub fn restore(&mut self, aims: [Option<(u16, u16)>; 2]) {
        for (pointer, aim) in self.pointers.iter_mut().zip(aims) {
            if let Some((x, y)) = aim {
                pointer.x = f32::from(x);
                pointer.y = f32::from(y);
            }
            pointer.offscreen = aim.is_none();
        }
    }

    pub fn sticks(&mut self, left: [(f32, f32); PLAYERS], right: [(f32, f32); PLAYERS]) {
        fn reach(v: f32) -> f32 {
            let a = v.abs();
            if a < 0.12 { 0.0 } else { ((a - 0.12) / 0.88).powi(2).copysign(v) }
        }
        let axis = |l, r| reach(l) * 5.0 + reach(r) * 1.5;
        for (i, p) in self.pointers.iter_mut().enumerate() {
            p.velocity = (axis(left[i].0, right[i].0), axis(left[i].1, right[i].1));
        }
    }

    /// The next seat after the gun(s) keeps the conventional pad on port 1.
    pub fn update(&mut self, machine: &mut snes::Snes, pads: [u32; PLAYERS]) -> u32 {
        use Action::*;
        let height = machine.height();
        let lines = if height > 239 { height / 2 } else { height };
        let count = self.count();
        let mut guns = [Justifier::default(); 2];
        for i in 0..count {
            self.pointers[i].step(pads[i], lines);
            guns[i] = Justifier {
                aim: self.pointers[i].aim(),
                trigger: pads[i] & (NextPage.bit() | Accept.bit()) != 0,
                start: pads[i] & Menu.bit() != 0,
            };
        }
        if self.mode == Mode::Scope {
            machine.set_super_scope(Some(SuperScope {
                aim: guns[0].aim,
                fire: guns[0].trigger,
                cursor: pads[0] & (PrevTab.bit() | X.bit()) != 0,
                turbo: pads[0] & (NextTab.bit() | Y.bit()) != 0,
                pause: guns[0].start,
            }));
        } else {
            machine.set_justifiers(Some(guns));
        }
        pads[count]
    }

    pub fn draw(&self, out: &mut [u16], (width, height): (usize, usize)) {
        let scale_x = width / 256;
        let scale_y = if height > 239 { 2 } else { 1 };
        for (i, p) in self.pointers[..self.count()].iter().enumerate() {
            let Some((x, y)) = p.aim() else { continue };
            let ink = if i == 0 { 0x07ff } else { 0xfb3f };
            // Leave a clear centre. Each arm has a black outline so the
            // sight is readable on a bright calibration target as well.
            let mut dot = |dx: i32, dy: i32, color| {
                let px = (i32::from(x) + dx) as usize;
                let py = (i32::from(y) + dy) as usize;
                if px >= 256 || py >= height / scale_y {
                    return;
                }
                for row in py * scale_y..(py + 1) * scale_y {
                    let pos = row * width + px * scale_x;
                    out[pos..pos + scale_x].fill(color);
                }
            };
            for sign in [-1, 1] {
                for d in 1..=6 {
                    for w in -1..=1 {
                        let color = if w == 0 && (2..=5).contains(&d) {
                            ink
                        } else {
                            0
                        };
                        dot(sign * d, w, color);
                        dot(w, sign * d, color);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Core, Snes};

    fn console(mode: Option<&str>) -> Snes {
        let mut rom = vec![0; 0x8000];
        rom[0x7fd5] = 0x30;
        rom[0x7fd6] = 0x25;
        rom[0x7ffd] = 0x80;
        // Automatic reads, copy JOY1H, JOY2H into WRAM continuously.
        let program = [
            0xa9, 1, 0x8d, 0, 0x42, 0xad, 0x19, 0x42, 0x85, 0, 0xad, 0x1b, 0x42, 0x85, 1, 0x80,
            0xf4,
        ];
        rom[..program.len()].copy_from_slice(&program);
        let machine = snes::Snes::new(&rom).unwrap();
        let guns = Guns::new(mode, machine.cartridge().mapper);
        Snes(machine, guns)
    }

    #[test]
    fn obc1_defaults_to_scope_and_separates_the_second_players_pad() {
        use Action::*;
        let mut core = console(None);
        assert!(core.takes_stick());
        assert!(!core.lettered());
        core.set_players(3);
        core.run_frame_players([
            Right.bit() | NextPage.bit() | NextTab.bit(),
            Menu.bit(),
            0,
            0,
        ]);
        assert_eq!(core.0.gun_aims(), [Some((130, 112)), None]);
        assert_eq!(core.0.peek(0x7e0000), 0x10);
        assert_eq!(core.0.peek(0x7e0001), 0xa0);
        let snapshot = core.save_state();
        core.run_frame(PrevPage.bit() | PrevTab.bit());
        assert_eq!(core.0.gun_aims(), [None; 2]);
        assert_eq!(core.0.peek(0x7e0001), 0x62);
        core.load_state(&snapshot).unwrap();
        core.run_frame(0);
        assert_eq!(core.0.gun_aims()[0], Some((130, 112)));
        let mut pad = console(Some("off"));
        pad.load_state(&snapshot).unwrap();
        assert!(!pad.takes_stick());
        pad.run_frame_players([0, Accept.bit(), 0, 0]);
        assert_eq!(pad.0.peek(0x7e0001), 0x80);
        assert!(Guns::new(None, Mapper::LoRom).is_none());
    }

    #[test]
    fn two_sticks_and_two_crosshairs_stay_out_of_the_emulated_frame() {
        let mut core = console(Some("justifiers"));
        let mut left = [(0.0, 0.0); PLAYERS];
        let mut right = left;
        left[0] = (-1.0, 0.0);
        right[1] = (0.0, 1.0);
        core.sticks(left, right);
        core.run_frame(0);
        assert_eq!(core.0.gun_aims(), [Some((91, 112)), Some((160, 114))]);
        let mut out = vec![0; 256 * 224];
        core.picture(&mut out);
        assert_eq!(out[112 * 256 + 94], 0x07ff);
        assert_eq!(out[114 * 256 + 163], 0xfb3f);
        assert_eq!(core.0.frame()[112 * 256 + 94], 0);
        let guns = core.1.as_mut().unwrap();
        guns.restore([Some((255, 238)), Some((0, 0))]);
        let mut hires = vec![0; 512 * 478];
        guns.draw(&mut hires, (512, 478));
        assert_eq!(hires[477 * 512 + 505], 0x07ff);
        assert_eq!(hires[4], 0xfb3f);
    }
}
