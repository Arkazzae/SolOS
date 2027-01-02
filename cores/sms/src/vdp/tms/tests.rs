use super::*;
use crate::System;

const NAMES: usize = 0x1800;
const SAT: usize = 0x1b00;
const PATTERNS: usize = 0x3800;

fn display() -> Vdp {
    let mut v = Vdp::for_system(System::Sg1000, false, false);
    v.regs[..8].copy_from_slice(&[0, 0xc0, 6, 0x80, 0, 0x36, 7, 0xf2]);
    v.vram[SAT] = 208;
    v
}

fn draw(v: &mut Vdp, y: usize) -> &[u16] {
    v.set_line(y as u16);
    v.render_line();
    &v.frame[y * WIDTH..][..WIDTH]
}

#[test]
fn graphics_ii_has_independent_pattern_and_color_masks_across_thirds() {
    let mut v = display();
    v.regs[0] = 2;
    v.regs[3] = 0xff;
    v.regs[4] = 3;
    for band in 0..3 {
        v.vram[NAMES + band * 256] = 5;
        v.vram[band * 2048 + 5 * 8 + 4] = 0x80 >> band;
        v.vram[0x2000 + band * 2048 + 5 * 8 + 4] = [0x43, 0x65, 0x87][band];
    }
    assert_eq!(&draw(&mut v, 4)[..2], &[color(4), color(3)]);
    assert_eq!(&draw(&mut v, 68)[..2], &[color(5), color(6)]);
    assert_eq!(&draw(&mut v, 132)[1..3], &[color(7), color(8)]);
    v.regs[4] = 2; // The middle third now takes the first third's pattern.
    assert_eq!(&draw(&mut v, 68)[..2], &[color(6), color(5)]);
    v.regs[3] = 0xbf; // The bottom third takes the first third's colors.
    assert_eq!(&draw(&mut v, 132)[1..3], &[color(3), color(4)]);
}

#[test]
fn multicolor_rows_and_transparent_blocks_select_the_backdrop() {
    let mut v = display();
    v.regs[1] |= 8;
    v.vram[..3].copy_from_slice(&[0x64, 0x07, 0xf0]);
    assert_eq!(draw(&mut v, 0)[3], color(6));
    assert_eq!(draw(&mut v, 3)[4], color(4));
    assert_eq!(draw(&mut v, 4)[0], color(2));
    assert_eq!(draw(&mut v, 7)[7], color(7));
    assert_eq!(draw(&mut v, 8)[0], color(15));
}

#[test]
fn text_uses_forty_six_pixel_characters_and_suppresses_sprites() {
    let mut v = display();
    v.regs[1] |= 0x10;
    v.vram[NAMES + 39] = 1;
    v.vram[NAMES + 40] = 1;
    v.vram[8] = 0x87;
    v.vram[SAT..SAT + 4].copy_from_slice(&[255, 0, 0, 6]);
    v.vram[PATTERNS] = 0xff;
    let line = draw(&mut v, 0);
    assert!(line[..242].iter().all(|&p| p == color(2)));
    assert_eq!(line[242], color(15));
    assert_eq!(line[247], color(15));
    assert_eq!(line[248], color(2));
    assert_eq!(draw(&mut v, 8)[8], color(15));
    assert_eq!(draw(&mut v, 8)[14], color(2));
    assert_eq!(v.read_status(227) & 0x60, 0);
}

#[test]
fn transparent_sprites_count_and_collide_but_the_first_opaque_ink_wins() {
    let mut v = display();
    v.vram[PATTERNS] = 0x80;
    v.vram[SAT..SAT + 21].copy_from_slice(&[
        255, 6, 0, 0, 255, 6, 0, 7, 255, 14, 0, 8, 255, 14, 0, 9, 255, 20, 0, 15, 208,
    ]);
    let line = draw(&mut v, 0);
    assert_eq!(
        [line[6], line[14], line[20]],
        [color(7), color(8), color(2)]
    );
    assert_eq!(v.read_status(227), 0x64); // overflow at #4, collision
    assert_eq!(v.read_status(227) & 0xe0, 0);
    v.vram[SAT] = 208;
    assert_eq!(draw(&mut v, 0)[6], color(2));
    assert_eq!(v.read_status(227), 0);
}

#[test]
fn early_clock_magnified_16_by_16_sprites_use_column_major_quadrants() {
    let mut v = display();
    v.regs[1] |= 3;
    v.vram[SAT..SAT + 5].copy_from_slice(&[255, 30, 7, 0x84, 208]);
    let base = PATTERNS + 4 * 8;
    v.vram[base] = 0x40;
    v.vram[base + 8] = 0x20;
    v.vram[base + 16] = 0x10;
    v.vram[base + 24] = 0x08;
    let top = draw(&mut v, 1);
    assert_eq!(&top[..3], &[color(4), color(4), color(2)]);
    assert_eq!(top[20], color(4));
    let bottom = draw(&mut v, 16);
    assert_eq!(
        [bottom[0], bottom[2], bottom[22]],
        [color(2), color(4), color(4)]
    );
}

#[test]
fn register_aliases_cannot_select_cram_or_generate_a_line_irq() {
    let mut v = display();
    v.write_control(0x10);
    v.write_control(0x88); // alias of register 0, no SMS line interrupt
    v.line_counter(0);
    assert!(!v.irq());
    v.write_control(0x86);
    v.write_control(0xc7); // alias of register 7
    assert_eq!(v.regs[7], 0x86);
    v.write_data(0x55);
    assert_eq!(v.cram, [0; 32]);
    v.start_of_line(193);
    assert!(!v.irq());
    v.write_control(0xe0);
    v.write_control(0x81);
    assert!(v.irq());
    assert_ne!(v.read_status(227) & 0x80, 0);
    assert!(!v.irq());
}
