//! The actual EGL surface lifecycle on Mesa, including the two contexts a frontend/game handover
//! uses. Run with Mesa's EGL vendor and LIBGL_ALWAYS_SOFTWARE=1 on a PC without a display.

use glow::HasContext;
use solui::device::Device;
use solui::display::{Display, Kind};

fn paint(gl: &glow::Context, rgb: [f32; 3]) -> [u8; 3] {
    let mut pixel = [0; 4];
    unsafe {
        gl.clear_color(rgb[0], rgb[1], rgb[2], 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.read_pixels(0, 0, 1, 1, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixel)));
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    }
    [pixel[0], pixel[1], pixel[2]]
}

#[test]
fn giving_up_the_surface_keeps_the_context_and_its_textures() {
    let mut front = Display::offscreen((64, 32)).unwrap();
    let gl = front.glow();
    assert_eq!(front.size(), (64, 32));
    let texture = unsafe {
        let texture = gl.create_texture().unwrap();
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
        texture
    };
    assert_eq!(paint(&gl, [1.0, 0.0, 0.0]), [255, 0, 0]);
    let frame = front.present().unwrap();
    assert!(frame.first && frame.at.is_some() && !front.pending());
    front.release(&gl).unwrap();

    let mut game = Display::offscreen((64, 32)).unwrap();
    let game_gl = game.glow();
    assert_eq!(paint(&game_gl, [0.0, 0.0, 1.0]), [0, 0, 255]);
    game.present().unwrap();
    game.release(&game_gl).unwrap();
    front.take().unwrap();
    unsafe {
        assert!(gl.is_texture(texture), "surface handover retains the atlas texture");
        assert_eq!(gl.get_tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER), glow::NEAREST as i32);
    }
    assert_eq!(paint(&gl, [0.0, 1.0, 0.0]), [0, 255, 0]);
    assert!(!front.present().unwrap().first);
    // Dropping the other context must not unbind or terminate this one.
    drop(game);
    assert_eq!(paint(&gl, [1.0, 0.0, 1.0]), [255, 0, 255]);
    front.present().unwrap();
    unsafe { gl.delete_texture(texture); }
}

#[test]
fn the_device_selects_its_display_explicitly() {
    let handheld = Device::of_board("tsp", false);
    let pi = Device::of_board("zero2w", false);
    assert_eq!(Kind::select(&handheld, None), Ok(Kind::Fbdev));
    assert_eq!(Kind::select(&pi, None), Ok(Kind::Kms));
    assert_eq!(Kind::select(&handheld, Some("offscreen")), Ok(Kind::Offscreen));
    assert!(Kind::select(&handheld, Some("typo")).is_err());
}
