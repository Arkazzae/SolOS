//! Port 2 light guns. See fullsnes, "SuperScope", "Konami Justifier" and
//! "PPU Timers and Status", and https://snes.nesdev.org/wiki/Super_Scope.
//! The host supplies the point the sensor sees, without simulating the
//! colours of a CRT, optical integration or infrared interference.

use crate::Snes;
use savestate::state;

/// Super Scope switches. `aim` uses low-resolution screen coordinates
/// (0..=255, 0..=223 or 0..=238 in overscan), even in hires or interlace.
/// `None` and points outside the current picture mean offscreen.
#[derive(Clone, Copy, Default)]
pub struct SuperScope {
    pub aim: Option<(u16, u16)>,
    pub fire: bool,
    pub cursor: bool,
    pub turbo: bool,
    pub pause: bool,
}

state!(SuperScope {
    aim,
    fire,
    cursor,
    turbo,
    pause
});

/// One Konami Justifier. Coordinates are the same as for [SuperScope].
#[derive(Clone, Copy, Default)]
pub struct Justifier {
    pub aim: Option<(u16, u16)>,
    pub trigger: bool,
    pub start: bool,
}

state!(Justifier {
    aim,
    trigger,
    start
});

#[derive(Clone, Default)]
pub(crate) struct Scope {
    input: SuperScope,
    fired: bool,
    paused: bool,
    turbo: bool,
    offscreen: bool,
    saw_light: bool,
    shift: u32,
}

state!(Scope {
    input,
    fired,
    paused,
    turbo,
    offscreen,
    saw_light,
    shift
});

impl Scope {
    fn fire(&self) -> bool {
        self.input.fire && (self.input.turbo || !self.fired)
    }

    fn latch(&mut self) {
        let fire = self.fire();
        let cursor = self.input.cursor;
        // The receiver learns about a switch change only in a fire command.
        if fire {
            self.turbo = self.input.turbo;
        }
        if fire || cursor {
            self.offscreen = !self.saw_light;
        }
        let pause = self.input.pause && !self.paused && !self.input.fire && !cursor;
        self.shift = u32::from(fire) << 31
            | u32::from(cursor) << 30
            | u32::from(self.turbo) << 29
            | u32::from(pause) << 28
            | u32::from(self.offscreen) << 25
            | 0x00ff_ffff;
        self.fired = self.input.fire;
        self.paused = self.input.pause;
        self.saw_light = false;
    }
}

#[derive(Clone, Default)]
pub(crate) struct Pair {
    input: [Justifier; 2],
    pink: bool,
    shift: u32,
}

state!(Pair { input, pink, shift });

impl Pair {
    fn latch(&mut self) {
        let [blue, pink] = self.input;
        // Bit 29 identifies the gun *before* this latch. The receiver
        // alternates even when the pink gun is absent.
        self.shift = 0x000e_5500
            | u32::from(blue.trigger) << 7
            | u32::from(pink.trigger) << 6
            | u32::from(blue.start) << 5
            | u32::from(pink.start) << 4
            | u32::from(!self.pink) << 3;
        self.pink = !self.pink;
    }
}

#[derive(Clone, Default)]
pub(crate) enum Gun {
    #[default]
    None,
    Scope(Box<Scope>),
    Justifiers(Box<Pair>),
}

impl Gun {
    pub fn connected(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// The sensor's falling edge in master clocks. Use the Super Scope
    /// calibration offset for both guns. Justifier games calibrate in software.
    pub fn beam(&self, line: u16) -> Option<u16> {
        let (x, y) = match self {
            Self::Scope(s) if s.fire() || s.input.cursor => s.input.aim,
            Self::Justifiers(p) => p.input[usize::from(p.pink)].aim,
            _ => None,
        }?;
        (x < 256 && y < 239 && line == y + 1).then(|| (x + 40) * 4)
    }

    pub fn flash(&mut self) {
        if let Self::Scope(scope) = self {
            scope.saw_light = true;
        }
    }

    pub fn latch(&mut self) {
        match self {
            Self::Scope(s) => s.latch(),
            Self::Justifiers(p) => p.latch(),
            Self::None => {}
        }
    }

    fn shift(&mut self) -> &mut u32 {
        match self {
            Self::Scope(s) => &mut s.shift,
            Self::Justifiers(p) => &mut p.shift,
            Self::None => unreachable!(),
        }
    }

    pub fn read(&mut self, latched: bool) -> u8 {
        let shift = self.shift();
        let bit = (*shift >> 31) as u8;
        if !latched {
            *shift = *shift << 1 | 1;
        }
        bit
    }

    pub fn auto_read(&mut self) -> u16 {
        self.latch();
        let shift = self.shift();
        let word = (*shift >> 16) as u16;
        *shift = *shift << 16 | 0xffff;
        word
    }
}

impl Snes {
    /// Host coordinates of the connected guns, for restoring crosshairs
    /// after a saved game is loaded. A Super Scope occupies the first slot.
    pub fn gun_aims(&self) -> [Option<(u16, u16)>; 2] {
        match &self.bus.gun {
            Gun::Scope(s) => [s.input.aim, None],
            Gun::Justifiers(p) => p.input.map(|gun| gun.aim),
            Gun::None => [None; 2],
        }
    }

    pub(crate) fn remove_gun(&mut self) {
        if self.bus.gun.connected() {
            self.bus.gun = Gun::None;
            self.bus.schedule_event();
        }
    }

    fn use_gun(&mut self) {
        self.bus.tap.plugged = false;
        if self.bus.mouse.port == Some(1) {
            self.bus.mouse.port = None;
        }
        self.bus.schedule_event();
    }

    /// Connect or update a Super Scope in port 2. Supply held switches
    /// before running the frame. Pass `None` to remove it.
    pub fn set_super_scope(&mut self, scope: Option<SuperScope>) {
        if let Some(input) = scope {
            if let Gun::Scope(s) = &mut self.bus.gun {
                s.input = input;
            } else {
                self.bus.gun = Gun::Scope(Box::new(Scope {
                    input,
                    ..Scope::default()
                }));
            }
            self.use_gun();
        } else if matches!(self.bus.gun, Gun::Scope(_)) {
            self.remove_gun();
        }
    }

    /// Connect or update the blue and pink Justifiers in port 2. Use
    /// `Justifier::default()` for an absent pink gun, `None` for no guns.
    pub fn set_justifiers(&mut self, guns: Option<[Justifier; 2]>) {
        if let Some(input) = guns {
            if let Gun::Justifiers(p) = &mut self.bus.gun {
                p.input = input;
            } else {
                self.bus.gun = Gun::Justifiers(Box::new(Pair {
                    input,
                    ..Pair::default()
                }));
            }
            self.use_gun();
        } else if matches!(self.bus.gun, Gun::Justifiers(_)) {
            self.remove_gun();
        }
    }
}

#[cfg(test)]
#[path = "gun_tests.rs"]
mod tests;
