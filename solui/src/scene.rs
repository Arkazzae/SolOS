//! Scenes. "ui" is the frontend, ported from the mockup screen by screen
//! (screens::App). "stress", "stress-flat" and "stress-tex" stack
//! full-screen layers to find the GPU's limits. (The first, hand-placed
//! prototype of Start, "home", is gone: the port replaced it on the Pi.)
//!
//! What a scene needs is prepared once, before the frame loop.

use std::path::Path;
use std::time::Duration;

use crate::batch::{Batch, Fill, Quad, Rgba};
use crate::images::{Image, Images};
use crate::input::Action;
use crate::model::{Screen, State};
use crate::screens::App;

pub enum Scene {
    /// The UI ported from the mockup screen by screen (screens::App), from
    /// the daily state with these of the mockup's S on top (State::set).
    Ui(Vec<(String, String)>),
    /// Full-screen translucent layers drawn with the rounded program.
    Stress(u32),
    /// The same, drawn with the flat program.
    StressFlat(u32),
    /// Full-screen opaque pictures (sampled 1:1 unless magnified, --zoom).
    StressTex(u32),
}

pub enum Prepared {
    Nothing,
    Test(Option<Image>),
    Ui(Box<App>),
}

/// The mockup's background, under the stress scenes' layers.
const BG: Rgba = Rgba::hex(0x0a0a0c);

/// Prepares the scene: its test picture in the image atlas, or the UI's App.
pub fn prepare(scene: &Scene, gl: &glow::Context, images: &mut Images, assets: &Path, w: u32, h: u32) -> Prepared {
    match scene {
        Scene::StressTex(_) => {
            // A test pattern with detail everywhere, so the texture cache
            // cannot cheat: gradients under a 16 px checkerboard.
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let check = if (x / 16 + y / 16) % 2 == 0 { 255 } else { 96 };
                    rgba.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, check, 255]);
                }
            }
            Prepared::Test(images.add(gl, w, h, &rgba))
        }
        Scene::Ui(sets) => {
            let mut state = State::daily();
            let unknown: Vec<&str> =
                sets.iter().filter(|(k, v)| !state.set(k, v)).map(|(k, _)| k.as_str()).collect();
            if !unknown.is_empty() {
                eprintln!("solui: state not ported: {}", unknown.join(" "));
            }
            // A boot screen counts its time from the start.
            if state.screen == Screen::Boot && state.timer.is_none() {
                crate::screens::go(&mut state, Screen::Boot);
            }
            Prepared::Ui(Box::new(App::new(assets, state)))
        }
        _ => Prepared::Nothing,
    }
}

/// Hands an action to the scene; true if it changed anything.
pub fn input(prepared: &mut Prepared, action: Action) -> bool {
    match prepared {
        Prepared::Ui(app) => app.input(action),
        _ => false,
    }
}

/// How long until the scene changes by itself, with nothing moving: the
/// "searching" dots' next step. None when it waits for input alone.
pub fn wake_in(prepared: &Prepared) -> Option<Duration> {
    match prepared {
        Prepared::Ui(app) => app.wake_in().map(Duration::from_secs_f32),
        _ => None,
    }
}

/// Lets wall-clock time pass for what changes by itself; true if it did.
pub fn passed(prepared: &mut Prepared, secs: f32) -> bool {
    match prepared {
        Prepared::Ui(app) => app.passed(secs),
        _ => false,
    }
}

/// A hardware event, by the mockup's name (screens::event); true if taken.
pub fn event(prepared: &mut Prepared, name: &str) -> bool {
    match prepared {
        Prepared::Ui(app) => app.event(name),
        _ => false,
    }
}

/// Puts the pictures decoded since the last call in the image atlas.
/// Returns whether any came, and whether more are on their way.
pub fn receive(prepared: &mut Prepared, gl: &glow::Context, images: &mut Images) -> (bool, bool) {
    match prepared {
        Prepared::Ui(app) => app.receive(gl, images),
        _ => (false, false),
    }
}

/// Advances the scene's motion by dt seconds; true while anything moves.
pub fn step(prepared: &mut Prepared, dt: f32) -> bool {
    match prepared {
        Prepared::Ui(app) => app.step(dt),
        _ => false,
    }
}

pub fn build(scene: &Scene, prepared: &mut Prepared, w: f32, h: f32, batch: &mut Batch) {
    match (scene, prepared) {
        (Scene::Ui(_), Prepared::Ui(app)) => app.paint(batch),
        (Scene::StressTex(n), Prepared::Test(Some(image))) => {
            for i in 0..*n {
                if i > 0 {
                    batch.layer();
                }
                batch.push(Quad::rect(0.0, 0.0, w, h, Fill::Image(*image)));
            }
        }
        (Scene::Stress(n) | Scene::StressFlat(n), _) => {
            batch.push(Quad::rect(0.0, 0.0, w, h, Fill::Solid(BG)));
            for i in 0..*n {
                batch.layer();
                let tint = Rgba::hex(0x3060a0 + i * 0x0a0a0a).alpha(0.08);
                let layer = Quad::rect(0.0, 0.0, w, h, Fill::Solid(tint));
                batch.push(if matches!(scene, Scene::Stress(_)) { layer.rounded(40.0) } else { layer });
            }
        }
        _ => {}
    }
}
