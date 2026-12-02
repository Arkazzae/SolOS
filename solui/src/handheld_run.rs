//! A handheld while a game owns the display: the same settings, keys, battery warnings and lights
//! as the frontend. The host owns the save-before-suspend ordering and calls suspend only after
//! the game's state is durable. Overlay draws notifications, and on any machine the game's corner
//! (Przyspieszenie, Licznik wydajności), over the game's pixels.

use std::path::Path;

use crate::device::Device;
use crate::handheld::{Hardware, Lights};
use crate::input::{Action, Builtin, PLAYERS};
use crate::model::{self, Screen, State};
use crate::screens::handheld;
use crate::store::Store;

#[derive(Clone, Copy, PartialEq)]
struct Applied { screen: bool, brightness: u8, volume: u8, lights: Lights }

pub struct Session {
    pub state: State,
    hw: Hardware,
    store: Store,
    hue: [u8; 3],
    applied: Option<Applied>,
    motor: bool,
    battery_in: f32,
}

impl Session {
    pub fn open(device: &Device, data: &Path, system: &str) -> Option<Session> {
        if !device.handheld() { return None; }
        let hw = if device.simulated { Hardware::sim() } else { Hardware::open() };
        Some(Self::with_hardware(hw, data, system))
    }

    pub fn with_hardware(hw: Hardware, data: &Path, system: &str) -> Session {
        hw.motor(false);
        let mut state = State::daily();
        state.use_handheld();
        state.screen = Screen::Play;
        state.cell = hw.battery();
        let store = Store::open(data, &mut state);
        model::set_english(state.setting("system.lang") == Some(1));
        let hue = model::SYSTEMS.iter().find(|s| s.id == system).map_or(0xff7a45, |s| s.hue);
        let hue = [(hue >> 16) as u8, (hue >> 8) as u8, hue as u8];
        let mut run = Session { state, hw, store, hue, applied: None, motor: false, battery_in: 30.0 };
        run.apply();
        run
    }

    pub fn hardware(&self) -> &Hardware { &self.hw }

    /// The battery empty with no charger (Battery::empty): the host leaves the game, Quick Resume
    /// on the card, and the frontend powers the handheld off (screens::handheld::empty_off).
    pub fn empty(&self) -> bool { self.state.cell.is_some_and(crate::handheld::Battery::empty) }

    pub fn builtin(&self) -> Option<Builtin> {
        if self.hw.simulated().is_some() { return None; }
        let c = &self.hw.config;
        Some(Builtin { name: c.pad.clone(), swap_ab: c.pad_swap_ab, swap_xy: c.pad_swap_xy })
    }

    /// Only hardware adjustments here; power and Menu belong to the host's save/display flow.
    pub fn input(&mut self, a: Action) -> bool {
        if !matches!(a, Action::VolumeUp | Action::VolumeDown | Action::BrightnessUp | Action::BrightnessDown | Action::JackIn | Action::JackOut) {
            return false;
        }
        let changed = handheld::keys(&mut self.state, a) == Some(true);
        if changed {
            self.store.keep(&self.state);
            self.apply();
        }
        changed
    }

    pub fn tick(&mut self, secs: f32) {
        if self.state.screen == Screen::Asleep { return; }
        handheld::messages(&mut self.state, secs);
        self.battery_in -= secs;
        if self.battery_in <= 0.0 {
            self.battery_in = 30.0;
            if let Some(b) = self.hw.battery() { handheld::battery(&mut self.state, b); }
        }
        self.apply();
    }

    /// Settings the frontend changed while the game was paused, before touching hardware again.
    pub fn reload(&mut self) {
        if let Err(e) = self.store.reload(&mut self.state) { eprintln!("solui: reload settings: {e}"); }
        model::set_english(self.state.setting("system.lang") == Some(1));
        self.applied = None;
        self.battery_in = 0.0;
        self.tick(0.0);
    }

    pub fn rumble(&mut self, player: Option<usize>, motors: [bool; PLAYERS], enabled: bool) {
        let on = enabled && self.state.setting("pad.rumble") != Some(0)
            && player.and_then(|p| motors.get(p)).copied().unwrap_or(false);
        if on != self.motor { self.hw.motor(on); self.motor = on; }
    }

    pub fn sleep(&mut self) {
        self.rumble(None, [false; PLAYERS], false);
        self.state.screen = Screen::Asleep;
        self.state.osd = None;
        self.apply();
    }

    /// True once real suspend has returned from the wake button. A simulated one waits for input.
    pub fn suspend(&self) -> bool {
        let real = self.hw.simulated().is_none();
        match self.hw.suspend() {
            Ok(()) => real,
            Err(e) => { eprintln!("solui: suspend: {e}"); false }
        }
    }

    pub fn wake(&mut self) {
        self.state.screen = Screen::Play;
        self.reload();
    }

    fn apply(&mut self) {
        let want = Applied {
            screen: self.state.screen != Screen::Asleep,
            brightness: handheld::brightness(&self.state),
            volume: handheld::volume(&self.state),
            lights: handheld::lights(&self.state, self.hue),
        };
        let was = self.applied.replace(want);
        if was.is_none_or(|w| (w.screen, w.brightness) != (want.screen, want.brightness)) {
            self.hw.screen(want.screen, want.brightness);
        }
        if was.is_none_or(|w| w.volume != want.volume) { self.hw.set_volume(want.volume); }
        if was.is_none_or(|w| w.lights != want.lights) { self.hw.set_lights(want.lights); }
    }
}

impl Drop for Session {
    fn drop(&mut self) { self.rumble(None, [false; PLAYERS], false); }
}

/// What goes over the game's pixels: a handheld's notifications (its volume, brightness, battery),
/// and the game's corner (screens::Corner) on any machine.
pub struct Overlay {
    tree: crate::ui::Tree,
    motions: crate::ui::Motions,
    pictures: crate::ui::paint::Pictures,
    wave: crate::ui::wave::Wave,
    batch: crate::batch::Batch,
    /// The corner drawn alone last refresh: the same again needs no new layout, only drawing.
    drawn: Option<crate::screens::Corner>,
}

impl Overlay {
    pub fn new(gl: &glow::Context, view: (f32, f32)) -> Result<Overlay, String> {
        crate::ui::set_view(view);
        Ok(Overlay {
            tree: crate::ui::Tree::new(), motions: Default::default(),
            pictures: crate::ui::paint::Pictures::new(Path::new("/nonexistent")),
            wave: Default::default(), batch: crate::batch::Batch::new(gl, view.0, view.1)?,
            drawn: None,
        })
    }

    /// Over the frame just drawn: the handheld's notices from its state (none on a TV), and the corner.
    pub fn draw(&mut self, gl: &glow::Context, state: Option<&State>, corner: &crate::screens::Corner, secs: f32) {
        let notices = state.filter(|s| s.osd.is_some() || s.toast.is_some());
        if notices.is_none() && corner.is_empty() {
            self.drawn = None;
            self.tree.clear();
            self.motions.retarget(&self.tree);
            return;
        }
        // Once a second the counter changes; between, the same boxes as last refresh.
        if notices.is_none() && self.drawn.as_ref() == Some(corner) {
            self.batch.redraw_overlay(gl);
            return;
        }
        self.tree.clear();
        if let Some(s) = notices {
            crate::screens::notices(&mut self.tree, s);
        }
        crate::screens::corner(&mut self.tree, corner);
        self.tree.layout();
        self.motions.retarget(&self.tree);
        self.motions.step(secs.min(0.1));
        self.batch.clear();
        crate::ui::paint::paint(&self.tree, &self.motions, &self.pictures, &mut self.wave, &mut self.batch);
        self.batch.draw_overlay(gl);
        self.drawn = notices.is_none().then(|| corner.clone());
    }
}
