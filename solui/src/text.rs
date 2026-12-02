//! Text from the glyph atlas baked at build time (build.rs): Figtree in the
//! styles of the type scale.

// The whole type scale is baked; not every style or metric is used yet.
#![allow(dead_code)]

#[derive(Debug)]
pub struct Glyph {
    pub c: char,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    /// From the pen position on the baseline to the bitmap's top left.
    pub left: i16,
    pub top: i16,
    pub advance: f32,
}

pub struct Style {
    pub size: f32,
    pub weight: f32,
    /// Its figures are tabular (font-variant-numeric: tabular-nums).
    pub tabular: bool,
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    pub glyphs: &'static [Glyph],
    /// (left, right, adjustment in px), sorted.
    pub kern: &'static [(char, char, f32)],
    pub index: std::sync::OnceLock<Index>,
}

/// The characters whose glyphs Index finds without a search: Latin-1 and
/// Latin Extended-A and B, Polish's letters among them.
const LATIN: usize = 0x250;

/// Where a style's glyphs and pairs are, made the first time it sets text:
/// a search for each glyph and each pair took a third of laying a screen out.
pub struct Index {
    /// Each character's glyph's index in glyphs, plus one (0: none).
    latin: Vec<u16>,
    /// Each glyph's pairs as the left one, in kern: from, to.
    pairs: Vec<(u32, u32)>,
}

impl Index {
    fn new(style: &Style) -> Index {
        let mut latin = vec![0u16; LATIN];
        for (i, g) in style.glyphs.iter().enumerate() {
            if let Some(slot) = latin.get_mut(g.c as usize) {
                *slot = i as u16 + 1;
            }
        }
        let kern = style.kern;
        let pairs = style
            .glyphs
            .iter()
            .map(|g| (kern.partition_point(|p| p.0 < g.c) as u32, kern.partition_point(|p| p.0 <= g.c) as u32))
            .collect();
        Index { latin, pairs }
    }

    /// A character's glyph's index in the style's glyphs.
    fn glyph(&self, glyphs: &[Glyph], c: char) -> Option<usize> {
        match self.latin.get(c as usize) {
            Some(&i) => i.checked_sub(1).map(usize::from),
            None => glyphs.binary_search_by_key(&c, |g| g.c).ok(),
        }
    }

    /// The kerning between the glyph at i and a character after it.
    fn kern(&self, kern: &[(char, char, f32)], i: usize, c: char) -> f32 {
        let (from, to) = self.pairs[i];
        let pairs = &kern[from as usize..to as usize];
        pairs.binary_search_by_key(&c, |p| p.1).map_or(0.0, |j| pairs[j].2)
    }
}

include!(concat!(env!("OUT_DIR"), "/fonts.rs"));

/// The index in STYLES of a font size and weight, with tabular figures or
/// not (build.rs bakes them).
pub fn style(size: f32, weight: f32, tabular: bool) -> usize {
    STYLES
        .iter()
        .position(|s| s.size == size && s.weight == weight && s.tabular == tabular)
        .unwrap_or_else(|| panic!("no style of {size} px at weight {weight} (build.rs, STYLES)"))
}

/// The index in ICONS of an icon baked at a size (build.rs lists them).
pub fn icon(name: &str, size: u32) -> usize {
    ICON_KEYS
        .iter()
        .position(|&key| key == (name, size))
        .unwrap_or_else(|| panic!("icon {name} is not baked at {size} px (build.rs, ICONS)"))
}

/// The atlas: ATLAS_W x ATLAS_H, 8-bit coverage.
pub static ATLAS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/atlas.bin"));

/// A run of text shaped once: where each glyph's pen starts, and the run's
/// width (as Style::width has it).
#[derive(Clone, Debug, Default)]
pub struct Shaped {
    pub width: f32,
    pub glyphs: Vec<(f32, &'static Glyph)>,
}

impl Style {
    /// A run's glyphs and their places, to draw again without shaping again.
    pub fn shape(&'static self, text: &str, tracking: f32) -> Shaped {
        let glyphs: Vec<(f32, &'static Glyph)> = self.layout(text, tracking).collect();
        let width = glyphs.last().map_or(0.0, |&(x, g)| x + g.advance);
        Shaped { width, glyphs }
    }

    fn index(&self) -> &Index {
        self.index.get_or_init(|| Index::new(self))
    }

    pub fn glyph(&self, c: char) -> Option<&Glyph> {
        self.index().glyph(self.glyphs, c).map(|i| &self.glyphs[i])
    }

    pub fn kern(&self, a: char, b: char) -> f32 {
        let index = self.index();
        index.glyph(self.glyphs, a).map_or(0.0, |i| index.kern(self.kern, i, b))
    }

    /// Advance widths, kerning and tracking (in em, like CSS letter-spacing)
    /// for a run of text; characters not in the atlas are skipped.
    pub fn layout(&self, text: &str, tracking: f32) -> impl Iterator<Item = (f32, &Glyph)> {
        let index = self.index();
        let mut pen = 0.0;
        let mut prev = None;
        text.chars().filter_map(move |c| {
            let i = index.glyph(self.glyphs, c)?;
            if let Some(p) = prev {
                pen += index.kern(self.kern, p, c);
            }
            let g = &self.glyphs[i];
            let at = pen;
            pen += g.advance + tracking * self.size;
            prev = Some(i);
            Some((at, g))
        })
    }

    pub fn width(&self, text: &str, tracking: f32) -> f32 {
        self.layout(text, tracking).last().map_or(0.0, |(x, g)| x + g.advance)
    }

    /// The text as it fits in max_w: cut short and ended with an ellipsis
    /// when too wide, like CSS text-overflow: ellipsis.
    pub fn fit<'a>(&self, text: &'a str, tracking: f32, max_w: f32) -> std::borrow::Cow<'a, str> {
        if self.width(text, tracking) <= max_w {
            return text.into();
        }
        let ellipsis = self.glyph('…').map_or(0.0, |g| g.advance);
        // Byte offsets of the characters layout() keeps.
        let offsets = text.char_indices().filter(|&(_, c)| self.glyph(c).is_some()).map(|(i, _)| i);
        let mut end = 0;
        for ((x, g), i) in self.layout(text, tracking).zip(offsets) {
            if x + g.advance + ellipsis > max_w {
                break;
            }
            end = i + g.c.len_utf8();
        }
        format!("{}…", text[..end].trim_end()).into()
    }
}
