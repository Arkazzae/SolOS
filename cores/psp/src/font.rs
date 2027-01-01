//! The font library (sceLibFont): the PSP's system fonts, drawn from the core's own glyphs.
//!
//! Games bring Sony's libfont.prx on their discs. It reads the list of fonts from the system registry and the
//! fonts from flash0, both Sony's, so here the module is loaded but not run and its library is served instead:
//! the PSP's 18 system fonts (jpn0, ltn0 to ltn15, kr0) by their registry entries, each drawn from one of the
//! eight faces in font/latin.bin, Figtree (SIL Open Font License, font/OFL.txt) rendered by
//! tools/generate-font.py. The serif fonts draw the sans-serif faces, and Japanese and Korean text, which those
//! faces do not have, draws the alternative character.
//!
//! A library and its fonts live in kernel memory rather than through the game's allocator. The handles, the
//! structures at them, the results and the drawing rules (16 levels added to the buffer with saturation, the
//! horizontal sub-pixel blend, the formats that draw nothing): PPSSPP's sceFont and PGF and their PSP-1000
//! measurements.

use crate::{Cpu, Import, Memory, MemoryError};
use std::collections::BTreeMap;

const OUT_OF_MEMORY: u32 = 0x8046_0001;
const INVALID_LIBRARY: u32 = 0x8046_0002;
const INVALID_PARAMETER: u32 = 0x8046_0003;
const TOO_MANY_OPEN_FONTS: u32 = 0x8046_0009;
const BAD_ADDRESS: u32 = 0x8002_00d3;
const INVALID_ARGUMENT: u32 = 0x8002_00d2;

const NEW_LIB: u32 = 0x67f1_7ed7;
const DONE_LIB: u32 = 0x574b_6fbc;
const GET_NUM_FONT_LIST: u32 = 0x27f6_e642;
const GET_FONT_LIST: u32 = 0xbc75_d85b;
const FIND_OPTIMUM_FONT: u32 = 0x099e_f33c;
const FIND_FONT: u32 = 0x681e_61a7;
const GET_FONT_INFO_BY_INDEX: u32 = 0x5333_322d;
const OPEN: u32 = 0xa834_319d;
const OPEN_USER_FILE: u32 = 0x57fc_b733;
const OPEN_USER_MEMORY: u32 = 0xbb8e_7fe6;
const CLOSE: u32 = 0x3aea_8cb6;
const GET_FONT_INFO: u32 = 0x0da7_535e;
const GET_CHAR_INFO: u32 = 0xdcc8_0c2f;
const GET_CHAR_IMAGE_RECT: u32 = 0x5c3e_4a9e;
const GET_CHAR_GLYPH_IMAGE: u32 = 0x980f_4895;
const GET_CHAR_GLYPH_IMAGE_CLIP: u32 = 0xca1e_6945;
const SET_ALT_CHARACTER_CODE: u32 = 0xee23_2411;
const FLUSH: u32 = 0x02d7_f94b;

/// Where libraries go: kernel memory no game allocates from, a library to each LIBRARY_SIZE.
const AREA: u32 = 0x0810_0000;
const LIBRARIES: u32 = 16;
const LIBRARY_SIZE: u32 = 0x4000;
/// A library's header, then its fonts' records, their caches and the list of system fonts' styles.
const HEADER: u32 = 0x4c;
const FONT_RECORD: u32 = 0x4c;
const FONT_CACHE: u32 = 0x230;
const STYLE_SIZE: u32 = 0xa8;
const MAX_FONTS: u32 = 9;
const MAX_REFERENCES: u32 = 4;
const DEFAULT_ALT_CHARACTER: u16 = 0x5f;
const DEFAULT_RESOLUTION: f32 = 128.0;

const SANS: u16 = 1;
const SERIF: u16 = 2;
const REGULAR: u16 = 1;
const ITALIC: u16 = 2;
const BOLD: u16 = 5;
const BOLD_ITALIC: u16 = 6;
const DEMI_BOLD: u16 = 103;
const JAPANESE: u16 = 1;
const LATIN: u16 = 2;
const KOREAN: u16 = 3;

/// A system font as the PSP's registry lists it: size in 64ths of a point, family, style, language,
/// country, file and name.
struct SystemFont {
    size: u32,
    family: u16,
    style: u16,
    language: u16,
    country: u16,
    file: &'static str,
    name: &'static str,
}

const fn system(size: u32, family: u16, style: u16, language: u16, country: u16, file: &'static str) -> SystemFont {
    let name = match (language, family) {
        (JAPANESE, _) => "FTT-NewRodin Pro DB",
        (KOREAN, _) => "AsiaNHH(512Johab)",
        (_, SANS) => "FTT-NewRodin Pro Latin",
        _ => "FTT-Matisse Pro Latin",
    };
    SystemFont { size, family, style, language, country, file, name }
}

const LARGE: u32 = 0x288;
const SMALL: u32 = 0x1c0;
const SYSTEM_FONTS: [SystemFont; 18] = [
    system(LARGE, SANS, DEMI_BOLD, JAPANESE, 1, "jpn0.pgf"),
    system(LARGE, SANS, REGULAR, LATIN, 1, "ltn0.pgf"),
    system(LARGE, SERIF, REGULAR, LATIN, 1, "ltn1.pgf"),
    system(LARGE, SANS, ITALIC, LATIN, 1, "ltn2.pgf"),
    system(LARGE, SERIF, ITALIC, LATIN, 1, "ltn3.pgf"),
    system(LARGE, SANS, BOLD, LATIN, 1, "ltn4.pgf"),
    system(LARGE, SERIF, BOLD, LATIN, 1, "ltn5.pgf"),
    system(LARGE, SANS, BOLD_ITALIC, LATIN, 1, "ltn6.pgf"),
    system(LARGE, SERIF, BOLD_ITALIC, LATIN, 1, "ltn7.pgf"),
    system(SMALL, SANS, REGULAR, LATIN, 1, "ltn8.pgf"),
    system(SMALL, SERIF, REGULAR, LATIN, 1, "ltn9.pgf"),
    system(SMALL, SANS, ITALIC, LATIN, 1, "ltn10.pgf"),
    system(SMALL, SERIF, ITALIC, LATIN, 1, "ltn11.pgf"),
    system(SMALL, SANS, BOLD, LATIN, 1, "ltn12.pgf"),
    system(SMALL, SERIF, BOLD, LATIN, 1, "ltn13.pgf"),
    system(SMALL, SANS, BOLD_ITALIC, LATIN, 1, "ltn14.pgf"),
    system(SMALL, SERIF, BOLD_ITALIC, LATIN, 1, "ltn15.pgf"),
    system(LARGE, SANS, REGULAR, KOREAN, 3, "kr0.pgf"),
];

impl SystemFont {
    /// The face that draws it: the size's regular, italic, bold or bold italic.
    fn face(&self) -> usize {
        let style = match self.style {
            ITALIC => 1,
            BOLD | DEMI_BOLD => 2,
            BOLD_ITALIC => 3,
            _ => 0,
        };
        if self.size == SMALL { 4 + style } else { style }
    }

    /// Its style record (0xa8 bytes): sizes and resolutions in points and dpi, then the codes and names.
    fn style_record(&self) -> [u8; STYLE_SIZE as usize] {
        let mut record = [0; STYLE_SIZE as usize];
        let points = self.size as f32 / 64.0;
        for (i, value) in [points, points, DEFAULT_RESOLUTION, DEFAULT_RESOLUTION, 0.0].into_iter().enumerate() {
            record[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (i, value) in [self.family, self.style, 0, self.language, 0, self.country].into_iter().enumerate() {
            record[0x14 + i * 2..0x16 + i * 2].copy_from_slice(&value.to_le_bytes());
        }
        record[0x20..0x20 + self.name.len()].copy_from_slice(self.name.as_bytes());
        record[0x60..0x60 + self.file.len()].copy_from_slice(self.file.as_bytes());
        record
    }
}

#[derive(Clone, Copy, Debug)]
struct Glyph {
    width: u32,
    height: u32,
    left: i32,
    top: i32,
    advance: i32,
    offset: usize,
}

/// One face of font/latin.bin: its glyphs by code and their nibbles.
struct Face {
    pixels: f32,
    glyphs: BTreeMap<u16, Glyph>,
    bitmap: &'static [u8],
}

static LATIN_FACES: &[u8] = include_bytes!("font/latin.bin");

fn faces() -> &'static [Face] {
    static FACES: std::sync::OnceLock<Vec<Face>> = std::sync::OnceLock::new();
    FACES.get_or_init(|| {
        let data = LATIN_FACES;
        let u16_at = |at: usize| u16::from_le_bytes([data[at], data[at + 1]]);
        let u32_at = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        assert_eq!(&data[..4], b"SOLF", "font/latin.bin");
        (0..usize::from(u16_at(6)))
            .map(|face| {
                let at = 8 + face * 16;
                let pixels = f32::from_bits(u32_at(at));
                let (count, table, bitmap) = (usize::from(u16_at(at + 6)), u32_at(at + 8) as usize, u32_at(at + 12));
                let glyphs = (0..count)
                    .map(|i| {
                        let g = table + i * 12;
                        let glyph = Glyph {
                            width: u32::from(data[g + 2]),
                            height: u32::from(data[g + 3]),
                            left: i32::from(data[g + 4] as i8),
                            top: i32::from(data[g + 5] as i8),
                            advance: i32::from(u16_at(g + 6)),
                            offset: u32_at(g + 8) as usize,
                        };
                        (u16_at(g), glyph)
                    })
                    .collect();
                Face { pixels, glyphs, bitmap: &data[bitmap as usize..] }
            })
            .collect()
    })
}

/// The faces a host's own text uses (`host::dialogs`): 18 pixels to the em, or 12.4; regular or bold.
fn host_face(large: bool, bold: bool) -> &'static Face {
    &faces()[usize::from(!large) * 4 + usize::from(bold) * 2]
}

/// A character's code in the faces: past the 16-bit range, the alternative.
fn host_code(c: char) -> u16 {
    u16::try_from(u32::from(c)).unwrap_or(u16::from(b'?'))
}

/// How far `text` advances in a host face, in pixels.
pub fn text_width(text: &str, large: bool, bold: bool) -> i32 {
    let face = host_face(large, bold);
    let advance: i32 = text.chars().filter_map(|c| face.glyph(host_code(c), u16::from(b'?'))).map(|g| g.advance).sum();
    (advance + 32) / 64
}

/// Draws `text` into an RGBA picture `width` pixels wide in the core's own faces (Figtree), for what a host
/// draws over the game (`host::dialogs`): each glyph's 16 levels blend `color` over the picture. `x` is
/// where the text starts and `baseline` the row it stands on; characters the faces lack draw as '?'.
/// Returns the advance in pixels.
pub fn draw_text(
    rgba: &mut [u8],
    width: usize,
    (x, baseline): (i32, i32),
    text: &str,
    (large, bold): (bool, bool),
    color: [u8; 3],
) -> i32 {
    let face = host_face(large, bold);
    let height = (rgba.len() / 4 / width.max(1)) as i32;
    // The pen in 64ths of a pixel, as the faces' advances are.
    let mut pen = x * 64;
    for c in text.chars() {
        let Some(glyph) = face.glyph(host_code(c), u16::from(b'?')) else {
            continue;
        };
        let left = (pen + 32) / 64 + glyph.left;
        let top = baseline - glyph.top;
        for row in 0..glyph.height as i32 {
            let y = top + row;
            if y < 0 || y >= height {
                continue;
            }
            for column in 0..glyph.width as i32 {
                let x = left + column;
                let level = face.level(&glyph, column, row);
                if level == 0 || x < 0 || x >= width as i32 {
                    continue;
                }
                let at = (y as usize * width + x as usize) * 4;
                for (channel, &value) in rgba[at..at + 3].iter_mut().zip(&color) {
                    *channel = ((u32::from(value) * level + u32::from(*channel) * (15 - level)) / 15) as u8;
                }
            }
        }
        pen += glyph.advance;
    }
    (pen + 32) / 64 - x
}

impl Face {
    /// The glyph for a code: below the first glyph nothing, a code the face lacks the alternative.
    fn glyph(&self, code: u16, alternative: u16) -> Option<Glyph> {
        let first = *self.glyphs.keys().next()?;
        if code < first {
            return None;
        }
        self.glyphs.get(&code).or_else(|| self.glyphs.get(&alternative)).copied()
    }

    fn level(&self, glyph: &Glyph, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= glyph.width as i32 || y >= glyph.height as i32 {
            return 0;
        }
        let index = glyph.offset * 2 + (y as u32 * glyph.width + x as u32) as usize;
        u32::from(self.bitmap[index / 2] >> (4 * (index & 1)) & 15)
    }

    /// The face's FontInfo metrics, in 26.6 fixed point: maxima of the glyphs' boxes and advances.
    fn metrics(&self) -> [i32; 10] {
        let glyphs = || self.glyphs.values();
        let width = glyphs().map(|g| g.width as i32).max().unwrap_or(0) * 64;
        let height = glyphs().map(|g| g.height as i32).max().unwrap_or(0) * 64;
        let ascender = glyphs().map(|g| g.top).max().unwrap_or(0) * 64;
        let descender = glyphs().map(|g| g.top - g.height as i32).min().unwrap_or(0) * 64;
        let left = glyphs().map(|g| g.left).max().unwrap_or(0) * 64;
        let advance = glyphs().map(|g| g.advance).max().unwrap_or(0);
        let vertical = (self.pixels * 64.0).round() as i32;
        [width, height, ascender, descender, left, ascender, -width / 2, ascender, advance, vertical]
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Slot {
    font: Option<usize>,
    references: u32,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Library {
    slots: Vec<Slot>,
    alternative: u16,
}

#[derive(Debug)]
pub enum FontError {
    Memory(MemoryError),
    Unsupported(&'static str),
}
impl From<MemoryError> for FontError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}
impl std::fmt::Display for FontError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => error.fmt(f),
            Self::Unsupported(what) => write!(f, "font library: {what} is not supported"),
        }
    }
}
impl std::error::Error for FontError {}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Fonts {
    /// Libraries by their address in AREA.
    libraries: BTreeMap<u32, Library>,
}

fn pointer(memory: &Memory, address: u32, len: usize) -> bool {
    address != 0 && memory.check_range(address, len).is_ok()
}

impl Fonts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn supports(import: &Import) -> bool {
        import.library == "sceLibFont"
            && matches!(
                import.nid,
                NEW_LIB
                    | DONE_LIB
                    | GET_NUM_FONT_LIST
                    | GET_FONT_LIST
                    | FIND_OPTIMUM_FONT
                    | FIND_FONT
                    | GET_FONT_INFO_BY_INDEX
                    | OPEN
                    | OPEN_USER_FILE
                    | OPEN_USER_MEMORY
                    | CLOSE
                    | GET_FONT_INFO
                    | GET_CHAR_INFO
                    | GET_CHAR_IMAGE_RECT
                    | GET_CHAR_GLYPH_IMAGE
                    | GET_CHAR_GLYPH_IMAGE_CLIP
                    | SET_ALT_CHARACTER_CODE
                    | FLUSH
            )
    }

    /// A font handle's library and slot: the slot's record inside the library's block.
    fn slot_of(&self, handle: u32) -> Option<(u32, usize)> {
        let (&library, fonts) = self.libraries.range(..=handle).next_back()?;
        let offset = handle.checked_sub(library + HEADER)?;
        let slot = (offset / FONT_RECORD) as usize;
        (offset % FONT_RECORD == 0 && slot < fonts.slots.len()).then_some((library, slot))
    }

    /// The system font a handle has open (or had: a closed font still answers its queries).
    fn font_of(&self, handle: u32) -> Option<(usize, u16)> {
        let (library, slot) = self.slot_of(handle)?;
        let library = &self.libraries[&library];
        Some((library.slots[slot].font?, library.alternative))
    }

    fn new_library(&mut self, parameters: u32, error: u32, memory: &mut Memory) -> Result<u32, FontError> {
        if !pointer(memory, parameters, 44) || !pointer(memory, error, 4) {
            return Ok(BAD_ADDRESS);
        }
        let words: Vec<u32> = (0..11).map(|i| memory.read_u32(parameters + i * 4)).collect::<Result<_, _>>()?;
        if memory.check_range(words[3], 4).is_err() || memory.check_range(words[4], 4).is_err() {
            memory.write_u32(error, INVALID_PARAMETER)?;
            return Ok(0);
        }
        let Some(address) = (0..LIBRARIES).map(|i| AREA + i * LIBRARY_SIZE).find(|a| !self.libraries.contains_key(a))
        else {
            memory.write_u32(error, OUT_OF_MEMORY)?;
            return Ok(0);
        };
        let count = words[1].min(MAX_FONTS);
        // The library's header as the PSP's: the parameters, where its fonts' records and the system
        // fonts' styles are, the resolution and the alternative character.
        memory.fill(address, LIBRARY_SIZE as usize, 0)?;
        for (i, word) in words.iter().enumerate() {
            memory.write_u32(address + i as u32 * 4, *word)?;
        }
        let styles = address + HEADER + count * (FONT_RECORD + FONT_CACHE);
        memory.write_u32(address + 0x2c, address + HEADER)?;
        memory.write_u32(address + 0x30, address + HEADER + count * FONT_RECORD)?;
        memory.write_u32(address + 0x38, DEFAULT_RESOLUTION.to_bits())?;
        memory.write_u32(address + 0x3c, DEFAULT_RESOLUTION.to_bits())?;
        memory.write_u32(address + 0x40, SYSTEM_FONTS.len() as u32)?;
        memory.write_u32(address + 0x44, styles)?;
        memory.write_u16(address + 0x48, DEFAULT_ALT_CHARACTER)?;
        for (i, font) in SYSTEM_FONTS.iter().enumerate() {
            memory.load(styles + i as u32 * STYLE_SIZE, &font.style_record())?;
        }
        let slots = vec![Slot::default(); count as usize];
        self.libraries.insert(address, Library { slots, alternative: DEFAULT_ALT_CHARACTER });
        memory.write_u32(error, 0)?;
        Ok(address)
    }

    fn open(&mut self, library: u32, index: u32, error: u32, memory: &mut Memory) -> Result<u32, FontError> {
        if !pointer(memory, error, 4) {
            return Ok(u32::MAX);
        }
        let Some(fonts) = self.libraries.get_mut(&library) else {
            memory.write_u32(error, INVALID_LIBRARY)?;
            return Ok(0);
        };
        let index = index as usize;
        if index >= SYSTEM_FONTS.len() {
            memory.write_u32(error, INVALID_PARAMETER)?;
            return Ok(0);
        }
        // A font already open is opened again (up to four times), else it takes the first free slot.
        let slot = fonts
            .slots
            .iter()
            .position(|s| s.font == Some(index) && s.references > 0)
            .or_else(|| fonts.slots.iter().position(|s| s.references == 0));
        let Some(slot) = slot.filter(|&s| fonts.slots[s].references < MAX_REFERENCES) else {
            memory.write_u32(error, TOO_MANY_OPEN_FONTS)?;
            return Ok(0);
        };
        fonts.slots[slot].font = Some(index);
        fonts.slots[slot].references += 1;
        memory.write_u32(error, 0)?;
        Ok(library + HEADER + slot as u32 * FONT_RECORD)
    }

    /// The style a game asks for against each system font: every field it sets must match, and of those the
    /// nearest in size (FindOptimumFont), or one exactly that size (FindFont).
    fn find(&self, library: u32, style: u32, error: u32, optimum: bool, memory: &mut Memory) -> Result<u32, FontError> {
        if !pointer(memory, error, 4) {
            return Ok(INVALID_ARGUMENT);
        }
        if !self.libraries.contains_key(&library) {
            memory.write_u32(error, INVALID_LIBRARY)?;
            return Ok(0);
        }
        if !pointer(memory, style, STYLE_SIZE as usize) {
            // FindOptimumFont answers a bad style with the library's error, as the PSP's does.
            memory.write_u32(error, if optimum { INVALID_LIBRARY } else { INVALID_PARAMETER })?;
            return Ok(0);
        }
        let wanted = memory.read_copy(style, STYLE_SIZE as usize)?;
        let f32_at = |at: usize| f32::from_le_bytes(wanted[at..at + 4].try_into().unwrap());
        let u16_at = |at: usize| u16::from_le_bytes([wanted[at], wanted[at + 1]]);
        let text = |at: usize| wanted[at..at + 64].split(|&b| b == 0).next().unwrap_or_default();
        let (height, width) = (f32_at(0), f32_at(4));
        let resolution = if f32_at(8) > 0.0 { f32_at(8) } else { DEFAULT_RESOLUTION };
        let matches = |font: &SystemFont| -> Option<bool> {
            let mut good = false;
            for (asked, has) in [(0x14, font.family), (0x16, font.style), (0x1a, font.language), (0x1e, font.country)] {
                if u16_at(asked) != 0 {
                    if u16_at(asked) != has {
                        return None;
                    }
                    good = true;
                }
            }
            for (asked, has) in [(text(0x20), font.name), (text(0x60), font.file)] {
                if !asked.is_empty() {
                    if asked != has.as_bytes() {
                        return None;
                    }
                    good = true;
                }
            }
            Some(good)
        };
        let distance = |font: &SystemFont| (DEFAULT_RESOLUTION * font.size as f32 / 64.0 - resolution * height).abs();
        let result = if optimum {
            let (mut best, mut nearest, mut nearest_distance) = (None, None, f32::INFINITY);
            for (i, font) in SYSTEM_FONTS.iter().enumerate() {
                let Some(good) = matches(font) else { continue };
                // The PSP compares a vertical size against the horizontal one too.
                if (height > 0.0 || width > 0.0) && distance(font) < nearest_distance {
                    nearest_distance = distance(font);
                    nearest = Some(i);
                }
                if good {
                    best = Some(i);
                }
            }
            nearest.or(best).unwrap_or(0) as u32
        } else {
            SYSTEM_FONTS
                .iter()
                .position(|font| matches(font).is_some() && height > 0.0 && distance(font) <= 0.001)
                .map_or(u32::MAX, |i| i as u32)
        };
        memory.write_u32(error, 0)?;
        Ok(result)
    }

    fn font_info(&self, handle: u32, info: u32, memory: &mut Memory) -> Result<u32, FontError> {
        if !pointer(memory, info, 0x108) {
            return Ok(INVALID_PARAMETER);
        }
        let Some((index, _)) = self.font_of(handle) else {
            return Ok(INVALID_PARAMETER);
        };
        let font = &SYSTEM_FONTS[index];
        let face = &faces()[font.face()];
        let metrics = face.metrics();
        let mut record = vec![0u8; 0x108];
        for (i, value) in metrics.iter().enumerate() {
            record[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
            record[0x28 + i * 4..0x2c + i * 4].copy_from_slice(&(*value as f32 / 64.0).to_le_bytes());
        }
        record[0x50..0x52].copy_from_slice(&((metrics[0] / 64) as i16).to_le_bytes());
        record[0x52..0x54].copy_from_slice(&((metrics[1] / 64) as i16).to_le_bytes());
        record[0x54..0x58].copy_from_slice(&(face.glyphs.len() as u32).to_le_bytes());
        record[0x5c..0x5c + STYLE_SIZE as usize].copy_from_slice(&font.style_record());
        record[0x104] = 4;
        memory.load(info, &record)?;
        Ok(0)
    }

    /// CharInfo (0x3c bytes): the bitmap's size and offset from the pen, then the metrics in 26.6. A code
    /// before the font's first glyph, or with neither it nor the alternative in the font, is all zeros.
    fn char_info(&self, handle: u32, code: u32, info: u32, memory: &mut Memory) -> Result<u32, FontError> {
        if !pointer(memory, info, 0x3c) {
            return Ok(INVALID_PARAMETER);
        }
        let Some((index, alternative)) = self.font_of(handle) else {
            return Ok(INVALID_PARAMETER);
        };
        let face = &faces()[SYSTEM_FONTS[index].face()];
        let mut record = [0u8; 0x3c];
        if let Some(g) = face.glyph(code as u16, alternative) {
            let (width, height) = (g.width as i32, g.height as i32);
            let vertical = (face.pixels * 64.0).round() as i32;
            let values = [
                width,
                height,
                g.left,
                g.top,
                width * 64,
                height * 64,
                g.top * 64,
                (g.top - height) * 64,
                g.left * 64,
                g.top * 64,
                -width * 32,
                0,
                g.advance,
                vertical,
            ];
            for (i, value) in values.iter().enumerate() {
                record[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        memory.load(info, &record)?;
        Ok(0)
    }

    fn image_rect(&self, handle: u32, code: u32, rect: u32, memory: &mut Memory) -> Result<u32, FontError> {
        let Some((index, alternative)) = self.font_of(handle) else {
            return Ok(INVALID_PARAMETER);
        };
        if !pointer(memory, rect, 4) {
            return Ok(INVALID_PARAMETER);
        }
        let glyph = faces()[SYSTEM_FONTS[index].face()].glyph(code as u16, alternative);
        let (width, height) = glyph.map_or((0, 0), |g| (g.width as u16, g.height as u16));
        memory.write_u16(rect, width)?;
        memory.write_u16(rect + 2, height)?;
        Ok(0)
    }

    /// Draws a glyph into the game's GlyphImage buffer at its 26.6 position, inside the clip rectangle (a
    /// negative edge does not clip). The PSP draws 4- and 8-bit buffers only, adding each level to the pixel
    /// with saturation; a position between pixels blends each one with its left neighbour, and a vertical
    /// fraction is dropped.
    fn draw(&self, handle: u32, code: u32, image: u32, clip: [i32; 4], memory: &mut Memory) -> Result<u32, FontError> {
        if !pointer(memory, image, 0x18) {
            return Ok(INVALID_PARAMETER);
        }
        let Some((index, alternative)) = self.font_of(handle) else {
            return Ok(INVALID_PARAMETER);
        };
        let face = &faces()[SYSTEM_FONTS[index].face()];
        let Some(glyph) = face.glyph(code as u16, alternative) else {
            return Ok(0);
        };
        let format = memory.read_u32(image)?;
        if glyph.width == 0 || glyph.height == 0 || !matches!(format, 0 | 2) {
            return Ok(0);
        }
        let (x64, y64) = (memory.read_u32(image + 4)? as i32, memory.read_u32(image + 8)? as i32);
        let (buffer_width, buffer_height) = (i32::from(memory.read_u16(image + 12)?), i32::from(memory.read_u16(image + 14)?));
        let pitch = u32::from(memory.read_u16(image + 16)?);
        let buffer = memory.read_u32(image + 20)?;
        let (x, y, fraction) = (x64 >> 6, y64 >> 6, x64 & 63);
        let [clip_x, clip_y, clip_width, clip_height] = clip;
        let (clip_x, clip_y) = (clip_x.max(0), clip_y.max(0));
        let clip_width = if clip_width < 0 { 8192 } else { clip_width };
        let clip_height = if clip_height < 0 { 8192 } else { clip_height };
        let scale = if format == 0 { 1 } else { 17 };
        let (width, height) = (glyph.width as i32, glyph.height as i32);
        let x_end = (clip_x + clip_width - x).min(width + i32::from(fraction > 0));
        let y_end = (clip_y + clip_height - y).min(height);
        for row in clip_y.max(y) - y..y_end {
            for column in clip_x.max(x) - x..x_end {
                let left = (face.level(&glyph, column - 1, row) * scale) as i32;
                let here = (face.level(&glyph, column, row) * scale) as i32;
                let level = left * fraction / 64 + (here * (64 - fraction) + 63) / 64;
                let (px, py) = (x + column, y + row);
                if level == 0 || px < 0 || py < 0 || px >= buffer_width || py >= buffer_height {
                    continue;
                }
                let address = buffer.wrapping_add(py as u32 * pitch + if format == 0 { px as u32 / 2 } else { px as u32 });
                let Ok(old) = memory.read_u8(address) else { continue };
                let new = if format == 0 {
                    let shift = if px & 1 == 1 { 4 } else { 0 };
                    let sum = (i32::from(old >> shift & 15) + level).min(15) as u8;
                    old & !(15 << shift) | sum << shift
                } else {
                    (i32::from(old) + level).min(255) as u8
                };
                memory.write_u8(address, new)?;
            }
        }
        Ok(0)
    }

    pub fn invoke(&mut self, import: &Import, cpu: &Cpu, memory: &mut Memory) -> Result<u32, FontError> {
        let a = [cpu.r[4], cpu.r[5], cpu.r[6], cpu.r[7], cpu.r[8], cpu.r[9], cpu.r[10]];
        match import.nid {
            NEW_LIB => self.new_library(a[0], a[1], memory),
            DONE_LIB => {
                self.libraries.remove(&a[0]);
                Ok(0)
            }
            GET_NUM_FONT_LIST => {
                if !pointer(memory, a[1], 4) {
                    return Ok(INVALID_PARAMETER);
                }
                let known = self.libraries.contains_key(&a[0]);
                memory.write_u32(a[1], if known { 0 } else { INVALID_LIBRARY })?;
                Ok(if known { SYSTEM_FONTS.len() as u32 } else { 0 })
            }
            GET_FONT_LIST => {
                if !self.libraries.contains_key(&a[0]) {
                    return Ok(INVALID_LIBRARY);
                }
                let count = (a[2] as i32).clamp(0, SYSTEM_FONTS.len() as i32) as u32;
                if !pointer(memory, a[1], (count.max(1) * STYLE_SIZE) as usize) {
                    return Ok(INVALID_PARAMETER);
                }
                for (i, font) in SYSTEM_FONTS.iter().take(count as usize).enumerate() {
                    memory.load(a[1] + i as u32 * STYLE_SIZE, &font.style_record())?;
                }
                Ok(0)
            }
            FIND_OPTIMUM_FONT => self.find(a[0], a[1], a[2], true, memory),
            FIND_FONT => self.find(a[0], a[1], a[2], false, memory),
            GET_FONT_INFO_BY_INDEX => {
                if !self.libraries.contains_key(&a[0]) {
                    return Ok(INVALID_LIBRARY);
                }
                if a[2] as usize >= SYSTEM_FONTS.len() || !pointer(memory, a[1], STYLE_SIZE as usize) {
                    return Ok(INVALID_PARAMETER);
                }
                memory.load(a[1], &SYSTEM_FONTS[a[2] as usize].style_record())?;
                Ok(0)
            }
            OPEN => self.open(a[0], a[1], a[3], memory),
            OPEN_USER_FILE => {
                // A system font by its flash0 path opens as Open does; any other file would be the game's own
                // PGF font, which this library cannot read yet.
                let path = memory.read_copy(a[1], 64).unwrap_or_default();
                let path = path.split(|&b| b == 0).next().unwrap_or_default();
                let name = path.strip_prefix(b"flash0:/font/").or_else(|| path.strip_prefix(b"flash0:font/"));
                match name.and_then(|name| SYSTEM_FONTS.iter().position(|f| f.file.as_bytes() == name)) {
                    Some(index) => self.open(a[0], index as u32, a[3], memory),
                    None => Err(FontError::Unsupported("a game's own PGF font file")),
                }
            }
            OPEN_USER_MEMORY => Err(FontError::Unsupported("a game's own PGF font in memory")),
            CLOSE => {
                if let Some((library, slot)) = self.slot_of(a[0]) {
                    let slot = &mut self.libraries.get_mut(&library).unwrap().slots[slot];
                    slot.references = slot.references.saturating_sub(1);
                }
                Ok(0)
            }
            GET_FONT_INFO => self.font_info(a[0], a[1], memory),
            GET_CHAR_INFO => self.char_info(a[0], a[1] & 0xffff, a[2], memory),
            GET_CHAR_IMAGE_RECT => self.image_rect(a[0], a[1] & 0xffff, a[2], memory),
            GET_CHAR_GLYPH_IMAGE => self.draw(a[0], a[1] & 0xffff, a[2], [-1; 4], memory),
            GET_CHAR_GLYPH_IMAGE_CLIP => {
                let clip = [a[3] as i32, a[4] as i32, a[5] as i32, a[6] as i32];
                self.draw(a[0], a[1] & 0xffff, a[2], clip, memory)
            }
            SET_ALT_CHARACTER_CODE => {
                let Some(library) = self.libraries.get_mut(&a[0]) else {
                    return Ok(INVALID_LIBRARY);
                };
                library.alternative = a[1] as u16;
                memory.write_u16(a[0] + 0x48, a[1] as u16)?;
                Ok(0)
            }
            FLUSH => Ok(if self.font_of(a[0]).is_some() { 0 } else { INVALID_PARAMETER }),
            _ => unreachable!(),
        }
    }
}
