//! Bakes the UI font into a glyph atlas at build time, so the device needs no
//! font rasteriser: Figtree, the brand book's typeface, at the sizes and
//! weights of the mockup's type scale, as 8-bit coverage, plus the metrics
//! and kerning to lay text out. Figtree keeps its kerning in GPOS, which
//! ab_glyph does not read, so the pairs come from there, each style's at its
//! weight: the kerning of a variable font varies with it.
//!
//! The font comes from the brand book (docs/brand/fonts), or from SOLUI_FONT
//! when the crate is built outside the source tree, as Buildroot does.
//!
//! Each style has a twin with tabular figures (font-variant-numeric:
//! tabular-nums, Figtree's tnum glyphs), which shares the rest of its glyphs.
//!
//! The atlas also holds the UI's icons and the logo (icons/icons.txt), each
//! rasterised at the one size it is shown at.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use ab_glyph::{Font, FontVec, OutlinedGlyph, PxScale, ScaleFont, VariableFont, point};
use kurbo::{BezPath, PathEl};
use ttf_parser::gpos::{Device, PairAdjustment, PositioningSubtable};
use ttf_parser::gsub::{SingleSubstitution, SubstitutionSubtable};
use ttf_parser::{Face, GlyphId, Tag};

/// Name, size in px (CSS font-size) and weight: the mockup's --t-* scale,
/// in the weights its screens use.
const STYLES: &[(&str, f32, f32)] = &[
    ("XS", 24.0, 400.0),
    ("XS_SEMI", 24.0, 600.0),
    ("XS_BOLD", 24.0, 700.0),
    ("XS_HEAVY", 24.0, 800.0),
    ("S", 30.0, 400.0),
    ("S_SEMI", 30.0, 600.0),
    ("S_BOLD", 30.0, 700.0),
    ("S_HEAVY", 30.0, 800.0),
    ("M", 40.0, 700.0),
    ("M_REGULAR", 40.0, 400.0),
    ("M_HEAVY", 40.0, 800.0),
    ("L", 56.0, 700.0),
    ("XL", 88.0, 700.0),
    ("XL_HEAVY", 88.0, 800.0),
];

/// Styles used for a few words only, baked with just their letters: the
/// boot screen's large brand, a Wi-Fi password's dots and the keyboard's
/// keys (its symbols' layer too, as the field shows the last one typed),
/// and what else a game's file name has in the search for it (the brackets
/// of No-Intro's and Redump's tags, their punctuation).
const SUBSETS: &[(&str, &str)] = &[
    ("XL_HEAVY", "sol"),
    ("M_REGULAR", "•1234567890qwertyuiopasdfghjkl-zxcvbnm_.@QWERTYUIOPASDFGHJKLZXCVBNM()[]',&!+:;#$%=?~é^*`{}<>\\|\"/"),
];

/// Name in icons/icons.txt and size in px: an icon is baked at each size it
/// is shown at. text::icon finds one by name and size.
const ICONS: &[(&str, u32)] = &[
    ("logo", 44),
    // The prototype home scene's sizes.
    ("wifiOff", 28),
    ("bt", 28),
    ("pad", 36),
    ("bat4", 44),
    ("menu", 22),
    ("pause", 20),
    ("next", 28),
    // The mockup's: --i-s 24 in text, pills and glyphs, --i-m 32 in tiles and
    // the status pill's radios, --i-l 40 standing alone, --i-xl 64 large.
    ("wifiOff", 32),
    ("wifi", 32),
    ("bt", 32),
    ("pad", 40),
    ("bat0", 40),
    ("bat1", 40),
    ("bat2", 40),
    ("bat3", 40),
    ("bat4", 40),
    ("pause", 24),
    ("play", 24),
    ("sparkle", 24),
    ("stack", 24),
    ("menu", 24),
    ("dpad", 24),
    ("next", 32),
    // Settings: the categories, the row's chevron, and ◂ ▸ (from DejaVu Sans,
    // as the mockup has them: 0.502 em wide at 30 px).
    ("frame", 32),
    ("pad", 32),
    ("tv", 32),
    // The handheld's: its settings' categories, the charging bolt in the status, and the volume
    // and brightness its keys show (screens/handheld.rs).
    ("sun", 32),
    ("bulb", 32),
    ("bolt", 24),
    // Przyspieszenie in the game's menu (--i-m in its tile).
    ("bolt", 32),
    ("bolt", 40),
    ("speaker", 40),
    ("speakerLow", 40),
    ("speakerOff", 40),
    ("headphones", 40),
    ("sun", 40),
    ("menu", 64),
    ("cards", 32),
    ("save", 32),
    ("trophy", 32),
    ("gear", 32),
    ("next", 24),
    ("triLeft", 15),
    ("triRight", 15),
    // The first run: the large brand, tiles (--i-xl in .ic-lg and rules, --i-m
    // in .ic), the status without a pad, ◂ ▸ in 24 px text.
    ("logo", 112),
    ("pad", 64),
    ("power", 64),
    ("wifiOff", 64),
    ("plug", 64),
    // Podkręcanie's modals (screens/overclock.rs).
    ("bolt", 64),
    ("warn", 64),
    ("warn", 40),
    ("padOff", 40),
    ("warn", 32),
    ("info", 32),
    ("usb", 32),
    ("sd", 32),
    ("later", 32),
    // Step 4's WebUI row, on a console whose port is a host port (no USB drive mode).
    ("globe", 32),
    ("drive", 24),
    ("drive", 32),
    ("triLeft", 12),
    ("triRight", 12),
    // Notifications (--i-l), and the modal of a pad gone.
    ("menu", 40),
    ("moon", 40),
    ("info", 40),
    ("check", 40),
    ("drive", 40),
    ("wifi", 40),
    ("wifiOff", 40),
    ("cloud", 40),
    ("trophy", 40),
    ("play", 40),
    ("frame", 40),
    ("tv", 40),
    ("cards", 40),
    ("save", 40),
    ("gear", 40),
    ("usb", 40),
    ("padOff", 64),
    // Profiles (docs/ui.md): Settings' section and the system menu's row, and the notification
    // that says whose profile a pad chose.
    ("user", 32),
    ("user", 40),
    // The library's badges and states.
    ("star", 24),
    ("warn", 24),
    ("star", 40),
    // A game's page: notes, saves, achievements, its modals.
    ("edit", 32),
    ("save", 32),
    ("trophy", 32),
    ("cloud", 24),
    ("cloudUp", 24),
    ("cloudOff", 24),
    ("lock", 40),
    ("trash", 40),
    ("trophy", 64),
    ("medal", 64),
    ("star", 64),
    ("trash", 64),
    ("cloud", 64),
    // The network screens: joining, the keyboard's backspace, the web panel's
    // status and QR (its 25 modules 8 px each), their notifications.
    ("wifi", 64),
    ("backspace", 32),
    // The keyboard's Shift and Caps Lock, the cursor's arrows and the password shown or hidden.
    ("shift", 32),
    ("capsLock", 32),
    ("triLeft", 24),
    ("triRight", 24),
    ("eye", 32),
    ("eyeOff", 32),
    ("upload", 40),
    ("qrSol", 200),
    ("globe", 40),
    ("edit", 40),
    // The console's own news: a BIOS from the web panel, the card read
    // again, the saves going to the cloud or not.
    ("hdd", 40),
    ("download", 40),
    ("sd", 40),
    ("cloudUp", 40),
    ("cloudOff", 40),
    // A game's menu under the Xbox button: its rows, starting over, its
    // notifications.
    ("play", 32),
    ("history", 32),
    ("restart", 32),
    ("close", 32),
    ("restart", 64),
    // Settings › Obraz › Rozdzielczość asking (the category's icon, large).
    ("frame", 64),
    ("history", 40),
    ("restart", 40),
    // The system menu's rows besides those (wifi, wifiOff and pad are at 32).
    ("grid", 32),
    ("moon", 32),
    ("power", 32),
    // Ustaw graczy: a player's row, its pad's number taken.
    ("check", 32),
    // Face buttons, Guide and the pad in the status pill.
    ("psCircle", 24),
    ("psCross", 24),
    ("psSquare", 24),
    ("psTriangle", 24),
    ("xbox", 24),
    ("xbox", 52),
    ("padLine", 40),
    // The menus' rows (Ustaw graczy, Pady i gracze), outlines as the rest of the list.
    ("padLine", 32),
    // A quick save's note in the game's corner (a pill's icon).
    ("save", 24),
];

const CHARS: &str = concat!(
    " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`",
    "abcdefghijklmnopqrstuvwxyz{|}~",
    "ąćęłńóśźżĄĆĘŁŃÓŚŹŻ–—…·•„”“’€×°‹›",
    // A no-break space, which lines never break at: a number and its unit (model::ghz).
    "\u{a0}",
    // Game names from the card come from anywhere: Latin-1's letters too (Pokémon).
    "àáâãäåæçèéêëìíîïñòôõöøùúûüýÿßÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÑÒÔÕÖØÙÚÛÜÝ‘™®¡¿",
);

const ATLAS_W: u32 = 2048;
/// Empty pixels around each glyph, so linear filtering never picks up a
/// neighbour.
const PAD: u32 = 1;

struct Baked {
    /// A style's index, or STYLES.len() plus an icon's index.
    style: usize,
    c: char,
    /// A tabular figure, for the style's twin.
    tabular: bool,
    w: u32,
    h: u32,
    left: i32,
    top: i32,
    advance: f32,
    coverage: Vec<u8>,
    x: u32,
    y: u32,
}

fn main() {
    println!("cargo:rerun-if-env-changed=SOLUI_FONT");
    let font_path = std::env::var_os("SOLUI_FONT").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("../docs/brand/fonts/Figtree[wght].ttf")
    });
    println!("cargo:rerun-if-changed={}", font_path.display());
    let bytes = std::fs::read(&font_path)
        .unwrap_or_else(|e| panic!("cannot read the UI font {}: {e}", font_path.display()));

    let mut face = Face::parse(&bytes, 0).expect("not a font");
    let units_per_em = f32::from(face.units_per_em());
    // Sorted, so the pairs come out sorted for Style::kern's binary search.
    let mut chars: Vec<char> = CHARS.chars().collect();
    chars.sort_unstable();
    let tabular = tabular_figures(&face);

    let mut glyphs = Vec::new();
    let mut metrics = String::new();
    let mut metrics_tnum = String::new();
    for (style, &(name, size, weight)) in STYLES.iter().enumerate() {
        let mut font = FontVec::try_from_vec(bytes.clone()).expect("not a font");
        assert!(font.set_variation(b"wght", weight), "the font has no wght axis");
        // CSS font-size is the em size; ab_glyph's scale is the ascent to
        // descent height. (Not pt_to_px_scale: it takes points, at 96 DPI.)
        let scale = PxScale::from(size * font.height_unscaled() / units_per_em);
        let scaled = font.as_scaled(scale);

        face.set_variation(Tag::from_bytes(b"wght"), weight).expect("the font has no wght axis");
        let px = |pairs: Vec<(char, char, f32)>| -> Vec<(char, char, f32)> {
            pairs
                .into_iter()
                .map(|(a, b, k)| (a, b, k * size / units_per_em))
                // Small pairs add up over a line: Chrome keeps them all.
                .filter(|&(_, _, k)| k.abs() >= 0.01)
                .collect()
        };
        let proportional: Vec<(char, GlyphId)> =
            chars.iter().filter_map(|&c| Some((c, face.glyph_index(c)?))).collect();
        let kern = px(gpos_kerning(&face, &proportional, &proportional));
        // The twin's pairs: the same but for the figures, which kern as their tabular glyphs.
        let figure = |c: char| tabular.iter().find(|&&(d, _)| d == c).map(|&(_, id)| id);
        let twin: Vec<(char, GlyphId)> = proportional.iter().map(|&(c, id)| (c, figure(c).unwrap_or(id))).collect();
        let (figures, others): (Vec<_>, Vec<_>) = twin.iter().partition(|&&(c, _)| figure(c).is_some());
        let mut kern_tnum: Vec<(char, char, f32)> =
            kern.iter().copied().filter(|&(a, b, _)| figure(a).is_none() && figure(b).is_none()).collect();
        kern_tnum.extend(px(gpos_kerning(&face, &figures, &twin)));
        kern_tnum.extend(px(gpos_kerning(&face, &others, &figures)));
        kern_tnum.sort_by(|x, y| (x.0, x.1).cmp(&(y.0, y.1)));
        let twins = [
            (&mut metrics, name.to_owned(), &kern, false),
            (&mut metrics_tnum, format!("{name}_TNUM"), &kern_tnum, true),
        ];
        for (out, array, kern, tnum) in twins {
            writeln!(
                out,
                "Style {{ size: {size:?}, weight: {weight:?}, tabular: {tnum}, ascent: {:?}, descent: {:?}, \
                 line_gap: {:?}, glyphs: &GLYPHS_{array}, kern: &{kern:?}, index: std::sync::OnceLock::new() }},",
                scaled.ascent(),
                scaled.descent(),
                scaled.line_gap(),
            )
            .unwrap();
        }

        let subset = SUBSETS.iter().find(|(n, _)| *n == name).map(|(_, chars)| *chars);
        let mut bake = |c: char, id: ab_glyph::GlyphId, tabular: bool| {
            let advance = scaled.h_advance(id);
            let glyph = id.with_scale_and_position(scale, point(0.0, 0.0));
            let (w, h, left, top, x, y) = (0, 0, 0, 0, 0, 0);
            let mut baked = Baked { style, c, tabular, w, h, left, top, advance, coverage: Vec::new(), x, y };
            if let Some(outline) = font.outline_glyph(glyph) {
                rasterize(&outline, &mut baked);
            }
            glyphs.push(baked);
        };
        for c in CHARS.chars().filter(|&c| subset.is_none_or(|s| s.contains(c) || c == ' ')) {
            bake(c, font.glyph_id(c), false);
        }
        for &(c, id) in tabular.iter().filter(|&&(c, _)| subset.is_none_or(|s| s.contains(c))) {
            bake(c, ab_glyph::GlyphId(id.0), true);
        }
    }
    metrics += &metrics_tnum;

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let icons_path = manifest.join("icons/icons.txt");
    println!("cargo:rerun-if-changed={}", icons_path.display());
    let icons = std::fs::read_to_string(&icons_path).expect("cannot read icons/icons.txt");
    for (i, &(name, size)) in ICONS.iter().enumerate() {
        let (view_box, path) = icons
            .lines()
            .filter_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
            .find_map(|rest| rest.split_once(' '))
            .unwrap_or_else(|| panic!("no icon {name} in icons/icons.txt"));
        let view_box: f64 = view_box.parse().expect("bad view box size");
        // Paths after a | are filled on their own and laid over the first, as SVG paints them.
        let paths: Vec<BezPath> = path
            .split('|')
            .map(|p| BezPath::from_svg(p).unwrap_or_else(|e| panic!("bad path for icon {name}: {e}")))
            .collect();
        glyphs.push(icon(STYLES.len() + i, &paths, f64::from(size) / view_box, size));
    }

    let height = pack(&mut glyphs);
    let mut atlas = vec![0u8; (ATLAS_W * height) as usize];
    for g in &glyphs {
        for row in 0..g.h {
            let src = (row * g.w) as usize;
            let dst = ((g.y + row) * ATLAS_W + g.x) as usize;
            atlas[dst..dst + g.w as usize].copy_from_slice(&g.coverage[src..src + g.w as usize]);
        }
    }

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("atlas.bin"), &atlas).unwrap();
    std::fs::write(out.join("fonts.rs"), source(&glyphs, &metrics, height)).unwrap();
}

/// Pair kerning, in font units, from the lookups of GPOS's "kern" feature,
/// at the face's variation (with the deltas GDEF keeps for it), of each
/// first glyph with each second.
fn gpos_kerning(face: &Face, firsts: &[(char, GlyphId)], seconds: &[(char, GlyphId)]) -> Vec<(char, char, f32)> {
    let Some(gpos) = face.tables().gpos else {
        return Vec::new();
    };
    let kern = Tag::from_bytes(b"kern");
    let mut lookups: Vec<u16> = gpos
        .features
        .into_iter()
        .filter(|f| f.tag == kern)
        .flat_map(|f| f.lookup_indices)
        .collect();
    lookups.sort_unstable();
    lookups.dedup();

    let gdef = face.tables().gdef;
    let coords = face.variation_coordinates();
    let raw = face.raw_face().table(Tag::from_bytes(b"GPOS")).unwrap_or(&[]);
    let delta = |device: Option<(u16, u16)>| match (device, gdef) {
        (Some((outer, inner)), Some(gdef)) => gdef.glyph_variation_delta(outer, inner, coords).unwrap_or(0.0),
        _ => 0.0,
    };
    let pair = |a: GlyphId, b: GlyphId| -> Option<f32> {
        for &index in &lookups {
            let lookup = gpos.lookups.get(index)?;
            for i in 0..lookup.subtables.len() {
                let Some(PositioningSubtable::Pair(adjustment)) = lookup.subtables.get::<PositioningSubtable>(i) else {
                    continue;
                };
                // The first subtable that has the pair decides it.
                match adjustment {
                    PairAdjustment::Format1 { coverage, sets } => {
                        let Some(set) = coverage.get(a) else { continue };
                        if let Some((first, _)) = sets.get(set).and_then(|pairs| pairs.get(b)) {
                            let device = pair_set_device(raw, index, i, set, b);
                            return Some(f32::from(first.x_advance) + delta(device));
                        }
                    }
                    PairAdjustment::Format2 { coverage, classes, matrix } => {
                        if let Some((first, _)) =
                            coverage.contains(a).then(|| matrix.get((classes.0.get(a), classes.1.get(b)))).flatten()
                        {
                            let device = match first.x_advance_device {
                                Some(Device::Variation(d)) => Some((d.outer_index, d.inner_index)),
                                _ => None,
                            };
                            return Some(f32::from(first.x_advance) + delta(device));
                        }
                    }
                }
            }
        }
        None
    };

    let mut pairs = Vec::new();
    for &(a, ga) in firsts {
        for &(b, gb) in seconds {
            if let Some(k) = pair(ga, gb)
                && k != 0.0
            {
                pairs.push((a, b, k));
            }
        }
    }
    pairs
}

/// The digits' tabular glyphs, by GSUB's tnum feature.
fn tabular_figures(face: &Face) -> Vec<(char, GlyphId)> {
    let gsub = face.tables().gsub.expect("the font has no GSUB");
    let tnum = Tag::from_bytes(b"tnum");
    let lookups: Vec<u16> =
        gsub.features.into_iter().filter(|f| f.tag == tnum).flat_map(|f| f.lookup_indices).collect();
    let substitute = |g: GlyphId| {
        for &index in &lookups {
            let lookup = gsub.lookups.get(index)?;
            for i in 0..lookup.subtables.len() {
                let Some(SubstitutionSubtable::Single(single)) = lookup.subtables.get::<SubstitutionSubtable>(i) else {
                    continue;
                };
                match single {
                    SingleSubstitution::Format1 { coverage, delta } if coverage.contains(g) => {
                        return Some(GlyphId((i32::from(g.0) + i32::from(delta)) as u16));
                    }
                    SingleSubstitution::Format2 { coverage, substitutes } => {
                        if let Some(at) = coverage.get(g) {
                            return substitutes.get(at);
                        }
                    }
                    _ => {}
                }
            }
        }
        None
    };
    let figures: Vec<(char, GlyphId)> =
        ('0'..='9').filter_map(|c| Some((c, substitute(face.glyph_index(c)?)?))).collect();
    assert_eq!(figures.len(), 10, "the font has no tabular figures");
    figures
}

/// The variation Device (outer and inner index) of a format 1 pair's first
/// value, read from GPOS's own bytes: ttf-parser 0.25 takes the offsets of a
/// PairSet's Device tables from its records rather than from the set's
/// start, and loses them, and with them the kerning's variation deltas.
fn pair_set_device(gpos: &[u8], lookup: u16, subtable: u16, set: u16, second: GlyphId) -> Option<(u16, u16)> {
    let u16_at = |at: usize| Some(u16::from_be_bytes([*gpos.get(at)?, *gpos.get(at + 1)?]));
    let u32_at = |at: usize| Some(u32::from(u16_at(at)?) << 16 | u32::from(u16_at(at + 2)?));
    let list = usize::from(u16_at(8)?);
    let table = list + usize::from(u16_at(list + 2 + 2 * usize::from(lookup))?);
    let kind = u16_at(table)?;
    let mut sub = table + usize::from(u16_at(table + 6 + 2 * usize::from(subtable))?);
    // An extension lookup points on to the real subtable.
    if kind == 9 {
        sub += u32_at(sub + 4)? as usize;
    }
    let (first, second_format) = (u16_at(sub + 4)?, u16_at(sub + 6)?);
    if u16_at(sub)? != 1 || first & 0x40 == 0 {
        return None;
    }
    let at = sub + usize::from(u16_at(sub + 10 + 2 * usize::from(set))?);
    let fields = |format: u16| 2 * (format & 0xff).count_ones() as usize;
    let record = 2 + fields(first) + fields(second_format);
    let count = usize::from(u16_at(at)?);
    let found = (0..count).map(|i| at + 2 + i * record).find(|&r| u16_at(r) == Some(second.0))?;
    // XAdvDevice follows XPlacement, YPlacement, XAdvance, YAdvance, XPlaDevice and YPlaDevice.
    let offset = usize::from(u16_at(found + 2 + fields(first & 0x3f))?);
    let device = at + offset;
    (offset != 0 && u16_at(device + 4)? == 0x8000).then_some(())?;
    Some((u16_at(device)?, u16_at(device + 2)?))
}

fn rasterize(outline: &OutlinedGlyph, baked: &mut Baked) {
    let bounds = outline.px_bounds();
    baked.left = bounds.min.x as i32;
    baked.top = bounds.min.y as i32;
    baked.w = bounds.width() as u32;
    baked.h = bounds.height() as u32;
    baked.coverage = vec![0; (baked.w * baked.h) as usize];
    outline.draw(|x, y, c| {
        baked.coverage[(y * baked.w + x) as usize] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
    });
}

/// An icon's coverage: its path, scaled from its view box, filled with the
/// font rasteriser (nonzero winding, as SVG's default fill rule).
fn icon(style: usize, paths: &[BezPath], scale: f64, size: u32) -> Baked {
    let mut coverage = vec![0u8; (size * size) as usize];
    for path in paths {
        for (c, n) in coverage.iter_mut().zip(fill(path, scale, size)) {
            *c = (*c).max(n);
        }
    }
    let (left, top, x, y) = (0, 0, 0, 0);
    Baked { style, c: '\0', tabular: false, w: size, h: size, left, top, advance: size as f32, coverage, x, y }
}

/// A path's coverage in a size x size square.
fn fill(path: &BezPath, scale: f64, size: u32) -> Vec<u8> {
    use ab_glyph_rasterizer::{Rasterizer, point};
    let p = |pt: kurbo::Point| point((pt.x * scale) as f32, (pt.y * scale) as f32);
    let mut raster = Rasterizer::new(size as usize, size as usize);
    let (mut start, mut at) = (point(0.0, 0.0), point(0.0, 0.0));
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(a) => {
                start = p(a);
                at = start;
            }
            PathEl::LineTo(a) => {
                raster.draw_line(at, p(a));
                at = p(a);
            }
            PathEl::QuadTo(a, b) => {
                raster.draw_quad(at, p(a), p(b));
                at = p(b);
            }
            PathEl::CurveTo(a, b, c) => {
                raster.draw_cubic(at, p(a), p(b), p(c));
                at = p(c);
            }
            PathEl::ClosePath => {
                raster.draw_line(at, start);
                at = start;
            }
        }
    }
    let mut coverage = vec![0; (size * size) as usize];
    raster.for_each_pixel(|i, c| coverage[i] = (c.clamp(0.0, 1.0) * 255.0).round() as u8);
    coverage
}

/// Shelf packing, tallest glyphs first. Returns the atlas height.
fn pack(glyphs: &mut [Baked]) -> u32 {
    let mut order: Vec<usize> = (0..glyphs.len()).filter(|&i| glyphs[i].w > 0).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(glyphs[i].h));
    let (mut x, mut y, mut shelf) = (PAD, PAD, 0);
    for i in order {
        let g = &mut glyphs[i];
        if x + g.w + PAD > ATLAS_W {
            x = PAD;
            y += shelf + PAD;
            shelf = 0;
        }
        g.x = x;
        g.y = y;
        x += g.w + PAD;
        shelf = shelf.max(g.h);
    }
    (y + shelf + PAD).next_multiple_of(4)
}

fn source(glyphs: &[Baked], metrics: &str, height: u32) -> String {
    let mut s = String::new();
    writeln!(s, "pub const ATLAS_W: u32 = {ATLAS_W};\npub const ATLAS_H: u32 = {height};").unwrap();
    let mut by_style: BTreeMap<usize, Vec<&Baked>> = BTreeMap::new();
    for g in glyphs {
        by_style.entry(g.style).or_default().push(g);
    }
    let glyph = |s: &mut String, g: &Baked| {
        writeln!(
            s,
            "    Glyph {{ c: {:?}, x: {}, y: {}, w: {}, h: {}, left: {}, top: {}, advance: {:?} }},",
            g.c, g.x, g.y, g.w, g.h, g.left, g.top, g.advance
        )
        .unwrap();
    };
    // Icons come after the styles, in ICONS order.
    let icons = by_style.split_off(&STYLES.len());
    for (style, list) in by_style {
        let name = STYLES[style].0;
        let figure = |g: &&Baked| g.c.is_ascii_digit();
        let proportional: Vec<&Baked> = list.iter().copied().filter(|g| !g.tabular).collect();
        let twin: Vec<&Baked> = list.iter().copied().filter(|g| g.tabular || !figure(g)).collect();
        for (array, mut list) in [(name.to_owned(), proportional), (format!("{name}_TNUM"), twin)] {
            // Sorted by character, for binary search.
            list.sort_by_key(|g| g.c);
            writeln!(s, "static GLYPHS_{array}: [Glyph; {}] = [", list.len()).unwrap();
            for g in list {
                glyph(&mut s, g);
            }
            writeln!(s, "];").unwrap();
        }
    }
    // The tabular twins come after the styles, in the same order.
    writeln!(s, "pub static STYLES: [Style; {}] = [\n{metrics}];", 2 * STYLES.len()).unwrap();
    for (i, (name, ..)) in STYLES.iter().enumerate() {
        writeln!(s, "pub const {name}: usize = {i};").unwrap();
    }
    writeln!(s, "pub static ICONS: [Glyph; {}] = [", ICONS.len()).unwrap();
    for g in icons.values().flatten() {
        glyph(&mut s, g);
    }
    writeln!(s, "];").unwrap();
    writeln!(s, "pub static ICON_KEYS: [(&str, u32); {}] = {ICONS:?};", ICONS.len()).unwrap();
    s
}
