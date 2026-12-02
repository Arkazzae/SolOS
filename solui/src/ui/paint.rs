//! Painting a laid-out Tree into a Batch, in the order Chrome paints the
//! mockup: a box's background and border, its content (text, icon,
//! picture), its children (those in flow first, then the positioned and
//! transformed ones, each in document order) and last its outline.
//! Transforms, with the motions' values, scale and move whole subtrees;
//! glyphs and icons keep their baked size, only their places scale.
//! overflow: hidden cuts what is under it, and where a fill or a picture
//! reaches a rounded corner of the cut, that corner rounds it too.
//!
//! Pictures are decoded off the frame loop by Pictures and fade in as they
//! arrive; until then their box shows what is under it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use taffy::{Display, NodeId, Position};

use crate::batch::{self, Batch, Fill, Quad, Rgba};
use crate::images::{self, Image, Images, Padded, Pixels};
use crate::motion::Spring;
use crate::ui::wave::Wave;
use crate::ui::{Content, Css, Fit, Item, Motions, Paint, Picture, Tree};

/// A rectangle on screen: x, y, w, h.
pub type Rect = (f32, f32, f32, f32);

/// Where a node's own coordinates land on screen: scaled, then moved.
#[derive(Clone, Copy)]
struct Xf {
    s: f32,
    x: f32,
    y: f32,
}

impl Xf {
    const IDENTITY: Xf = Xf { s: 1.0, x: 0.0, y: 0.0 };

    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        (x * self.s + self.x, y * self.s + self.y)
    }

    fn rect(&self, (x, y, w, h): Rect) -> Rect {
        let (x, y) = self.point(x, y);
        (x, y, w * self.s, h * self.s)
    }

    /// Then a CSS transform of a box: translate, and scale about its centre.
    fn then(&self, (x, y, w, h): Rect, (tx, ty): (f32, f32), s: f32) -> Xf {
        if (tx, ty) == (0.0, 0.0) && s == 1.0 {
            return *self;
        }
        let (cx, cy) = (x + w / 2.0, y + h / 2.0);
        let (ox, oy) = (cx * (1.0 - s) + tx, cy * (1.0 - s) + ty);
        Xf { s: s * self.s, x: ox * self.s + self.x, y: oy * self.s + self.y }
    }
}

/// Whether a box, or anything in it, may show inside the clip and on the
/// screen; always for a box with something in it that moves by itself.
fn in_sight(item: &Item, own: Rect, xf: Xf, clip: Option<Clip>) -> bool {
    if !item.fixed {
        return true;
    }
    let b = item.bounds;
    let (x, y, w, h) = xf.rect((own.0 + b[0], own.1 + b[1], b[2] - b[0], b[3] - b[1]));
    let (vw, vh) = super::view();
    let (cx, cy, cw, ch) = clip.map_or((0.0, 0.0, vw, vh), |c| c.rect);
    let (x0, y0, x1, y1) = (cx.max(0.0), cy.max(0.0), (cx + cw).min(vw), (cy + ch).min(vh));
    x < x1 && x + w > x0 && y < y1 && y + h > y0
}

/// The corners of a box, in this order, as batch's corner bits.
const CORNERS: [u8; 4] = [batch::TOP_LEFT, batch::TOP_RIGHT, batch::BOTTOM_LEFT, batch::BOTTOM_RIGHT];

/// What overflow: hidden leaves visible: a rectangle, and the radius of
/// each of its corners (in CORNERS order).
#[derive(Clone, Copy)]
struct Clip {
    rect: Rect,
    radii: [f32; 4],
}

impl Clip {
    fn of(r: Rect, css: &Css, scale: f32) -> Clip {
        Clip { rect: r, radii: CORNERS.map(|bit| if css.corners & bit != 0 { css.radius * scale } else { 0.0 }) }
    }

    /// Both cuts: the overlap, each corner rounded by whichever box has a
    /// corner there.
    fn and(self, other: Clip) -> Clip {
        let edges = |(x, y, w, h): Rect| (x, y, x + w, y + h);
        let (a, b) = (edges(self.rect), edges(other.rect));
        let (x0, y0, x1, y1) = (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3));
        let near = |p: f32, q: f32| (p - q).abs() < 0.5;
        let corner = |(x, y, w, h): Rect, i: usize| {
            let (cx, cy) = (if i % 2 == 0 { x } else { x + w }, if i < 2 { y } else { y + h });
            let (px, py) = (if i % 2 == 0 { x0 } else { x1 }, if i < 2 { y0 } else { y1 });
            near(cx, px) && near(cy, py)
        };
        let radii = std::array::from_fn(|i| {
            let ra = if corner(self.rect, i) { self.radii[i] } else { 0.0 };
            let rb = if corner(other.rect, i) { other.radii[i] } else { 0.0 };
            ra.max(rb)
        });
        Clip { rect: (x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)), radii }
    }
}

/// Calls `f` for every node in document order, with its box on screen, its
/// own (untransformed) size and its depth in the tree.
pub fn walk<'a>(tree: &'a Tree, motions: &Motions, f: &mut impl FnMut(&'a Item, Rect, (f32, f32), usize)) {
    fn visit<'a>(
        tree: &'a Tree,
        motions: &Motions,
        node: NodeId,
        origin: (f32, f32),
        xf: Xf,
        depth: usize,
        f: &mut impl FnMut(&'a Item, Rect, (f32, f32), usize),
    ) {
        let item = tree.item(node);
        if item.css.layout.display == Display::None {
            return;
        }
        let l = tree.layout_of(node);
        let own = (origin.0 + l.location.x, origin.1 + l.location.y, l.size.width, l.size.height);
        let (t, s) = motions.transform(&item.css, (own.2, own.3));
        let xf = xf.then(own, t, s);
        f(item, xf.rect(own), (own.2, own.3), depth);
        for child in tree.children(node) {
            visit(tree, motions, child, (own.0, own.1), xf, depth + 1, f);
        }
    }
    visit(tree, motions, tree.root(), (0.0, 0.0), Xf::IDENTITY, 0, f);
}

/// Paints the tree.
pub fn paint(tree: &Tree, motions: &Motions, pictures: &Pictures, wave: &mut Wave, batch: &mut Batch) {
    // The wave is not drawn under what covers it: collected first, cut to
    // the clips they are under.
    wave.holes.clear();
    holes(tree, motions, tree.root(), (0.0, 0.0), Xf::IDENTITY, None, &mut wave.holes);
    // Notifications grow out of the status pill: its size is where they start.
    let mut p = Painter { motions, pictures, wave, batch, pill: tree.pill.unwrap_or((64.0, 64.0)) };
    p.node(tree, tree.root(), (0.0, 0.0), Xf::IDENTITY, None, 1.0);
    p.batch.clip(None);
}

fn holes(
    tree: &Tree,
    motions: &Motions,
    node: NodeId,
    origin: (f32, f32),
    xf: Xf,
    clip: Option<Clip>,
    out: &mut Vec<(f32, f32, f32, f32)>,
) {
    let item = tree.item(node);
    if item.css.layout.display == Display::None {
        return;
    }
    let l = tree.layout_of(node);
    let own = (origin.0 + l.location.x, origin.1 + l.location.y, l.size.width, l.size.height);
    let (t, s) = motions.transform(&item.css, (own.2, own.3));
    let xf = xf.then(own, t, s);
    if !in_sight(item, own, xf, clip) {
        return;
    }
    let r = xf.rect(own);
    if item.css.covers {
        let radius = (item.css.radius * xf.s).round();
        let (cx0, cy0, cx1, cy1) = match clip {
            Some(Clip { rect: (x, y, w, h), .. }) => (x, y, x + w, y + h),
            None => (f32::MIN, f32::MIN, f32::MAX, f32::MAX),
        };
        let (x0, y0) = (r.0.round(), r.1.round());
        let (x1, y1) = ((r.0 + r.2).round(), (r.1 + r.3).round());
        let hole = (x0.max(cx0), (y0 + radius).max(cy0), x1.min(cx1), (y1 - radius).min(cy1));
        if hole.0 < hole.2 && hole.1 < hole.3 {
            out.push(hole);
        }
        return;
    }
    let clip = if item.css.clip {
        let own = Clip::of(r, &item.css, xf.s);
        Some(clip.map_or(own, |c| c.and(own)))
    } else {
        clip
    };
    for child in tree.children(node) {
        holes(tree, motions, child, (own.0, own.1), xf, clip, out);
    }
}

struct Painter<'a> {
    motions: &'a Motions,
    pictures: &'a Pictures,
    wave: &'a mut Wave,
    batch: &'a mut Batch,
    /// The status pill's size, a notification's when closed.
    pill: (f32, f32),
}

impl Painter<'_> {
    fn node(&mut self, tree: &Tree, node: NodeId, origin: (f32, f32), xf: Xf, clip: Option<Clip>, opacity: f32) {
        let item = tree.item(node);
        let css = &item.css;
        if css.layout.display == Display::None || css.hidden {
            return;
        }
        let l = tree.layout_of(node);
        let own = (origin.0 + l.location.x, origin.1 + l.location.y, l.size.width, l.size.height);
        let (t, s) = self.motions.transform(css, (own.2, own.3));
        let xf = xf.then(own, t, s);
        if !in_sight(item, own, xf, clip) {
            return;
        }
        let r = xf.rect(own);
        let mut opacity = opacity * css.opacity;
        self.batch.clip(clip.map(|c| c.rect));

        // A notification shows the part of its box that has opened, from the
        // pill's size in its top right corner, and its content fades in last.
        let reveal = self.motions.revealed(css);
        let (r, radius, inner_opacity) = match reveal {
            Some(v) => {
                let (pw, ph) = (self.pill.0.min(r.2), self.pill.1.min(r.3));
                let lerp = |a: f32, b: f32| a + (b - a) * v;
                let (w, h) = (lerp(pw, r.2), lerp(ph, r.3));
                let shown = (r.0 + r.2 - w, r.1, w, h);
                opacity *= (v * 5.0).min(1.0);
                (shown, lerp(ph / 2.0, css.radius * xf.s), ((v - 0.45) / 0.55).clamp(0.0, 1.0))
            }
            None => (r, css.radius * xf.s, 1.0),
        };

        if css.bg.is_some() || css.border.is_some() {
            let fill = match css.bg {
                Some(Paint::Solid(c)) => Fill::Solid(c),
                Some(Paint::Linear { angle, from, to }) => Fill::Linear { angle, from, to },
                None => Fill::Solid(Rgba(0.0, 0.0, 0.0, 0.0)),
            };
            let mut q = Quad::rect(r.0, r.1, r.2, r.3, fill).rounded(radius).corners(css.corners);
            if let Some((w, c)) = css.border {
                q = q.bordered(w * xf.s, c);
            }
            self.push(Quad { opacity, ..q }, clip);
        }

        if let Some((w, c)) = css.ring {
            let clear = Fill::Solid(Rgba(0.0, 0.0, 0.0, 0.0));
            let ring = Quad::rect(r.0, r.1, r.2, r.3, clear).rounded(css.radius * xf.s).bordered(w * xf.s, c);
            self.batch.push(Quad { opacity, ..ring });
        }
        if let Some(([top, right, bottom, left], c)) = css.sides {
            let (x, y, w, h) = r;
            let s = xf.s;
            let strips = [
                (x, y, w, top * s),
                (x + w - right * s, y + top * s, right * s, h - (top + bottom) * s),
                (x, y + h - bottom * s, w, bottom * s),
                (x, y + top * s, left * s, h - (top + bottom) * s),
            ];
            for (x, y, w, h) in strips.into_iter().filter(|&(_, _, w, h)| w > 0.0 && h > 0.0) {
                self.batch.push(Quad { opacity, ..Quad::rect(x, y, w, h, Fill::Solid(c)) });
            }
        }

        // The content box: inside the padding and border.
        let (pad, border) = (l.padding, l.border);
        let content = xf.rect((
            own.0 + pad.left + border.left,
            own.1 + pad.top + border.top,
            own.2 - pad.left - pad.right - border.left - border.right,
            own.3 - pad.top - pad.bottom - border.top - border.bottom,
        ));
        match &item.content {
            Content::Text(_) | Content::Rich(_) => self.text(item, content, xf.s, opacity),
            Content::Icon(icon) => self.batch.icon(*icon, content.0, content.1, item.font.color.alpha(opacity)),
            Content::Picture(p) => self.picture(css, p, r, xf.s, clip, opacity),
            Content::Wave(target) => {
                let color = self.motions.wave(*target);
                let (w, h) = super::view();
                self.wave.build(w, h, color);
                for &(corners, colors) in &self.wave.pieces {
                    self.batch.quad(corners, colors);
                }
            }
            Content::None => {}
        }

        let inner = if reveal.is_some() {
            let own = Clip { rect: r, radii: [radius; 4] };
            Some(clip.map_or(own, |c| c.and(own)))
        } else if css.clip {
            let own = Clip::of(r, css, xf.s);
            Some(clip.map_or(own, |c| c.and(own)))
        } else {
            clip
        };
        let opacity = opacity * inner_opacity;
        // In flow first, then what is positioned or transformed.
        let positioned = |n: NodeId| {
            let c = &tree.item(n).css;
            c.layout.position == Position::Absolute
                || c.motion.is_some()
                || c.scale != 1.0
                || c.translate != (0.0, 0.0)
                || c.translate_own != (0.0, 0.0)
        };
        for child in tree.children(node).filter(|&n| !positioned(n)) {
            self.node(tree, child, (own.0, own.1), xf, inner, opacity);
        }
        let mut stacked: Vec<NodeId> = tree.children(node).filter(|&n| positioned(n)).collect();
        stacked.sort_by_key(|&n| tree.item(n).css.z);
        for child in stacked {
            self.node(tree, child, (own.0, own.1), xf, inner, opacity);
        }

        if let Some((w, offset, c)) = css.outline {
            self.batch.clip(clip.map(|c| c.rect));
            let (w, offset) = (w * xf.s, offset * xf.s);
            let out = offset + w;
            let clear = Fill::Solid(Rgba(0.0, 0.0, 0.0, 0.0));
            let ring = Quad::rect(r.0 - out, r.1 - out, r.2 + 2.0 * out, r.3 + 2.0 * out, clear);
            self.batch.push(ring.rounded(css.radius * xf.s + out).bordered(w, c.alpha(opacity)));
        }
        // A group's opacity over a backdrop of one colour: the group as it
        // is, under a veil of that colour.
        if let Some((k, over)) = css.dim {
            self.batch.clip(clip.map(|c| c.rect));
            self.batch.push(Quad::rect(r.0, r.1, r.2, r.3, Fill::Solid(over.alpha(1.0 - k))));
        }
    }

    /// Pushes a quad, rounded also where it reaches a rounded corner of the
    /// clip: cut to the clip there, so the corner falls where the clip's is.
    fn push(&mut self, q: Quad, clip: Option<Clip>) {
        let Some(Clip { rect: (cx, cy, cw, ch), radii }) = clip.filter(|c| c.radii.iter().any(|&r| r > 0.0)) else {
            self.batch.push(q);
            return;
        };
        let (x0, y0, x1, y1) = (q.x.max(cx), q.y.max(cy), (q.x + q.w).min(cx + cw), (q.y + q.h).min(cy + ch));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        // How far in from each of the clip's corners the cut quad's corner is.
        let (l, t, r, b) = (x0 - cx, y0 - cy, cx + cw - x1, cy + ch - y1);
        let inset = [(l, t), (r, t), (l, b), (r, b)];
        // A corner within the clip's arc is cut by it: rounded by the clip's
        // radius, a pixel or two inside the arc for a picture set a little in
        // from the corner, so its pieces do not overlap the box's corner under
        // it (which would take another layer).
        let cut_by = |i: usize| {
            let (dx, dy) = inset[i];
            (radii[i] > 0.0 && dx.max(dy) < radii[i] - 0.5).then_some(radii[i])
        };
        let reach = (0..4).filter(|&i| cut_by(i).is_some()).fold(0, |bits, i| bits | CORNERS[i]);
        let radius = (0..4).filter_map(cut_by).fold(0.0, f32::max);
        if reach == 0 {
            self.batch.push(q);
            return;
        }
        let fill = match q.fill {
            Fill::Image(image) => {
                let f = |v: f32, from: f32, size: f32| (v - from) / size;
                Fill::Image(image.crop(f(x0, q.x, q.w), f(y0, q.y, q.h), f(x1, q.x, q.w), f(y1, q.y, q.h)))
            }
            fill => fill,
        };
        let own = if q.radius > 0.0 { q.corners } else { 0 };
        let fill_box = Some(q.fill_box.unwrap_or((q.x, q.y, q.w, q.h)));
        let cut = Quad { x: x0, y: y0, w: x1 - x0, h: y1 - y0, fill, fill_box, ..q };
        self.batch.push(cut.rounded(q.radius.max(radius)).corners(own | reach));
    }

    /// A text, plain or rich, from its lines shaped at layout; a box scaled
    /// by its motion breaks and shapes them again at its scaled width.
    fn text(&mut self, item: &Item, (x, y, w, _): Rect, scale: f32, opacity: f32) {
        let font = &item.font;
        let lh = font.line_px() * scale;
        let baseline = font.baseline() * scale;
        let rescaled;
        let lines = if scale == 1.0 {
            &item.lines
        } else {
            rescaled = crate::ui::shape_lines(item, w / scale + 1.0, w + 1.0);
            &rescaled
        };
        for (i, line) in lines.iter().enumerate() {
            let mut at = if font.center { x + (w - line.width * scale) / 2.0 } else { x };
            for p in &line.pieces {
                if !p.blank {
                    let color = p.font.color.alpha(opacity);
                    self.batch.shaped(p.font.style(), at, y + i as f32 * lh + baseline, &p.shaped, color);
                }
                at += p.advance * scale;
            }
        }
    }

    fn picture(&mut self, css: &Css, p: &Picture, r: Rect, scale: f32, clip: Option<Clip>, opacity: f32) {
        let Some((image, fade)) = self.pictures.get(p) else {
            return;
        };
        let (x, y, w, h) = match p.fit {
            Fit::Fill => r,
            Fit::Contain => {
                let k = (r.2 / image.w as f32).min(r.3 / image.h as f32);
                let (iw, ih) = (image.w as f32 * k, image.h as f32 * k);
                (r.0 + (r.2 - iw) / 2.0, r.1 + (r.3 - ih) / 2.0, iw, ih)
            }
            Fit::Cover(..) | Fit::Blur => {
                let (px, py) = if let Fit::Cover(px, py) = p.fit { (px, py) } else { (0.5, 0.5) };
                // The part of the picture of the box's shape, placed at the position.
                let (iw, ih) = (image.w as f32, image.h as f32);
                let k = (r.2 / iw).max(r.3 / ih);
                let (cw, ch) = (r.2 / k / iw, r.3 / k / ih);
                let (x0, y0) = ((1.0 - cw) * px, (1.0 - ch) * py);
                let q = Quad::rect(r.0, r.1, r.2, r.3, Fill::Image(image.crop(x0, y0, x0 + cw, y0 + ch)));
                let q = q.rounded(css.radius * scale).corners(css.corners);
                self.push(Quad { opacity: opacity * fade, ..q }, clip);
                return;
            }
        };
        let q = Quad::rect(x, y, w, h, Fill::Image(image)).rounded(css.radius * scale).corners(css.corners);
        self.push(Quad { opacity: opacity * fade, ..q }, clip);
    }
}

/// A picture's key: its file, the box it is shrunk to, and how it takes the
/// box (Making).
type Key = (String, Option<(u32, u32)>, Making);

/// How a picture is made for its box: inside it (Fill, Contain), covering
/// it, or covering it blurred (Fit::Blur).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Making {
    Inside,
    Cover,
    Blur,
}

impl Making {
    fn of(fit: Fit) -> Making {
        match fit {
            Fit::Fill | Fit::Contain => Making::Inside,
            Fit::Cover(..) => Making::Cover,
            Fit::Blur => Making::Blur,
        }
    }
}

enum Entry {
    Loading,
    /// In the image atlas, and its opacity, from 0 when it arrives.
    Ready(Image, Spring),
    Failed,
}

/// A picture as it is shown: shrunk to a box (or not), covering it, blurred
/// or inside it; the screen it was last wanted for (Pictures::screen's
/// count); where it is.
struct Look {
    within: Option<(u32, u32)>,
    cover: Making,
    seen: u64,
    entry: Entry,
}

/// Pictures from the assets directory, decoded and shrunk on three threads,
/// so a core stays free for the frame loop, and put in the image atlas as
/// they arrive.
pub struct Pictures {
    dir: PathBuf,
    /// By file, then by the box and the fit: found by the file's path as it
    /// is, with no key made for each look.
    entries: HashMap<String, Vec<Look>>,
    jobs: Sender<(Key, PathBuf)>,
    done: Receiver<(Key, Result<Padded, String>)>,
    waiting: usize,
    /// The screens built so far, each of which asks for its pictures.
    screen: u64,
    /// The large pictures in the atlas's slots (Images::slotted).
    slots: [Option<Key>; images::SLOTS],
    /// The atlas ran out of room: it is to be emptied and the screen's
    /// pictures put in again.
    pub full: bool,
    /// Since it was emptied, the pictures decoded, held until all are here:
    /// they go in together, the tallest first. Put in as they came, short
    /// ones could take every shelf's height and leave a tall one none, over
    /// and over.
    refill: Option<Vec<(Key, Padded)>>,
}

impl Pictures {
    pub fn new(dir: &Path) -> Pictures {
        let (jobs, queue) = channel::<(Key, PathBuf)>();
        let (send, done) = channel();
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..3 {
            let (queue, send) = (Arc::clone(&queue), send.clone());
            std::thread::spawn(move || {
                loop {
                    let Ok((key, path)) = queue.lock().unwrap().recv() else {
                        return;
                    };
                    // Made ready for the atlas here too: the frame loop only uploads it.
                    let pixels = Pixels::load(&path)
                        .map(|p| match (key.1, key.2) {
                            (Some(within), Making::Blur) => p.blurred(within),
                            (Some(within), how) => fit_within(p, within, how == Making::Cover),
                            (None, _) => p,
                        })
                        .and_then(|p| images::pad(p.w, p.h, &p.rgba));
                    if send.send((key, pixels)).is_err() {
                        return;
                    }
                }
            });
        }
        let entries = HashMap::new();
        let slots = Default::default();
        Pictures { dir: dir.to_owned(), entries, jobs, done, waiting: 0, screen: 0, slots, full: false, refill: None }
    }

    fn look(&mut self, path: &str, within: Option<(u32, u32)>, cover: Making) -> Option<&mut Look> {
        self.entries.get_mut(path)?.iter_mut().find(|l| l.within == within && l.cover == cover)
    }

    fn entry(&self, p: &Picture) -> Option<&Entry> {
        let cover = Making::of(p.fit);
        let looks = self.entries.get(p.path.as_str())?;
        looks.iter().find(|l| l.within == p.shrink && l.cover == cover).map(|l| &l.entry)
    }

    /// A screen is built: the pictures it wants are asked for next.
    pub fn screen(&mut self) {
        self.screen += 1;
    }

    /// Asks for a picture, if not yet asked for.
    pub fn want(&mut self, p: &Picture) {
        let (screen, cover) = (self.screen, Making::of(p.fit));
        if let Some(look) = self.look(&p.path, p.shrink, cover) {
            look.seen = screen;
            return;
        }
        let key = (p.path.clone(), p.shrink, cover);
        let look = Look { within: key.1, cover, seen: screen, entry: Entry::Loading };
        self.entries.entry(key.0.clone()).or_default().push(look);
        self.waiting += 1;
        let _ = self.jobs.send((key, self.dir.join(&p.path)));
    }

    /// A picture that has arrived, and its opacity.
    pub fn get(&self, p: &Picture) -> Option<(Image, f32)> {
        match self.entry(p) {
            Some(Entry::Ready(image, fade)) => Some((*image, fade.value)),
            _ => None,
        }
    }

    /// A slot for a large picture: an empty one, or the one whose picture
    /// the last screen built did not want, which is forgotten. None when
    /// the screen shows both.
    fn slot(&mut self) -> Option<usize> {
        let seen = |p: &mut Pictures, i: usize| {
            let (path, within, cover) = p.slots[i].clone()?;
            p.look(&path, within, cover).map(|l| l.seen)
        };
        let i = (0..images::SLOTS).min_by_key(|&i| seen(self, i).unwrap_or(0))?;
        if seen(self, i).is_some_and(|s| s == self.screen) {
            return None;
        }
        if let Some((path, within, cover)) = self.slots[i].take()
            && let Some(looks) = self.entries.get_mut(&path)
        {
            looks.retain(|l| !(l.within == within && l.cover == cover));
        }
        Some(i)
    }

    /// Gives back the room of the pictures on the shelves that the screen
    /// built last does not show, forgetting them, as the shelves run out of
    /// room: the ones it shows stay where they are.
    fn make_room(&mut self, images: &mut Images) {
        let screen = self.screen;
        for looks in self.entries.values_mut() {
            looks.retain(|l| match &l.entry {
                Entry::Ready(image, _) if l.seen != screen && images.shelved(image) => {
                    images.release(image);
                    false
                }
                _ => true,
            });
        }
        self.entries.retain(|_, looks| !looks.is_empty());
        images.tidy();
    }

    /// Puts the pictures decoded since the last call in the atlas, about a
    /// megabyte of them a frame (the rest come with the next ones: on the
    /// Pi an upload costs a few milliseconds a hundred KB). Returns whether
    /// any came, and whether more are on their way.
    pub fn receive(&mut self, gl: &glow::Context, images: &mut Images) -> (bool, bool) {
        const BUDGET: usize = 1 << 20;
        let (mut came, mut bytes) = (false, 0);
        while bytes < BUDGET
            && let Ok((key, pixels)) = self.done.try_recv()
        {
            self.waiting -= 1;
            match (self.refill.as_mut(), pixels) {
                (Some(held), Ok(p)) => held.push((key, p)),
                (_, pixels) => {
                    let put = self.put(gl, images, key, pixels, true);
                    came |= put > 0;
                    bytes += put;
                }
            }
        }
        if self.waiting == 0
            && let Some(mut held) = self.refill.take()
        {
            held.sort_by_key(|(_, p)| std::cmp::Reverse(p.h));
            for (key, p) in held {
                // One that does not fit even so is left out, not emptying the atlas again.
                came |= self.put(gl, images, key, Ok(p), false) > 0;
            }
        }
        (came, self.waiting > 0)
    }

    /// Puts a decoded picture in the atlas, making room or, when there is
    /// none and `empty` allows, having the atlas emptied. Returns its bytes,
    /// 0 when it is not in.
    fn put(&mut self, gl: &glow::Context, images: &mut Images, key: Key, pixels: Result<Padded, String>, empty: bool) -> usize {
        let (entry, bytes) = match pixels {
            Ok(p) => {
                let slot = if Images::slotted(&p) { self.slot() } else { None };
                let image = match slot {
                    Some(i) => {
                        self.slots[i] = Some(key.clone());
                        Some(images.put_in_slot(gl, i, &p))
                    }
                    None => images.put(gl, &p).or_else(|| {
                        self.make_room(images);
                        images.put(gl, &p)
                    }),
                };
                match image {
                    Some(image) => {
                        let mut fade = Spring::new(0.0, 20.0, 0.002);
                        fade.to(1.0);
                        (Entry::Ready(image, fade), p.bytes())
                    }
                    None => {
                        self.full |= empty;
                        (Entry::Failed, 0)
                    }
                }
            }
            Err(e) => {
                eprintln!("solui: {e}");
                (Entry::Failed, 0)
            }
        };
        let screen = self.screen;
        match self.look(&key.0, key.1, key.2) {
            Some(look) => look.entry = entry,
            None => {
                let look = Look { within: key.1, cover: key.2, seen: screen, entry };
                self.entries.entry(key.0).or_default().push(look);
            }
        }
        bytes
    }

    /// Forgets every picture (when the atlas is emptied); those on their
    /// way are dropped as they come.
    pub fn clear(&mut self) {
        for looks in self.entries.values_mut() {
            looks.retain(|l| matches!(l.entry, Entry::Loading));
        }
        self.entries.retain(|_, looks| !looks.is_empty());
        self.slots = Default::default();
        self.full = false;
        self.refill = Some(Vec::new());
    }

    /// The pictures that have arrived, whole from now on, with no fade.
    pub fn settle(&mut self) {
        for look in self.entries.values_mut().flatten() {
            if let Entry::Ready(_, fade) = &mut look.entry {
                fade.settle();
            }
        }
    }

    /// Advances the fades; true while any moves.
    pub fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for look in self.entries.values_mut().flatten() {
            if let Entry::Ready(_, fade) = &mut look.entry {
                fade.step(dt);
                moving |= fade.moving();
            }
        }
        moving
    }
}

/// Shrinks a picture to fit a box, or to cover it, keeping its proportions;
/// a smaller one stays as it is.
fn fit_within(p: Pixels, (w, h): (u32, u32), cover: bool) -> Pixels {
    let (kx, ky) = (w as f32 / p.w as f32, h as f32 / p.h as f32);
    let k = if cover { kx.max(ky) } else { kx.min(ky) };
    if k >= 1.0 {
        return p;
    }
    let (nw, nh) = ((p.w as f32 * k).round().max(1.0) as u32, (p.h as f32 * k).round().max(1.0) as u32);
    p.shrink(nw, nh)
}
