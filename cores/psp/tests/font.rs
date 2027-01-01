use psp::kernel::Kernel;
use psp::{Cpu, Import, Memory};

const PARAMS: u32 = 0x0881_0000;
const ERROR: u32 = 0x0881_0100;
const STYLE: u32 = 0x0881_0200;
const INFO: u32 = 0x0881_0400;
const IMAGE: u32 = 0x0881_0600;
const BUFFER: u32 = 0x0882_0000;

const NEW_LIB: u32 = 0x67f1_7ed7;
const DONE_LIB: u32 = 0x574b_6fbc;
const GET_NUM_FONT_LIST: u32 = 0x27f6_e642;
const FIND_OPTIMUM_FONT: u32 = 0x099e_f33c;
const FIND_FONT: u32 = 0x681e_61a7;
const OPEN: u32 = 0xa834_319d;
const OPEN_USER_FILE: u32 = 0x57fc_b733;
const CLOSE: u32 = 0x3aea_8cb6;
const GET_FONT_INFO: u32 = 0x0da7_535e;
const GET_CHAR_INFO: u32 = 0xdcc8_0c2f;
const GET_CHAR_GLYPH_IMAGE: u32 = 0x980f_4895;
const GET_CHAR_GLYPH_IMAGE_CLIP: u32 = 0xca1e_6945;
const SET_ALT_CHARACTER_CODE: u32 = 0xee23_2411;

fn runtime() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    let kernel = Kernel::boot(&mut cpu, &mut memory, &[], 0).unwrap();
    (kernel, cpu, memory)
}

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    c.r[4..11].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import { library: "sceLibFont".into(), nid, stub: 0x0880_1000 };
    assert!(Kernel::supports(&import), "{nid:08x}");
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

/// A library for `fonts` fonts, with allocator callbacks at plausible addresses.
fn library(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, fonts: u32) -> u32 {
    m.load(PARAMS, &[0; 44]).unwrap();
    m.write_u32(PARAMS + 4, fonts).unwrap();
    m.write_u32(PARAMS + 12, 0x0880_2000).unwrap();
    m.write_u32(PARAMS + 16, 0x0880_2100).unwrap();
    let handle = call(k, c, m, NEW_LIB, &[PARAMS, ERROR]);
    assert_eq!(m.read_u32(ERROR).unwrap(), 0);
    handle
}

/// A style asking for a size in points, a family (0: any) and a language.
fn style(m: &mut Memory, points: f32, family: u16, language: u16) {
    m.load(STYLE, &[0; 0xa8]).unwrap();
    m.write_u32(STYLE, points.to_bits()).unwrap();
    m.write_u16(STYLE + 0x14, family).unwrap();
    m.write_u16(STYLE + 0x1a, language).unwrap();
}

fn word(m: &Memory, address: u32) -> i32 {
    m.read_u32(address).unwrap() as i32
}

#[test]
fn a_library_lists_the_psp_system_fonts_and_opens_the_nearest_latin_one() {
    let (mut k, mut c, mut m) = runtime();
    let lib = library(&mut k, &mut c, &mut m, 4);
    assert_eq!(call(&mut k, &mut c, &mut m, GET_NUM_FONT_LIST, &[lib, ERROR]), 18, "jpn0, ltn0 to ltn15, kr0");
    style(&mut m, 10.0, 0, 2);
    assert_eq!(call(&mut k, &mut c, &mut m, FIND_OPTIMUM_FONT, &[lib, STYLE, ERROR]), 1, "ltn0, at 10.125 points");
    style(&mut m, 7.0, 2, 2);
    assert_eq!(call(&mut k, &mut c, &mut m, FIND_OPTIMUM_FONT, &[lib, STYLE, ERROR]), 10, "ltn9, the small serif");
    style(&mut m, 10.0, 0, 2);
    assert_eq!(call(&mut k, &mut c, &mut m, FIND_FONT, &[lib, STYLE, ERROR]), u32::MAX, "no font is 10 points exactly");
    style(&mut m, 10.125, 0, 2);
    assert_eq!(call(&mut k, &mut c, &mut m, FIND_FONT, &[lib, STYLE, ERROR]), 1);

    let font = call(&mut k, &mut c, &mut m, OPEN, &[lib, 1, 0, ERROR]);
    assert_eq!((font, word(&m, ERROR)), (lib + 0x4c, 0));
    assert_eq!(call(&mut k, &mut c, &mut m, OPEN, &[lib, 1, 0, ERROR]), font, "the same font, opened again");
    assert_eq!(call(&mut k, &mut c, &mut m, OPEN, &[lib, 2, 0, ERROR]), lib + 0x98, "the next slot");
    assert_eq!(call(&mut k, &mut c, &mut m, OPEN, &[lib, 18, 0, ERROR]), 0);
    assert_eq!(word(&m, ERROR) as u32, 0x8046_0003, "INVALID_PARAMETER");
    assert_eq!(call(&mut k, &mut c, &mut m, OPEN, &[lib + 4, 1, 0, ERROR]), 0);
    assert_eq!(word(&m, ERROR) as u32, 0x8046_0002, "INVALID_LIBID");

    assert_eq!(call(&mut k, &mut c, &mut m, GET_FONT_INFO, &[font, INFO]), 0);
    let f32_at = |m: &Memory, offset| f32::from_bits(m.read_u32(INFO + offset).unwrap());
    let (height, ascender, descender) = (f32_at(&m, 0x2c), f32_at(&m, 0x30), f32_at(&m, 0x34));
    assert!(height >= 18.0 && ascender > 12.0 && descender < -3.0, "{height} {ascender} {descender}");
    assert_eq!(word(&m, INFO + 4), (height * 64.0) as i32, "26.6 and float agree");
    assert_eq!(m.read_u16(INFO + 0x52).unwrap() as f32, height, "and the pixel maximum");
    assert!(word(&m, INFO + 0x54) > 200, "glyphs");
    assert_eq!((m.read_u16(INFO + 0x5c + 0x14).unwrap(), m.read_u16(INFO + 0x5c + 0x1a).unwrap()), (1, 2));
    assert_eq!(m.read_copy(INFO + 0x5c + 0x60, 9).unwrap(), b"ltn0.pgf\0");
    assert_eq!(m.read_u8(INFO + 0x104).unwrap(), 4, "4 bits a pixel");

    // A system font asked for by its flash0 path opens as itself.
    m.load(INFO, b"flash0:/font/ltn0.pgf\0").unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, OPEN_USER_FILE, &[lib, INFO, 1, ERROR]), font);
    assert_eq!(call(&mut k, &mut c, &mut m, DONE_LIB, &[lib]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, GET_FONT_INFO, &[font, INFO]), 0x8046_0003, "gone with its library");
}

#[test]
fn a_font_opens_four_times_at_most_and_a_library_holds_as_many_fonts_as_it_asked_for() {
    let (mut k, mut c, mut m) = runtime();
    let lib = library(&mut k, &mut c, &mut m, 1);
    for _ in 0..4 {
        assert_eq!(call(&mut k, &mut c, &mut m, OPEN, &[lib, 1, 0, ERROR]), lib + 0x4c);
    }
    assert_eq!(call(&mut k, &mut c, &mut m, OPEN, &[lib, 1, 0, ERROR]), 0);
    assert_eq!(word(&m, ERROR) as u32, 0x8046_0009, "TOO_MANY_OPEN_FONTS");
    assert_eq!(call(&mut k, &mut c, &mut m, OPEN, &[lib, 5, 0, ERROR]), 0, "its one slot is taken");
    for _ in 0..4 {
        assert_eq!(call(&mut k, &mut c, &mut m, CLOSE, &[lib + 0x4c]), 0);
    }
    assert_eq!(call(&mut k, &mut c, &mut m, OPEN, &[lib, 5, 0, ERROR]), lib + 0x4c, "free again");
    assert_eq!(call(&mut k, &mut c, &mut m, GET_FONT_INFO, &[lib + 0x4c, INFO]), 0);
    assert_eq!(m.read_copy(INFO + 0x5c + 0x60, 9).unwrap(), b"ltn4.pgf\0", "the bold one now");
}

/// GlyphImage: the format, the 26.6 position, the buffer's size and pitch, and the buffer.
fn image(m: &mut Memory, format: u32, x64: i32, y64: i32) {
    m.write_u32(IMAGE, format).unwrap();
    m.write_u32(IMAGE + 4, x64 as u32).unwrap();
    m.write_u32(IMAGE + 8, y64 as u32).unwrap();
    m.write_u16(IMAGE + 12, 64).unwrap();
    m.write_u16(IMAGE + 14, 32).unwrap();
    m.write_u16(IMAGE + 16, 64).unwrap();
    m.write_u32(IMAGE + 20, BUFFER).unwrap();
    m.fill(BUFFER, 64 * 32, 0).unwrap();
}

fn pixels(m: &Memory) -> Vec<u8> {
    m.read_copy(BUFFER, 64 * 32).unwrap()
}

#[test]
fn a_glyph_draws_into_four_and_eight_bit_buffers_adding_to_what_is_there() {
    let (mut k, mut c, mut m) = runtime();
    let lib = library(&mut k, &mut c, &mut m, 1);
    let font = call(&mut k, &mut c, &mut m, OPEN, &[lib, 1, 0, ERROR]);
    assert_eq!(call(&mut k, &mut c, &mut m, GET_CHAR_INFO, &[font, u32::from(b'A'), INFO]), 0);
    let (width, height, top) = (word(&m, INFO), word(&m, INFO + 4), word(&m, INFO + 12));
    assert!(width > 6 && height > 10 && top == height, "A sits on the baseline: {width}x{height} top {top}");
    assert!(word(&m, INFO + 0x30) > width * 64 / 2, "an advance");

    // 8 bits: the glyph's 16 levels, times 17, from (2, 3) over its box and nowhere else.
    image(&mut m, 2, 2 * 64, 3 * 64);
    assert_eq!(call(&mut k, &mut c, &mut m, GET_CHAR_GLYPH_IMAGE, &[font, u32::from(b'A'), IMAGE]), 0);
    let once = pixels(&m);
    for (i, &p) in once.iter().enumerate() {
        let (x, y) = ((i % 64) as i32, (i / 64) as i32);
        assert!(p % 17 == 0, "a level times 17");
        if !(2..2 + width).contains(&x) || !(3..3 + height).contains(&y) {
            assert_eq!(p, 0, "outside the glyph at ({x}, {y})");
        }
    }
    assert!(once.iter().filter(|&&p| p == 255).count() > 10, "solid strokes");
    // Drawn again, each pixel adds, up to 255.
    call(&mut k, &mut c, &mut m, GET_CHAR_GLYPH_IMAGE, &[font, u32::from(b'A'), IMAGE]);
    assert!(pixels(&m).iter().zip(&once).all(|(&twice, &p)| twice == (2 * p as u32).min(255) as u8));

    // 4 bits, at an odd x: the same levels, the even pixel in the low nibble.
    image(&mut m, 0, 3 * 64, 3 * 64);
    call(&mut k, &mut c, &mut m, GET_CHAR_GLYPH_IMAGE, &[font, u32::from(b'A'), IMAGE]);
    let packed = pixels(&m);
    for y in 0..32 {
        for x in 1..64 {
            let nibble = packed[y * 64 + x / 2] >> (4 * (x & 1)) & 15;
            assert_eq!(nibble * 17, once[y * 64 + x - 1], "({x}, {y})");
        }
    }

    // 24 and 32 bits draw nothing; the clip keeps two columns; half a pixel to the right spreads to one more.
    image(&mut m, 3, 2 * 64, 3 * 64);
    assert_eq!(call(&mut k, &mut c, &mut m, GET_CHAR_GLYPH_IMAGE, &[font, u32::from(b'A'), IMAGE]), 0);
    assert!(pixels(&m).iter().all(|&p| p == 0));
    image(&mut m, 2, 2 * 64, 3 * 64);
    let clip = [font, u32::from(b'A'), IMAGE, 0, 0, 2 + 2, u32::MAX];
    call(&mut k, &mut c, &mut m, GET_CHAR_GLYPH_IMAGE_CLIP, &clip);
    let clipped = pixels(&m);
    assert!(clipped.iter().enumerate().all(|(i, &p)| p == if i % 64 < 4 { once[i] } else { 0 }));
    image(&mut m, 2, 2 * 64 + 32, 3 * 64);
    call(&mut k, &mut c, &mut m, GET_CHAR_GLYPH_IMAGE, &[font, u32::from(b'A'), IMAGE]);
    let column = |p: &[u8], x: i32| (0..32).map(|y| u32::from(p[y * 64 + x as usize])).sum::<u32>();
    assert!(column(&pixels(&m), 2 + width) > 0 && column(&once, 2 + width) == 0);
}

#[test]
fn a_character_the_font_lacks_is_the_alternative_and_one_before_its_first_is_nothing() {
    let (mut k, mut c, mut m) = runtime();
    let lib = library(&mut k, &mut c, &mut m, 1);
    let font = call(&mut k, &mut c, &mut m, OPEN, &[lib, 1, 0, ERROR]);
    let info = |k: &mut Kernel, c: &mut Cpu, m: &mut Memory, code: u32| {
        call(k, c, m, GET_CHAR_INFO, &[font, code, INFO]);
        m.read_copy(INFO, 0x3c).unwrap()
    };
    let underscore = info(&mut k, &mut c, &mut m, 0x5f);
    assert_eq!(info(&mut k, &mut c, &mut m, 0x3042), underscore, "hiragana a: the alternative, '_'");
    assert_eq!(info(&mut k, &mut c, &mut m, 0x10), vec![0; 0x3c], "before the space");
    assert_eq!(call(&mut k, &mut c, &mut m, SET_ALT_CHARACTER_CODE, &[lib, u32::from(b'?')]), 0);
    assert_eq!(info(&mut k, &mut c, &mut m, 0x3042), info(&mut k, &mut c, &mut m, u32::from(b'?')));
    assert_eq!(m.read_u16(lib + 0x48).unwrap(), u16::from(b'?'), "kept in the library's header");
}
