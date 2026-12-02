//! Interleave the real game's renderer and the frontend's notification renderer on one GLES2 context.

use glow::HasContext;
use crate::screen::{Aspect, Background, Fit, Screen, Shader, Shape, Size};

#[test]
fn game_and_notification_renderers_restore_their_own_gl_state() {
    let display = solui::display::Display::offscreen((1280, 720)).expect("Mesa offscreen display");
    let gl = display.glow();
    let device = solui::device::Device::of_board("tsp", true);
    let mut state = solui::model::State::daily();
    state.use_handheld();
    state.screen = solui::model::Screen::Play;
    // Existing App keys build the exact same volume OSD as the game session.
    let mut app = solui::screens::App::new(std::path::Path::new("/nonexistent"), state);
    app.input(solui::input::Action::VolumeUp);
    let mut overlay = solui::handheld_run::Overlay::new(&gl, device.view()).unwrap();
    let gb = Shape { size: (160, 144), aspect: 1.0, square: 1.0, lines: 144 };
    let full = Fit { size: Size::Auto, aspect: Aspect::Console, background: Background::Black };
    let mut screen = Screen::new(&gl, gb, display.size(), full, Shader::Clean, 1.0).unwrap();
    let green = vec![0x07e0; 160 * 144];
    let red = vec![0xf800; 160 * 144];
    let mut pixels = vec![0u8; 1280 * 720 * 4];
    let pixel = |p: &[u8], x: usize, y: usize| <[u8; 4]>::try_from(&p[((719 - y) * 1280 + x) * 4..][..4]).unwrap();
    let read = |p: &mut [u8]| unsafe {
        gl.read_pixels(0, 0, 1280, 720, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(p)));
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    };
    for _ in 0..12 {
        screen.draw(&gl, &green);
        overlay.draw(&gl, Some(&app.state), &Default::default(), 0.1);
    }
    read(&mut pixels);
    assert_eq!(pixel(&pixels, 640, 360), [0, 255, 0, 255], "overlay preserves the game below it");
    assert_eq!(pixel(&pixels, 0, 0), [0, 0, 0, 255], "overlay does not clear the black borders");
    let white = (45..125).flat_map(|y| (830..1205).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(&pixels, x, y)[..3].iter().all(|&c| c > 170)).count();
    assert!(white > 100, "text and icons still use the font atlas after a game draw: {white} pixels");
    if let Some(path) = std::env::var_os("SOLHOST_OVERLAY_SHOT") {
        display.capture(&gl, std::path::Path::new(&path)).unwrap();
    }
    screen.draw(&gl, &red);
    read(&mut pixels);
    assert_eq!(pixel(&pixels, 640, 360), [255, 0, 0, 255]);
    assert_eq!(pixel(&pixels, 900, 70), [255, 0, 0, 255], "next game draw replaces the OSD without stale attributes");
    assert_eq!(pixel(&pixels, 0, 0), [0, 0, 0, 255]);
    overlay.draw(&gl, Some(&app.state), &Default::default(), 0.1);
    read(&mut pixels);
    assert_ne!(pixel(&pixels, 900, 70), [255, 0, 0, 255]);
}
