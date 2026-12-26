//! The UI as the mockup builds it: a tree of boxes styled
//! like its CSS, laid out as a browser lays the mockup out (flexbox, grid and
//! blocks, by taffy), and painted into a Batch (paint.rs). A screen builds
//! its tree from the state whenever the state changes, as the mockup's html()
//! functions do, and layout runs then; painting runs on every frame that
//! moves, with what moves taken from springs (Motion).
//!
//! Css carries the part of CSS the mockup uses on the TV. Text properties
//! are inherited down the tree as in CSS. Text is measured with the baked
//! font's advances and kerning and set on its lines the way Blink sets it,
//! so the boxes come out where Chrome puts them; Tree::dump writes them
//! for comparing with the mockup's own.


pub mod paint;
pub mod wave;

use std::collections::HashMap;
use std::fmt::Write as _;

use taffy::prelude::{TaffyMaxContent, auto, length, percent};
use taffy::{AvailableSpace, Display, FlexDirection, NodeId, Position, TaffyTree, TraversePartialTree};

use crate::batch::Rgba;
use crate::motion::Spring;
use crate::text::{self, STYLES};

pub use taffy::{AlignContent, AlignItems, AlignSelf, GridTemplateComponent, JustifyContent};

/// A background: a colour or a CSS linear-gradient (0 degrees points up).
#[derive(Clone, Copy, Debug)]
pub enum Paint {
    Solid(Rgba),
    Linear { angle: f32, from: Rgba, to: Rgba },
}

/// CSS line-height: a multiple of the font size (inherited as the number,
/// so a child's own size counts) or pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Times(f32),
    Px(f32),
}

/// The inherited text properties, as resolved for a node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Font {
    pub size: f32,
    pub weight: f32,
    pub line_height: LineHeight,
    pub color: Rgba,
    /// letter-spacing, in em.
    pub tracking: f32,
    /// white-space: nowrap.
    pub nowrap: bool,
    /// text-align: center.
    pub center: bool,
    /// text-transform: uppercase.
    pub upper: bool,
    /// font-variant-numeric: tabular-nums.
    pub tabular: bool,
}

impl Font {
    /// The TV's: Figtree 30 px, line-height 1.3, in the text colour.
    pub const TV: Font = Font {
        size: 30.0,
        weight: 400.0,
        line_height: LineHeight::Times(1.3),
        color: TEXT,
        tracking: 0.0,
        nowrap: false,
        center: false,
        upper: false,
        tabular: false,
    };

    pub fn line_px(&self) -> f32 {
        match self.line_height {
            LineHeight::Times(k) => self.size * k,
            LineHeight::Px(px) => px,
        }
    }

    /// The baked style for this size and weight.
    pub fn style(&self) -> usize {
        text::style(self.size, self.weight, self.tabular)
    }

    /// The width of a run, as Blink measures it: letter-spacing follows
    /// every character, the last one too.
    pub fn width(&self, s: &str) -> f32 {
        let tracking = if s.is_empty() { 0.0 } else { self.tracking * self.size };
        STYLES[self.style()].width(s, self.tracking) + tracking
    }

    /// From the top of a line box to the baseline. Blink rounds the font's
    /// ascent and descent to whole pixels (on Linux lending the descent a
    /// pixel of the ascent when rounding cut it) and floors the half leading.
    pub fn baseline(&self) -> f32 {
        let st = &STYLES[self.style()];
        let (mut ascent, mut descent) = (st.ascent.round(), (-st.descent).round());
        if descent < -st.descent && ascent >= 1.0 {
            ascent -= 1.0;
            descent += 1.0;
        }
        ascent + ((self.line_px() - (ascent + descent)) / 2.0).floor()
    }
}

/// Text properties a node sets; the rest it inherits.
#[derive(Clone, Copy, Debug, Default)]
pub struct FontPatch {
    pub size: Option<f32>,
    pub weight: Option<f32>,
    pub line_height: Option<LineHeight>,
    pub color: Option<Rgba>,
    pub tracking: Option<f32>,
    pub nowrap: Option<bool>,
    pub center: Option<bool>,
    pub upper: Option<bool>,
    pub tabular: Option<bool>,
}

impl FontPatch {
    fn apply(&self, f: Font) -> Font {
        Font {
            size: self.size.unwrap_or(f.size),
            weight: self.weight.unwrap_or(f.weight),
            line_height: self.line_height.unwrap_or(f.line_height),
            color: self.color.unwrap_or(f.color),
            tracking: self.tracking.unwrap_or(f.tracking),
            nowrap: self.nowrap.unwrap_or(f.nowrap),
            center: self.center.unwrap_or(f.center),
            upper: self.upper.unwrap_or(f.upper),
            tabular: self.tabular.unwrap_or(f.tabular),
        }
    }
}

/// What moves on its own: the node's transform follows a spring to the
/// value the tree gives it, keyed so it carries on from one tree to the
/// next. Track: a rail or list sliding to its offset (from where it was).
/// Grow: the scale of what just got focus (from 1, as the mockup re-adds
/// is-focus to restart its transition).
#[derive(Clone, Debug)]
pub enum Motion {
    Track(String),
    Grow(String),
    /// A notification opening out of the status pill (true) or closing back
    /// into it: what of its box shows, 0 to 1.
    Reveal(String, bool),
}

/// How a picture fills its box: stretched (sampled 1:1 or, for game frames,
/// magnified with nearest filtering), or object-fit: contain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    Fill,
    Contain,
    /// object-fit: cover, at object-position (fractions across and down).
    Cover(f32, f32),
    /// Cover, centred, the picture blurred on the CPU (Pixels::blurred) to the
    /// shrink box: a background of a game's own colours.
    Blur,
}

/// A picture from the assets directory, decoded off the frame loop
/// (paint::Pictures). Pictures larger than shown are shrunk to `shrink`
/// once, on the CPU.
#[derive(Clone, Debug)]
pub struct Picture {
    pub path: String,
    pub fit: Fit,
    pub shrink: Option<(u32, u32)>,
}

/// What a node shows inside its box, besides its background.
#[derive(Clone, Debug)]
pub enum Content {
    None,
    Text(String),
    /// Text in runs of their own style (a <b> in a <p>); a newline is a <br>.
    Rich(Vec<Run>),
    /// A baked icon (text::icon), its top left at the content box's.
    Icon(usize),
    Picture(Picture),
    /// The sections' wave, in a colour (paint::Wave).
    Wave(Rgba),
}

/// A run of rich text, in its resolved font.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub text: String,
    pub font: Font,
}

/// The CSS of one node.
#[derive(Clone, Debug)]
pub struct Css {
    pub layout: taffy::Style,
    pub bg: Option<Paint>,
    pub border: Option<(f32, Rgba)>,
    /// Borders of their own width on each side (top, right, bottom, left),
    /// for square boxes: a rule under a header, the corners of a frame.
    pub sides: Option<([f32; 4], Rgba)>,
    /// z-index, among the positioned boxes of a parent.
    pub z: i32,
    /// box-shadow: inset 0 0 0 W C, a ring inside the box that takes no room.
    pub ring: Option<(f32, Rgba)>,
    pub radius: f32,
    /// Which corners the radius rounds (batch::TOP and the like).
    pub corners: u8,
    /// outline: width, offset, colour.
    pub outline: Option<(f32, f32, Rgba)>,
    pub opacity: f32,
    /// opacity of a whole box over a backdrop of one colour (the screen under
    /// a modal): drawn as the box under a veil of that colour, which is what
    /// the translucent group comes to, without drawing it twice.
    pub dim: Option<(f32, Rgba)>,
    /// overflow: hidden.
    pub clip: bool,
    /// text-overflow: ellipsis (with overflow: hidden and nowrap).
    pub ellipsis: bool,
    /// As many lines of a text as its box's height has room for, the last ended with an ellipsis.
    pub fit_h: bool,
    /// visibility: hidden.
    pub hidden: bool,
    /// transform: translate(x, y) scale(s), about the box's centre.
    pub translate: (f32, f32),
    /// And translate in fractions of the box's own size, as translate(-50%, -50%).
    pub translate_own: (f32, f32),
    pub scale: f32,
    pub motion: Option<Motion>,
    /// An opaque box: the wave is not drawn under it.
    pub covers: bool,
    pub font: FontPatch,
}

impl Default for Css {
    fn default() -> Css {
        Css {
            layout: taffy::Style { display: Display::Block, ..taffy::Style::default() },
            bg: None,
            border: None,
            sides: None,
            z: 0,
            ring: None,
            radius: 0.0,
            corners: crate::batch::ALL,
            outline: None,
            opacity: 1.0,
            dim: None,
            clip: false,
            ellipsis: false,
            fit_h: false,
            hidden: false,
            translate: (0.0, 0.0),
            translate_own: (0.0, 0.0),
            scale: 1.0,
            motion: None,
            covers: false,
            font: FontPatch::default(),
        }
    }
}

/// A plain block, as a <div> starts out.
pub fn css() -> Css {
    Css::default()
}

// Builders, named after the CSS they stand for, so a style reads like the
// mockup's stylesheet: css().flex().center().gap(S3).h(H_L).
impl Css {
    pub fn flex(mut self) -> Css {
        self.layout.display = Display::Flex;
        self
    }

    pub fn col(mut self) -> Css {
        self.layout.display = Display::Flex;
        self.layout.flex_direction = FlexDirection::Column;
        self
    }

    pub fn grid(mut self) -> Css {
        self.layout.display = Display::Grid;
        self
    }

    pub fn cols(mut self, tracks: Vec<GridTemplateComponent<String>>) -> Css {
        self.layout.grid_template_columns = tracks;
        self
    }

    /// grid-column: 1 / -1, across all the grid's columns.
    pub fn span_cols(mut self) -> Css {
        self.layout.grid_column = taffy::Line { start: taffy::prelude::line(1), end: taffy::prelude::line(-1) };
        self
    }

    pub fn abs(mut self) -> Css {
        self.layout.position = Position::Absolute;
        self
    }

    /// position: relative, which makes it the box its absolute children
    /// are placed in.
    pub fn rel(mut self) -> Css {
        self.layout.position = Position::Relative;
        self
    }

    pub fn left(mut self, v: f32) -> Css {
        self.layout.inset.left = length(v);
        self
    }

    pub fn right(mut self, v: f32) -> Css {
        self.layout.inset.right = length(v);
        self
    }

    pub fn top(mut self, v: f32) -> Css {
        self.layout.inset.top = length(v);
        self
    }

    /// left: N%, as a fraction.
    pub fn left_pct(mut self, p: f32) -> Css {
        self.layout.inset.left = percent(p);
        self
    }

    pub fn top_pct(mut self, p: f32) -> Css {
        self.layout.inset.top = percent(p);
        self
    }

    pub fn bottom(mut self, v: f32) -> Css {
        self.layout.inset.bottom = length(v);
        self
    }

    /// inset: 0, absolutely positioned.
    pub fn fill(self) -> Css {
        self.abs().left(0.0).right(0.0).top(0.0).bottom(0.0)
    }

    pub fn w(mut self, v: f32) -> Css {
        self.layout.size.width = length(v);
        self
    }

    pub fn h(mut self, v: f32) -> Css {
        self.layout.size.height = length(v);
        self
    }

    pub fn w_full(mut self) -> Css {
        self.layout.size.width = percent(1.0);
        self
    }

    pub fn h_full(mut self) -> Css {
        self.layout.size.height = percent(1.0);
        self
    }

    pub fn size(self, w: f32, h: f32) -> Css {
        self.w(w).h(h)
    }

    pub fn min_w(mut self, v: f32) -> Css {
        self.layout.min_size.width = length(v);
        self
    }

    pub fn min_h(mut self, v: f32) -> Css {
        self.layout.min_size.height = length(v);
        self
    }

    pub fn max_w(mut self, v: f32) -> Css {
        self.layout.max_size.width = length(v);
        self
    }

    pub fn aspect(mut self, ratio: f32) -> Css {
        self.layout.aspect_ratio = Some(ratio);
        self
    }

    /// padding: top right bottom left.
    pub fn pad4(mut self, t: f32, r: f32, b: f32, l: f32) -> Css {
        self.layout.padding = taffy::Rect { top: length(t), right: length(r), bottom: length(b), left: length(l) };
        self
    }

    /// padding: vertical horizontal.
    pub fn pad(self, v: f32, h: f32) -> Css {
        self.pad4(v, h, v, h)
    }

    pub fn mt(mut self, v: f32) -> Css {
        self.layout.margin.top = length(v);
        self
    }

    pub fn mb(mut self, v: f32) -> Css {
        self.layout.margin.bottom = length(v);
        self
    }

    pub fn ml(mut self, v: f32) -> Css {
        self.layout.margin.left = length(v);
        self
    }

    pub fn mr(mut self, v: f32) -> Css {
        self.layout.margin.right = length(v);
        self
    }

    /// margin-left and margin-right.
    pub fn mx(mut self, v: f32) -> Css {
        self.layout.margin.left = length(v);
        self.layout.margin.right = length(v);
        self
    }

    /// flex-wrap: wrap.
    pub fn wrap(mut self) -> Css {
        self.layout.flex_wrap = taffy::FlexWrap::Wrap;
        self
    }

    /// display: none.
    pub fn none(mut self) -> Css {
        self.layout.display = Display::None;
        self
    }

    pub fn ml_auto(mut self) -> Css {
        self.layout.margin.left = auto();
        self
    }

    pub fn mr_auto(mut self) -> Css {
        self.layout.margin.right = auto();
        self
    }

    pub fn mt_auto(mut self) -> Css {
        self.layout.margin.top = auto();
        self
    }

    pub fn gap(mut self, v: f32) -> Css {
        self.layout.gap = taffy::Size { width: length(v), height: length(v) };
        self
    }

    /// gap: row column.
    pub fn gap2(mut self, row: f32, column: f32) -> Css {
        self.layout.gap = taffy::Size { width: length(column), height: length(row) };
        self
    }

    pub fn items(mut self, a: AlignItems) -> Css {
        self.layout.align_items = a;
        self
    }

    /// align-items: center.
    pub fn center(self) -> Css {
        self.items(AlignItems::CENTER)
    }

    pub fn justify(mut self, j: JustifyContent) -> Css {
        self.layout.justify_content = j;
        self
    }

    /// place-items: center (a grid's items centred both ways).
    pub fn place_center(mut self) -> Css {
        self.layout.align_items = AlignItems::CENTER;
        self.layout.justify_items = AlignItems::CENTER;
        self
    }

    pub fn align_content(mut self, a: AlignContent) -> Css {
        self.layout.align_content = a;
        self
    }

    pub fn align_self(mut self, a: AlignSelf) -> Css {
        self.layout.align_self = Some(a);
        self
    }

    /// flex: none.
    pub fn rigid(mut self) -> Css {
        self.layout.flex_grow = 0.0;
        self.layout.flex_shrink = 0.0;
        self
    }

    /// flex: N, as in flex: 1 (grow N, shrink 1, from 0).
    pub fn grow(mut self, n: f32) -> Css {
        self.layout.flex_grow = n;
        self.layout.flex_shrink = 1.0;
        self.layout.flex_basis = length(0.0);
        self
    }

    /// flex: 1 0 auto.
    pub fn grow_auto(mut self) -> Css {
        self.layout.flex_grow = 1.0;
        self.layout.flex_shrink = 0.0;
        self
    }

    /// min-width: 0, which a flex item needs to shrink below its content.
    pub fn shrinks(mut self) -> Css {
        self.layout.min_size.width = length(0.0);
        self
    }

    pub fn bg(mut self, c: Rgba) -> Css {
        self.bg = Some(Paint::Solid(c));
        self
    }

    pub fn gradient(mut self, angle: f32, from: Rgba, to: Rgba) -> Css {
        self.bg = Some(Paint::Linear { angle, from, to });
        self
    }

    pub fn border(mut self, w: f32, c: Rgba) -> Css {
        self.border = Some((w, c));
        self.layout.border = taffy::Rect { top: length(w), right: length(w), bottom: length(w), left: length(w) };
        self
    }

    pub fn border_bottom(self, w: f32, c: Rgba) -> Css {
        self.border_sides([0.0, 0.0, w, 0.0], c)
    }

    /// border-width: top right bottom left, in one colour.
    pub fn border_sides(mut self, [t, r, b, l]: [f32; 4], c: Rgba) -> Css {
        self.sides = Some(([t, r, b, l], c));
        self.layout.border = taffy::Rect { top: length(t), right: length(r), bottom: length(b), left: length(l) };
        self
    }

    pub fn ring(mut self, w: f32, c: Rgba) -> Css {
        self.ring = Some((w, c));
        self
    }

    pub fn w_pct(mut self, p: f32) -> Css {
        self.layout.size.width = percent(p);
        self
    }

    /// max-width: none.
    pub fn max_w_none(mut self) -> Css {
        self.layout.max_size.width = auto();
        self
    }

    pub fn z(mut self, z: i32) -> Css {
        self.z = z;
        self
    }

    pub fn r(mut self, radius: f32) -> Css {
        self.radius = radius;
        self
    }

    pub fn corners(mut self, corners: u8) -> Css {
        self.corners = corners;
        self
    }

    pub fn outline(mut self, w: f32, offset: f32, c: Rgba) -> Css {
        self.outline = Some((w, offset, c));
        self
    }

    pub fn opacity(mut self, o: f32) -> Css {
        self.opacity = o;
        self
    }

    /// opacity of the box as a group, over a backdrop of one colour (Css::dim).
    pub fn dim(mut self, k: f32, over: Rgba) -> Css {
        self.dim = Some((k, over));
        self
    }

    pub fn clip(mut self) -> Css {
        self.clip = true;
        self
    }

    /// overflow: hidden; white-space: nowrap; text-overflow: ellipsis.
    pub fn ellipsis(mut self) -> Css {
        self.clip = true;
        self.ellipsis = true;
        self.font.nowrap = Some(true);
        self
    }

    /// A text keeps the lines its box's height has room for, the last ended with an ellipsis. With
    /// min_h(0.0) in a column the box gives up what its neighbours need.
    pub fn fit_h(mut self) -> Css {
        self.fit_h = true;
        self
    }

    pub fn hidden(mut self) -> Css {
        self.hidden = true;
        self
    }

    pub fn translate(mut self, x: f32, y: f32) -> Css {
        self.translate = (x, y);
        self
    }

    /// translate(X%, Y%), as fractions of the box's own size.
    pub fn translate_own(mut self, x: f32, y: f32) -> Css {
        self.translate_own = (x, y);
        self
    }

    pub fn scale(mut self, s: f32) -> Css {
        self.scale = s;
        self
    }

    pub fn motion(mut self, m: Motion) -> Css {
        self.motion = Some(m);
        self
    }

    pub fn covers(mut self) -> Css {
        self.covers = true;
        self
    }

    pub fn fs(mut self, size: f32) -> Css {
        self.font.size = Some(size);
        self
    }

    pub fn fw(mut self, weight: f32) -> Css {
        self.font.weight = Some(weight);
        self
    }

    pub fn lh(mut self, times: f32) -> Css {
        self.font.line_height = Some(LineHeight::Times(times));
        self
    }

    pub fn lh_px(mut self, px: f32) -> Css {
        self.font.line_height = Some(LineHeight::Px(px));
        self
    }

    pub fn color(mut self, c: Rgba) -> Css {
        self.font.color = Some(c);
        self
    }

    /// letter-spacing, in em.
    pub fn ls(mut self, em: f32) -> Css {
        self.font.tracking = Some(em);
        self
    }

    pub fn nowrap(mut self) -> Css {
        self.font.nowrap = Some(true);
        self
    }

    pub fn text_center(mut self) -> Css {
        self.font.center = Some(true);
        self
    }

    pub fn upper(mut self) -> Css {
        self.font.upper = Some(true);
        self
    }

    /// font-variant-numeric: tabular-nums, figures all as wide.
    pub fn tnum(mut self) -> Css {
        self.font.tabular = Some(true);
        self
    }
}

// The mockup's tokens (.tv in makieta.css).
pub const BG: Rgba = Rgba::hex(0x0a0a0c);
pub const SURFACE: Rgba = Rgba::hex(0x151517);
pub const SURFACE_2: Rgba = Rgba::hex(0x202024);
pub const SURFACE_3: Rgba = Rgba::hex(0x2c2c32);
pub const VEIL: Rgba = Rgba::hex(0xffffff).alpha(0x12 as f32 / 255.0);
pub const VEIL_ON: Rgba = Rgba::hex(0xffffff).alpha(0x24 as f32 / 255.0);
pub const LINE: Rgba = Rgba::hex(0x34343b);
pub const HAIR: Rgba = Rgba::hex(0x29292e);
pub const TEXT: Rgba = Rgba::hex(0xfafaf8);
pub const TEXT_2: Rgba = Rgba::hex(0xacacb2);
pub const TEXT_3: Rgba = Rgba::hex(0x808087);
pub const ON_TONE: Rgba = Rgba::hex(0x0a0a0c);
pub const ACCENT: Rgba = Rgba::hex(0xff7a45);
pub const FOCUS: Rgba = Rgba::hex(0xfafaf8);
pub const DANGER: Rgba = Rgba::hex(0xff4d5a);
pub const PAD_A: Rgba = Rgba::hex(0x45c34a);
pub const BLACK: Rgba = Rgba::hex(0x000000);
/// The status pill's states, its glyphs lightly tinted (the owner, 2026-11-04): a radio that is
/// up and a charge that is fine in green, Bluetooth in its blue, a charge running down in amber;
/// a low one stays ACCENT.
pub const ST_GOOD: Rgba = Rgba::hex(0x4fc46b);
pub const ST_BT: Rgba = Rgba::hex(0x4f9cf5);
pub const ST_LOW: Rgba = Rgba::hex(0xf0b345);

/// The size the screens are laid out at, which the batch maps onto the display: 1920 x 1080 on the
/// TV (drawn smaller at 720p), smaller on a handheld's small screen so that its text and buttons come
/// out larger (Device::view). Set once at the start.
static VIEW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(((1920u64) << 32) | 1080);

pub fn view() -> (f32, f32) {
    let v = VIEW.load(std::sync::atomic::Ordering::Relaxed);
    ((v >> 32) as f32, (v & 0xffff_ffff) as f32)
}

pub fn set_view((w, h): (f32, f32)) {
    VIEW.store(((w as u64) << 32) | h as u64, std::sync::atomic::Ordering::Relaxed);
}

pub const T_XS: f32 = 24.0;
pub const T_S: f32 = 30.0;
pub const T_M: f32 = 40.0;
pub const T_L: f32 = 56.0;
pub const T_XL: f32 = 88.0;

pub const S1: f32 = 4.0;
pub const S2: f32 = 8.0;
pub const S3: f32 = 12.0;
pub const S4: f32 = 16.0;
pub const S5: f32 = 24.0;
pub const S6: f32 = 32.0;
pub const S7: f32 = 48.0;
pub const S8: f32 = 64.0;
pub const S9: f32 = 96.0;

pub const H_XS: f32 = 40.0;
pub const H_S: f32 = 48.0;
pub const H_M: f32 = 56.0;
pub const H_L: f32 = 64.0;
pub const H_XL: f32 = 80.0;
pub const H_2XL: f32 = 104.0;

pub const I_S: u32 = 24;
pub const I_M: u32 = 32;
pub const I_L: u32 = 40;
pub const I_XL: u32 = 64;

pub const SAFE_X: f32 = 96.0;
pub const SAFE_Y: f32 = 54.0;
/// Where a section's content starts and ends: under the top bar, above the hints.
pub const TOP: f32 = SAFE_Y + H_L + S6;
pub const BOTTOM: f32 = SAFE_Y + H_L + S4;
pub const HOME_W: f32 = 320.0;
pub const MEASURE: f32 = 940.0;
pub const MEASURE_L: f32 = 1400.0;

pub const R_CONTROL: f32 = 12.0;
pub const R_PANEL: f32 = 18.0;
pub const R_PILL: f32 = 999.0;

/// A node's data beside its taffy style.
#[derive(Debug)]
pub struct Item {
    /// The mockup's class names, for the dump.
    pub class: String,
    pub css: Css,
    pub font: Font,
    pub content: Content,
    /// The text of a flex or grid box, as an anonymous item (Tree::text).
    pub anonymous: bool,
    /// A text's lines as laid out, shaped once rather than every frame, and
    /// the width they were broken at (Tree::layout).
    pub lines: Vec<Line>,
    pub shaped_w: f32,
    /// How many lines a Css::fit_h text's box has room for (Tree::layout).
    max_lines: Option<usize>,
    /// A text's widest line and its number of lines at each width it was
    /// broken at (None: not broken), as taffy asks for them again and again;
    /// kept while the text and its size stay.
    measures: Vec<(Option<f32>, f32, usize)>,
    /// What the box and everything in it may draw on (x0, y0, x1, y1, from
    /// its top left), and whether nothing in it moves by itself: then what
    /// is out of sight is not drawn at all.
    pub bounds: [f32; 4],
    pub fixed: bool,
}

impl Item {
    fn new(class: String, css: Css, font: Font, content: Content) -> Item {
        let (lines, shaped_w, measures) = (Vec::new(), 0.0, Vec::new());
        Item { class, css, font, content, anonymous: false, lines, shaped_w, max_lines: None, measures, bounds: [0.0; 4], fixed: false }
    }
}

/// A line of text: its pieces (a plain text has one; rich text one per
/// change of style), each with its font, its glyphs and its advance, which
/// counts letter-spacing after its last character, as Blink does.
#[derive(Clone, Debug, Default)]
pub struct Line {
    pub pieces: Vec<Piece>,
    pub width: f32,
}

#[derive(Clone, Debug)]
pub struct Piece {
    pub font: Font,
    pub shaped: text::Shaped,
    pub advance: f32,
    /// A space between rich runs: it moves the pen, nothing is drawn.
    pub blank: bool,
}

/// A text's lines: broken at wrap_w (or cut to fit_w with an ellipsis), and
/// shaped.
pub fn shape_lines(item: &Item, wrap_w: f32, fit_w: f32) -> Vec<Line> {
    let font = &item.font;
    let piece = |font: Font, s: &str| {
        let shaped = STYLES[font.style()].shape(s, font.tracking);
        let advance = shaped.width + if s.is_empty() { 0.0 } else { font.tracking * font.size };
        Piece { font, shaped, advance, blank: s == " " }
    };
    let line = |pieces: Vec<Piece>| Line { width: pieces.iter().map(|p| p.advance).sum(), pieces };
    let wrap = (!font.nowrap).then_some(wrap_w);
    match &item.content {
        Content::Text(s) if item.css.ellipsis => {
            vec![line(vec![piece(*font, &STYLES[font.style()].fit(s, font.tracking, fit_w))])]
        }
        Content::Text(s) => {
            let mut broken = lines(font, s, wrap);
            if let Some(room) = item.max_lines.filter(|&room| room < broken.len()) {
                broken.truncate(room);
                // The last line's words, as many as leave room for the ellipsis.
                let last = &mut broken[room - 1];
                while font.width(&format!("{last}…")) > fit_w {
                    let Some(end) = last.rfind(' ') else { break };
                    last.truncate(end);
                }
                last.push('…');
            }
            broken.iter().map(|l| line(vec![piece(*font, l)])).collect()
        }
        Content::Rich(runs) => rich_lines(runs, wrap)
            .into_iter()
            .map(|l| line(l.into_iter().map(|(f, s)| piece(f, &s)).collect()))
            .collect(),
        _ => Vec::new(),
    }
}

/// A screen's boxes, laid out.
pub struct Tree {
    taffy: TaffyTree<Item>,
    root: NodeId,
    /// The open nodes, while building.
    stack: Vec<NodeId>,
    /// The status pill's size, which notifications grow out of (Tree::layout).
    pub pill: Option<(f32, f32)>,
    /// The wave's colour, as the screen built it (Tree::wave): the handheld's lights follow it.
    pub wave: Option<Rgba>,
    /// Button hints use the handheld's labels and Menu mark while this tree is built.
    pub handheld: bool,
    /// Use the face symbols of the controller driving the menu.
    pub playstation: bool,
}

impl Tree {
    /// An empty screen, as large as the view (1920 x 1080 on the TV).
    pub fn new() -> Tree {
        let mut tree = Tree {
            taffy: TaffyTree::new(), root: NodeId::new(0), stack: Vec::new(),
            pill: None, wave: None, handheld: false, playstation: false,
        };
        tree.clear();
        tree
    }

    /// Empties the screen to build it again, keeping the room the boxes
    /// took: growing taffy's tables box by box and freeing them took most of
    /// a rebuild.
    pub fn clear(&mut self) {
        self.taffy.clear();
        let (w, h) = view();
        let root_css = css().size(w, h);
        // The #screen the mockup's boxes are measured from; not in their dump.
        let item = Item::new(String::new(), root_css.clone(), Font::TV, Content::None);
        self.root = self.taffy.new_leaf_with_context(root_css.layout.clone(), item).unwrap();
        self.stack = vec![self.root];
        self.pill = None;
        self.wave = None;
        self.handheld = false;
        self.playstation = false;
    }

    fn add(&mut self, class: &str, css: Css, content: Content) -> NodeId {
        let parent = *self.stack.last().unwrap();
        let mut font = self.taffy.get_node_context(parent).unwrap().font;
        font = css.font.apply(font);
        let item = Item::new(class.into(), css, font, content);
        let node = self.taffy.new_leaf_with_context(item.css.layout.clone(), item).unwrap();
        self.taffy.add_child(parent, node).unwrap();
        node
    }

    /// A box with children, which `f` adds.
    pub fn el(&mut self, class: &str, css: Css, f: impl FnOnce(&mut Tree)) {
        let node = self.add(class, css, Content::None);
        self.stack.push(node);
        f(self);
        self.stack.pop();
    }

    /// Text right in the open box, beside its other children (as "24 gry"
    /// beside a pill): an anonymous item, the box's own text in the dump.
    pub fn anon(&mut self, s: &str) {
        let node = self.add("", Css::default(), Content::Text(s.to_owned()));
        self.taffy.get_node_context_mut(node).unwrap().anonymous = true;
    }

    /// A box with nothing in it.
    pub fn leaf(&mut self, class: &str, css: Css) {
        self.add(class, css, Content::None);
    }

    /// A box with text in it, like <p class="lead">...</p>. In a flex or
    /// grid box the text is an anonymous item, as in a browser, so it is
    /// aligned like one.
    pub fn text(&mut self, class: &str, css: Css, s: &str) {
        if matches!(css.layout.display, Display::Flex | Display::Grid) {
            self.el(class, css, |t| {
                let node = t.add("", Css::default(), Content::Text(s.to_owned()));
                t.taffy.get_node_context_mut(node).unwrap().anonymous = true;
            });
        } else {
            self.add(class, css, Content::Text(s.to_owned()));
        }
    }

    /// A box with rich text: runs of the box's font with a few properties
    /// of their own (None: as the box), as <b>, <br> and the like in a <p>.
    /// A newline in a run breaks the line.
    pub fn rich(&mut self, class: &str, css: Css, runs: &[(&str, Option<FontPatch>)]) {
        let parent = *self.stack.last().unwrap();
        let font = css.font.apply(self.taffy.get_node_context(parent).unwrap().font);
        let runs = runs
            .iter()
            .map(|(text, patch)| Run { text: (*text).to_owned(), font: patch.map_or(font, |p| p.apply(font)) })
            .collect();
        self.add(class, css, Content::Rich(runs));
    }

    /// Scales the whole screen about its centre, as the mockup's .screen
    /// shrinks while the picture is fitted to the TV (calibration).
    pub fn set_scale(&mut self, s: f32) {
        self.taffy.get_node_context_mut(self.root).unwrap().css.scale = s;
    }

    /// An icon in a box of its size (an <svg> at --i-*).
    pub fn icon(&mut self, class: &str, css: Css, name: &str, size: u32) {
        let s = size as f32;
        self.add(class, css.size(s, s).rigid(), Content::Icon(text::icon(name, size)));
    }

    pub fn picture(&mut self, class: &str, css: Css, picture: Picture) {
        self.add(class, css, Content::Picture(picture));
    }

    /// The wave, an <svg>: flex: none, as the mockup's .tv svg.
    pub fn wave(&mut self, color: Rgba) {
        self.wave = Some(color);
        self.add("wave", css().fill().rigid(), Content::Wave(color));
    }

    /// Lays the tree out; text is measured with the baked fonts.
    pub fn layout(&mut self) {
        self.taffy
            .compute_layout_with_measure(self.root, taffy::Size::MAX_CONTENT, |input, _, item, style| {
                taffy::compute_leaf_layout(input, style, |_, _| 0.0, |known, available| match item {
                    Some(item) => measure(item, known, available),
                    None => taffy::Size::ZERO,
                })
            })
            .unwrap();
        self.settle();
    }

    /// Brings the tree to what one built anew describes, keeping what did
    /// not change: a box whose layout style and text stay keeps taffy's
    /// layout of it, cached; a changed one is marked to be laid out again,
    /// with the boxes around it; boxes added or gone are put in or taken
    /// out. Then only what is marked is laid out, and only a text whose font
    /// or width changed is shaped again. The new tree is left empty, to be
    /// built into again.
    pub fn update(&mut self, new: &mut Tree) {
        let (a, b) = (self.root, new.root);
        self.sync(a, new, b);
        new.clear();
        self.renew_hoisting();
        self.layout();
    }

    /// Taffy keeps on a box the absolutely placed boxes it is the containing
    /// block of, and renews that list only when it lays the box out shown;
    /// a hidden box's list it still walks when it rounds the layout, into a
    /// box taken out since (a panic). Each box whose list names one gone
    /// comes back as a new box in its place, with no list.
    fn renew_hoisting(&mut self) {
        let mut stale = Vec::new();
        let mut stack = vec![self.root];
        while let Some(node) = stack.pop() {
            let hoisted = self.taffy.hoisted_children(node).unwrap();
            if node != self.root && hoisted.iter().any(|&h| self.taffy.get_node_context(h).is_none()) {
                stale.push(node);
            }
            stack.extend(self.taffy.child_ids(node));
        }
        for node in stale {
            let parent = self.taffy.parent(node).unwrap();
            let at = self.taffy.child_ids(parent).position(|c| c == node).unwrap();
            let children: Vec<NodeId> = self.taffy.child_ids(node).collect();
            let blank = Item::new(String::new(), Css::default(), Font::TV, Content::None);
            let item = std::mem::replace(self.taffy.get_node_context_mut(node).unwrap(), blank);
            let fresh = self.taffy.new_leaf_with_context(item.css.layout.clone(), item).unwrap();
            self.taffy.set_children(fresh, &children).unwrap();
            self.taffy.replace_child_at_index(parent, at, fresh).unwrap();
            self.taffy.remove(node).unwrap();
        }
    }

    fn sync(&mut self, a: NodeId, new: &mut Tree, b: NodeId) {
        let x = self.taffy.get_node_context_mut(a).unwrap();
        let y = new.taffy.get_node_context_mut(b).unwrap();
        let measured = match (&x.content, &y.content) {
            (Content::Text(s), Content::Text(t)) => s == t,
            (Content::Rich(r), Content::Rich(q)) => {
                r.len() == q.len() && r.iter().zip(q).all(|(r, q)| r.text == q.text && same_size(&r.font, &q.font))
            }
            (Content::Text(_) | Content::Rich(_), _) | (_, Content::Text(_) | Content::Rich(_)) => false,
            _ => true,
        } && same_size(&x.font, &y.font);
        let same_cut = x.css.ellipsis == y.css.ellipsis && x.css.fit_h == y.css.fit_h;
        let shaped = measured && x.font == y.font && same_cut && match (&x.content, &y.content) {
            (Content::Rich(r), Content::Rich(q)) => r == q,
            _ => true,
        };
        let restyle = x.css.layout != y.css.layout;
        std::mem::swap(x, y);
        if measured {
            x.measures = std::mem::take(&mut y.measures);
        }
        if shaped {
            (x.lines, x.shaped_w, x.max_lines) = (std::mem::take(&mut y.lines), y.shaped_w, y.max_lines);
        }
        if restyle {
            let style = x.css.layout.clone();
            self.taffy.set_style(a, style).unwrap();
        } else if !measured {
            self.taffy.mark_dirty(a).unwrap();
        }
        let (old, born): (Vec<NodeId>, Vec<NodeId>) = (self.taffy.child_ids(a).collect(), new.taffy.child_ids(b).collect());
        if old.len() == born.len() {
            for (a, b) in old.into_iter().zip(born) {
                self.sync(a, new, b);
            }
            return;
        }
        for child in old {
            self.prune(child);
        }
        for child in born {
            let node = self.graft(new, child);
            self.taffy.add_child(a, node).unwrap();
        }
    }

    /// Takes a box and all in it out of the tree.
    fn prune(&mut self, node: NodeId) {
        let children: Vec<NodeId> = self.taffy.child_ids(node).collect();
        for child in children {
            self.prune(child);
        }
        self.taffy.remove(node).unwrap();
    }

    /// Moves a box of another tree, and all in it, into this one.
    fn graft(&mut self, from: &mut Tree, b: NodeId) -> NodeId {
        let blank = Item::new(String::new(), Css::default(), Font::TV, Content::None);
        let item = std::mem::replace(from.taffy.get_node_context_mut(b).unwrap(), blank);
        let node = self.taffy.new_leaf_with_context(item.css.layout.clone(), item).unwrap();
        let children: Vec<NodeId> = from.taffy.child_ids(b).collect();
        for child in children {
            let grafted = self.graft(from, child);
            self.taffy.add_child(node, grafted).unwrap();
        }
        node
    }

    /// After layout: each text not shaped yet shaped, at the width it was
    /// laid out at; each box's bounds; the status pill's size.
    fn settle(&mut self) {
        self.pill = None;
        let mut order = Vec::new();
        let mut stack = vec![self.root];
        while let Some(node) = stack.pop() {
            order.push(node);
            stack.extend(self.taffy.child_ids(node));
            let l = self.taffy.layout(node).unwrap();
            let w = l.size.width - l.padding.left - l.padding.right - l.border.left - l.border.right;
            let high = l.size.height - l.padding.top - l.padding.bottom - l.border.top - l.border.bottom;
            let size = (l.size.width, l.size.height);
            let item = self.taffy.get_node_context_mut(node).unwrap();
            if item.css.fit_h {
                // Layout rounds a box to whole pixels: nine lines of 33.6 are 302 high, which is not eight.
                let room = Some(((high + 1.0) / item.font.line_px()).floor().max(1.0) as usize);
                if item.max_lines != room {
                    item.max_lines = room;
                    item.lines.clear();
                }
            }
            if matches!(item.content, Content::Text(_) | Content::Rich(_)) && (item.lines.is_empty() || item.shaped_w != w) {
                item.lines = shape_lines(item, w + 1.0, w + 1.0);
                item.shaped_w = w;
            }
            if item.class == "status" {
                self.pill.get_or_insert(size);
            }
        }
        // Each box's bounds, after its children's.
        for &node in order.iter().rev() {
            let l = *self.taffy.layout(node).unwrap();
            let (mut b, mut fixed) = ([0.0, 0.0, l.size.width, l.size.height], true);
            for child in self.taffy.child_ids(node) {
                let c = self.taffy.get_node_context(child).unwrap();
                if c.css.layout.display == Display::None || c.css.hidden {
                    continue;
                }
                let at = self.taffy.layout(child).unwrap().location;
                let cb = c.bounds;
                b = [b[0].min(at.x + cb[0]), b[1].min(at.y + cb[1]), b[2].max(at.x + cb[2]), b[3].max(at.y + cb[3])];
                let still = (c.css.translate, c.css.translate_own) == ((0.0, 0.0), (0.0, 0.0));
                fixed &= c.fixed && c.css.motion.is_none() && c.css.scale == 1.0 && still;
            }
            let item = self.taffy.get_node_context_mut(node).unwrap();
            if item.css.clip {
                // Clipped: nothing in it gets out, moving or not.
                (b, fixed) = ([0.0, 0.0, l.size.width, l.size.height], true);
            }
            // A text may run past its box, a little ink past its advance.
            let ink = item.lines.iter().map(|line| line.width).fold(0.0, f32::max) + item.font.size;
            if !item.lines.is_empty() {
                b = [b[0].min(l.size.width - ink), b[1] - item.font.size, b[2].max(ink), b[3] + item.font.size];
            }
            if let Some((w, offset, _)) = item.css.outline {
                let out = w + offset;
                b = [b[0] - out, b[1] - out, b[2] + out, b[3] + out];
            }
            if matches!(item.content, Content::Wave(_)) {
                // The wave is drawn over the whole screen.
                (b, fixed) = ([f32::MIN / 4.0, f32::MIN / 4.0, f32::MAX / 4.0, f32::MAX / 4.0], false);
            }
            item.bounds = b;
            item.fixed = fixed;
        }
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    pub fn item(&self, node: NodeId) -> &Item {
        self.taffy.get_node_context(node).unwrap()
    }

    pub fn children(&self, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.taffy.child_ids(node)
    }

    pub fn layout_of(&self, node: NodeId) -> &taffy::Layout {
        self.taffy.layout(node).unwrap()
    }
}

/// Whether two fonts set text at the same size: all but its colour and
/// alignment.
fn same_size(a: &Font, b: &Font) -> bool {
    Font { color: b.color, center: b.center, ..*a } == *b
}

/// A text box's size: one line when it does not wrap, else greedy word wrap
/// at the width it has (min-content: its widest word). Rich text breaks the
/// same way, and at its newlines.
fn measure(item: &mut Item, known: taffy::Size<Option<f32>>, available: taffy::Size<AvailableSpace>) -> taffy::Size<f32> {
    let max_w = known.width.or(match available.width {
        AvailableSpace::Definite(w) => Some(w),
        AvailableSpace::MinContent => Some(0.0),
        AvailableSpace::MaxContent => None,
    });
    let wrap = if item.font.nowrap { None } else { max_w };
    let (widest, count) = match item.measures.iter().find(|m| m.0 == wrap) {
        Some(&(_, widest, count)) => (widest, count),
        None => {
            let font = &item.font;
            let (widest, count) = match &item.content {
                Content::Text(s) => {
                    let lines = lines(font, s, wrap);
                    (lines.iter().map(|l| font.width(l)).fold(0.0, f32::max), lines.len())
                }
                Content::Rich(runs) => {
                    let lines = rich_lines(runs, wrap);
                    let width = |l: &Vec<(Font, String)>| l.iter().map(|(f, s)| f.width(s)).sum::<f32>();
                    (lines.iter().map(width).fold(0.0, f32::max), lines.len())
                }
                _ => return taffy::Size::ZERO,
            };
            if item.measures.len() == 8 {
                item.measures.remove(0);
            }
            item.measures.push((wrap, widest, count));
            (widest, count)
        }
    };
    // A forced break (<br>) is not a line that did not fit.
    let forced = matches!(&item.content, Content::Rich(runs) if runs.iter().any(|r| r.text.contains('\n')));
    taffy::Size {
        width: known.width.unwrap_or(fit(widest, if forced { 1 } else { count }, available)),
        height: known.height.unwrap_or(count as f32 * item.font.line_px()),
    }
}

/// A text box's width, shrunk to fit (CSS fit-content): as wide as its text
/// on one line, or, when that does not fit, all the width there is.
fn fit(widest: f32, lines: usize, available: taffy::Size<AvailableSpace>) -> f32 {
    match available.width {
        AvailableSpace::Definite(w) if lines > 1 => widest.max(w),
        _ => widest,
    }
}

/// Rich text broken into lines no wider than max_w, greedily at spaces as
/// plain text is, and at its newlines: each line its pieces, in their fonts.
pub fn rich_lines(runs: &[Run], max_w: Option<f32>) -> Vec<Vec<(Font, String)>> {
    let mut lines = vec![Vec::new()];
    let mut width = 0.0;
    let mut space: Option<Font> = None;
    for run in runs {
        let text = if run.font.upper { run.text.to_uppercase() } else { run.text.clone() };
        for (i, segment) in text.split('\n').enumerate() {
            if i > 0 {
                lines.push(Vec::new());
                width = 0.0;
                space = None;
            }
            for (j, word) in segment.split(' ').enumerate() {
                if j > 0 {
                    space = Some(run.font);
                }
                if word.is_empty() {
                    continue;
                }
                let line: &mut Vec<(Font, String)> = lines.last_mut().unwrap();
                let gap = space.filter(|_| !line.is_empty()).map_or(0.0, |f| f.width(" "));
                let w = run.font.width(word);
                if !line.is_empty() && max_w.is_some_and(|m| width + gap + w > m + 0.02) {
                    lines.push(vec![(run.font, word.to_owned())]);
                    width = w;
                } else {
                    if gap > 0.0 {
                        line.push((space.unwrap(), " ".to_owned()));
                    }
                    line.push((run.font, word.to_owned()));
                    width += gap + w;
                }
                space = None;
            }
        }
    }
    lines
}

/// Text broken into lines no wider than max_w (None: no limit), at spaces,
/// greedily, as CSS does for plain text. Runs of spaces collapse into one,
/// and none is left at either end (white-space: normal and nowrap).
pub fn lines(font: &Font, s: &str, max_w: Option<f32>) -> Vec<String> {
    let s = s.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    let s = if font.upper { s.to_uppercase() } else { s };
    let Some(max_w) = max_w else {
        return vec![s];
    };
    // A line's width grows by a space and a word, and the kerning either
    // side of the space: what font.width of the longer line would give,
    // without measuring it all again for each word.
    let st = &STYLES[font.style()];
    let space = font.width(" ");
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut width = 0.0;
    for word in s.split(' ') {
        let w = font.width(word);
        if line.is_empty() {
            line.push_str(word);
            width = w;
            continue;
        }
        let (last, first) = (line.chars().last(), word.chars().next());
        let edges = last.map_or(0.0, |c| st.kern(c, ' ')) + first.map_or(0.0, |c| st.kern(' ', c));
        let longer = width + space + edges + w;
        // A hair of slack, as layout widths are rounded and Blink's are in 1/64 px.
        if longer > max_w + 0.02 {
            lines.push(std::mem::replace(&mut line, word.to_owned()));
            width = w;
        } else {
            line.push(' ');
            line.push_str(word);
            width = longer;
        }
    }
    lines.push(line);
    lines
}

/// The springs behind what moves, by Motion key, carried from tree to tree,
/// and the wave's colour.
#[derive(Default)]
pub struct Motions {
    springs: HashMap<String, [Spring; 2]>,
    wave: Option<[Spring; 3]>,
}

impl Motions {
    /// Points the springs at a new tree's values; keys it no longer has go.
    pub fn retarget(&mut self, tree: &Tree) {
        let mut seen = HashMap::with_capacity(self.springs.len());
        let mut wave = None;
        let mut stack = vec![tree.root()];
        while let Some(node) = stack.pop() {
            let item = tree.item(node);
            match &item.css.motion {
                Some(Motion::Track(key)) => {
                    let (x, y) = item.css.translate;
                    let mut s = self.springs.remove(key).unwrap_or_else(|| [track(x), track(y)]);
                    s[0].to(x);
                    s[1].to(y);
                    seen.insert(key.clone(), s);
                }
                Some(Motion::Grow(key)) => {
                    let mut s = self.springs.remove(key).unwrap_or_else(|| [grow(1.0), grow(0.0)]);
                    s[0].to(item.css.scale);
                    seen.insert(key.clone(), s);
                }
                Some(Motion::Reveal(key, open)) => {
                    let mut s = self.springs.remove(key).unwrap_or_else(|| [reveal(), reveal()]);
                    s[0].to(if *open { 1.0 } else { 0.0 });
                    seen.insert(key.clone(), s);
                }
                None => {}
            }
            if let Content::Wave(c) = item.content {
                wave = Some(c);
            }
            stack.extend(tree.children(node));
        }
        self.springs = seen;
        match (wave, &mut self.wave) {
            (Some(c), Some(springs)) => {
                for (s, v) in springs.iter_mut().zip([c.0, c.1, c.2]) {
                    s.to(v);
                }
            }
            (Some(c), None) => self.wave = Some([c.0, c.1, c.2].map(|v| Spring::new(v, 20.0, 0.001))),
            (None, _) => self.wave = None,
        }
    }

    /// Advances every spring; true while any moves.
    pub fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for s in self.springs.values_mut().flatten().chain(self.wave.iter_mut().flatten()) {
            s.step(dt);
            moving |= s.moving();
        }
        moving
    }

    /// A node's translation and scale as they are now, for a box of size (w, h).
    pub fn transform(&self, css: &Css, (w, h): (f32, f32)) -> ((f32, f32), f32) {
        let ((x, y), s) = self.moved(css);
        ((x + css.translate_own.0 * w, y + css.translate_own.1 * h), s)
    }

    fn moved(&self, css: &Css) -> ((f32, f32), f32) {
        match &css.motion {
            Some(Motion::Track(key)) => match self.springs.get(key) {
                Some([x, y]) => ((x.value, y.value), css.scale),
                None => (css.translate, css.scale),
            },
            Some(Motion::Grow(key)) => match self.springs.get(key) {
                Some([s, _]) => (css.translate, s.value),
                None => (css.translate, css.scale),
            },
            Some(Motion::Reveal(..)) | None => (css.translate, css.scale),
        }
    }

    /// How open a notification is, 0 to 1 (Motion::Reveal).
    pub fn revealed(&self, css: &Css) -> Option<f32> {
        match &css.motion {
            Some(Motion::Reveal(key, open)) => {
                Some(self.springs.get(key).map_or(if *open { 1.0 } else { 0.0 }, |[s, _]| s.value))
            }
            _ => None,
        }
    }

    pub fn wave(&self, target: Rgba) -> Rgba {
        match &self.wave {
            Some([r, g, b]) => Rgba(r.value, g.value, b.value, 1.0),
            None => target,
        }
    }
}

/// A rail or a list: about 180 ms to settle, as the mockup's transitions.
fn track(v: f32) -> Spring {
    Spring::new(v, 36.0, 0.05)
}

fn grow(v: f32) -> Spring {
    Spring::new(v, 40.0, 0.0002)
}

/// A notification: about 300 ms, as the mockup's clip-path transition.
fn reveal() -> Spring {
    Spring::new(0.0, 22.0, 0.001)
}

/// The boxes as JSON, in the shape the mockup's shot tool gives its boxes: every node in
/// document order with its class, its box on screen (after transforms, as
/// getBoundingClientRect has it) and its text.
/// Text that is an anonymous item goes to the box it is in, where the
/// mockup has it. Each box also has its style, in the CSS properties and
/// value syntax getComputedStyle gives the mockup's, the same ones its shot
/// tool reads.
pub fn dump(tree: &Tree, motions: &Motions) -> String {
    let mut boxes: Vec<(&str, paint::Rect, String, String)> = Vec::new();
    // The boxes open above the one walked, by depth: an anonymous text's
    // is the deepest.
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut origin = None;
    paint::walk(tree, motions, &mut |item, rect, size, depth| {
        while open.last().is_some_and(|&(d, _)| d >= depth) {
            open.pop();
        }
        // Measured from the screen, as the mockup's are, also when it is scaled.
        let (ox, oy) = *origin.get_or_insert((rect.0, rect.1));
        let rect = (rect.0 - ox, rect.1 - oy, rect.2, rect.3);
        let rich: String;
        let text = match &item.content {
            Content::Text(s) => s.trim(),
            Content::Rich(runs) => {
                rich = runs.iter().map(|r| r.text.as_str()).collect();
                rich.trim()
            }
            _ => "",
        };
        match open.last() {
            Some(&(_, parent)) if item.anonymous => {
                let own = &mut boxes[parent].2;
                *own = if own.is_empty() { text.to_owned() } else { format!("{own}{text}") };
            }
            _ => {
                open.push((depth, boxes.len()));
                boxes.push((&item.class, rect, text.to_owned(), computed(item, motions.transform(&item.css, size))));
            }
        }
    });
    let mut out = String::from("{\"boxes\": [\n");
    for (i, (class, (x, y, w, h), text, style)) in boxes.iter().enumerate() {
        let text = if text.is_empty() { String::new() } else { format!(", \"text\": {text:?}") };
        let comma = if i + 1 < boxes.len() { "," } else { "" };
        let _ = writeln!(
            out,
            "  {{\"cls\": {class:?}, \"x\": {x:.2}, \"y\": {y:.2}, \"w\": {w:.2}, \"h\": {h:.2}{text}, \"style\": {style}}}{comma}"
        );
    }
    out.push_str("]}\n");
    out
}

/// A node's style as a JSON object of CSS properties and values.
fn computed(item: &Item, ((tx, ty), scale): ((f32, f32), f32)) -> String {
    use taffy::style::{ExpandedLengthPercentage as Lp, ExpandedLengthPercentageAuto as Lpa};
    let (l, css, f) = (&item.css.layout, &item.css, &item.font);
    let px = |v: f32| format!("{v}px");
    let lp = |v: taffy::LengthPercentage| match v.expand() {
        Lp::Length(v) => px(v),
        Lp::Percent(p) => format!("{}%", p * 100.0),
    };
    let lpa = |v: taffy::LengthPercentageAuto| match v.expand() {
        Lpa::Length(v) => px(v),
        Lpa::Percent(p) => format!("{}%", p * 100.0),
        Lpa::Auto => "auto".into(),
    };
    let rgba = |c: Rgba| format!("rgba({}, {}, {}, {})", c.0 * 255.0, c.1 * 255.0, c.2 * 255.0, c.3);
    let align = |a: AlignItems| {
        let names = [
            (AlignItems::NORMAL, "normal"),
            (AlignItems::START, "start"),
            (AlignItems::END, "end"),
            (AlignItems::FLEX_START, "flex-start"),
            (AlignItems::FLEX_END, "flex-end"),
            (AlignItems::CENTER, "center"),
            (AlignItems::BASELINE, "baseline"),
            (AlignItems::STRETCH, "stretch"),
        ];
        names.iter().find(|(v, _)| *v == a).map_or("?", |(_, n)| n)
    };
    let justify = |j: JustifyContent| {
        let names = [
            (JustifyContent::NORMAL, "normal"),
            (JustifyContent::START, "start"),
            (JustifyContent::END, "end"),
            (JustifyContent::FLEX_START, "flex-start"),
            (JustifyContent::FLEX_END, "flex-end"),
            (JustifyContent::CENTER, "center"),
            (JustifyContent::STRETCH, "stretch"),
            (JustifyContent::SPACE_BETWEEN, "space-between"),
            (JustifyContent::SPACE_AROUND, "space-around"),
            (JustifyContent::SPACE_EVENLY, "space-evenly"),
        ];
        names.iter().find(|(v, _)| *v == j).map_or("?", |(_, n)| n)
    };
    let (bg, image) = match css.bg {
        Some(Paint::Solid(c)) => (rgba(c), "none".to_owned()),
        Some(Paint::Linear { angle, from, to }) => {
            (rgba(Rgba(0.0, 0.0, 0.0, 0.0)), format!("linear-gradient({angle}deg, {} 0%, {} 100%)", rgba(from), rgba(to)))
        }
        None => (rgba(Rgba(0.0, 0.0, 0.0, 0.0)), "none".to_owned()),
    };
    let (bw, bc) = match (css.border, css.sides) {
        (Some(b), _) => b,
        (None, Some((sides, c))) => (sides[0], c),
        (None, None) => (0.0, f.color),
    };
    let (ow, oo, oc) = css.outline.unwrap_or((0.0, 0.0, f.color));
    let corner = |bit: u8| px(if css.corners & bit != 0 { css.radius } else { 0.0 });
    let transform = if (tx, ty, scale) == (0.0, 0.0, 1.0) {
        "none".to_owned()
    } else {
        format!("matrix({scale}, 0, 0, {scale}, {tx}, {ty})")
    };
    let props: [(&str, String); 42] = [
        (
            "display",
            match l.display {
                Display::Flex => "flex",
                Display::Grid => "grid",
                Display::Block => "block",
                _ => "none",
            }
            .into(),
        ),
        (
            "position",
            match l.position {
                Position::Relative => "relative",
                Position::Absolute => "absolute",
                _ => "static",
            }
            .into(),
        ),
        (
            "flex-direction",
            match l.flex_direction {
                FlexDirection::Column => "column",
                FlexDirection::RowReverse => "row-reverse",
                FlexDirection::ColumnReverse => "column-reverse",
                FlexDirection::Row => "row",
            }
            .into(),
        ),
        ("align-items", align(l.align_items).into()),
        ("justify-content", justify(l.justify_content).into()),
        ("flex-grow", l.flex_grow.to_string()),
        ("flex-shrink", l.flex_shrink.to_string()),
        ("row-gap", lp(l.gap.height)),
        ("column-gap", lp(l.gap.width)),
        ("padding-top", lp(l.padding.top)),
        ("padding-right", lp(l.padding.right)),
        ("padding-bottom", lp(l.padding.bottom)),
        ("padding-left", lp(l.padding.left)),
        ("margin-top", lpa(l.margin.top)),
        ("margin-right", lpa(l.margin.right)),
        ("margin-bottom", lpa(l.margin.bottom)),
        ("margin-left", lpa(l.margin.left)),
        ("font-size", px(f.size)),
        ("font-weight", f.weight.to_string()),
        ("line-height", px(f.line_px())),
        ("letter-spacing", if f.tracking == 0.0 { "normal".into() } else { px(f.tracking * f.size) }),
        ("color", rgba(f.color)),
        ("background-color", bg),
        ("background-image", image),
        ("border-top-width", px(bw)),
        ("border-top-color", rgba(bc)),
        ("border-top-left-radius", corner(crate::batch::TOP_LEFT)),
        ("border-top-right-radius", corner(crate::batch::TOP_RIGHT)),
        ("border-bottom-left-radius", corner(crate::batch::BOTTOM_LEFT)),
        ("border-bottom-right-radius", corner(crate::batch::BOTTOM_RIGHT)),
        ("outline-style", if css.outline.is_some() { "solid" } else { "none" }.into()),
        ("outline-width", px(ow)),
        ("outline-offset", px(oo)),
        ("outline-color", rgba(oc)),
        ("opacity", (css.opacity * css.dim.map_or(1.0, |(k, _)| k)).to_string()),
        ("transform", transform),
        ("overflow-x", if css.clip { "hidden" } else { "visible" }.into()),
        ("visibility", if css.hidden { "hidden" } else { "visible" }.into()),
        ("white-space", if f.nowrap { "nowrap" } else { "normal" }.into()),
        ("text-transform", if f.upper { "uppercase" } else { "none" }.into()),
        ("text-align", if f.center { "center" } else { "start" }.into()),
        ("text-overflow", if css.ellipsis { "ellipsis" } else { "clip" }.into()),
    ];
    let fields: Vec<String> = props.iter().map(|(k, v)| format!("{k:?}: {v:?}")).collect();
    format!("{{{}}}", fields.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Widths Chrome gives these runs in Figtree 30 px, weight 400 (spans in
    /// headless Chromium, as the mockup's shots are taken).
    const CHROME: [(&str, f32); 9] = [
        ("Konsola", 105.4844),
        ("gotowa.", 108.0),
        ("wbudowanych,", 202.5938),
        ("wgrywasz", 133.8906),
        (" ", 7.4219),
        ("AV", 39.8125),
        ("To", 32.125),
        ("ww", 47.0469),
        ("Konsola jest gotowa. Brakuje tylko gier: Sol nie ma wbudowanych, wgrywasz własne.", 1128.6875),
    ];

    #[test]
    fn text_is_as_wide_as_in_chrome() {
        let font = Font { size: 30.0, ..Font::TV };
        for (run, width) in CHROME {
            let ours = font.width(run);
            assert!((ours - width).abs() < 0.15, "{run:?}: {ours} here, {width} in Chrome");
        }
    }

    /// A text too long for its box keeps the lines there is room for, the last ended with an ellipsis,
    /// and gives up its height to what is under it. One that fits is left whole.
    #[test]
    fn a_text_keeps_the_lines_its_box_has_room_for() {
        let laid_out = |text: &str| {
            let mut tree = Tree::new();
            tree.el("box", css().col().size(300.0, 130.0), |t| {
                t.text("about", css().fs(T_XS).lh(1.25).min_h(0.0).fit_h(), text);
                t.leaf("facts", css().rigid().h(40.0));
            });
            tree.layout();
            let column = tree.children(tree.root()).next().unwrap();
            let about = tree.children(column).next().unwrap();
            let lines: Vec<String> = tree.item(about).lines.iter()
                .map(|l| l.pieces.iter().flat_map(|p| p.shaped.glyphs.iter().map(|(_, g)| g.c)).collect())
                .collect();
            (lines, tree.layout_of(about).size.height)
        };
        let (lines, high) = laid_out(&"word ".repeat(200));
        assert_eq!((lines.len(), high), (3, 90.0), "three lines of 30 in the 90 the facts leave");
        assert!(lines[2].ends_with('…'), "{:?}", lines[2]);
        assert!(!lines[1].ends_with('…'));
        let (lines, _) = laid_out("word word");
        assert_eq!(lines, ["word word"]);
    }

    /// A box hidden as the absolute box placed in it goes: taffy rounds the
    /// hidden box's layout with its old list of them (renew_hoisting).
    #[test]
    fn hidden_box_loses_its_absolute_child() {
        let mut tree = Tree::new();
        tree.el("box", css().rel(), |t| t.leaf("dot", css().abs()));
        tree.layout();
        let mut new = Tree::new();
        new.el("box", css().rel().none(), |t| {
            t.leaf("a", css());
            t.leaf("b", css());
        });
        tree.update(&mut new);
        let shown = tree.children(tree.root()).next().unwrap();
        assert_eq!(tree.children(shown).count(), 2);
    }
}
