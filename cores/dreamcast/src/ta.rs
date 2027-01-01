//! The tile accelerator's front end: the stream of 32-byte commands a program sends to 0x10000000 (with the
//! store queues, or through Holly's channel 2 DMA), cut into packets and sorted into the five display lists.
//!
//! A packet is 32 bytes, or 64 for the larger polygon headers and vertices. A polygon header (parameter type 4)
//! names the list it belongs to and what its vertices look like; the vertices that follow end a strip with
//! their end-of-strip bit, and the list ends with an end-of-list packet, which the hardware answers with an
//! interrupt. The words of every packet are kept, in order, per list, for the renderer.

/// ISTNRM bits for the end of each list, in list order: opaque, opaque modifier volume, translucent,
/// translucent modifier volume, punch-through.
pub const LIST_DONE: [u32; 5] = [1 << 7, 1 << 8, 1 << 9, 1 << 10, 1 << 21];

/// The kind of a TA packet, from its parameter control word's bits 31-29.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Param {
    EndOfList,
    UserTileClip,
    ObjectListSet,
    PolygonHeader,
    SpriteHeader,
    Vertex,
    Reserved,
}

impl Param {
    pub fn of(pcw: u32) -> Param {
        match pcw >> 29 {
            0 => Param::EndOfList,
            1 => Param::UserTileClip,
            2 => Param::ObjectListSet,
            4 => Param::PolygonHeader,
            5 => Param::SpriteHeader,
            7 => Param::Vertex,
            _ => Param::Reserved,
        }
    }
}

/// What a polygon header says about the polygons after it: the parameter control word, the ISP/TSP, TSP and
/// texture control words, and the face colours the intensity formats scale.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Header {
    pub pcw: u32,
    pub isp: u32,
    pub tsp: u32,
    pub tcw: u32,
    /// Alpha, red, green, blue, 0 to 1.
    pub face: [f32; 4],
    pub face_offset: [f32; 4],
    /// A sprite's colours, packed ARGB.
    pub sprite_base: u32,
    pub sprite_offset: u32,
    /// The user clip in force: mode (0 off, 2 inside, 3 outside) and the rectangle in tiles.
    pub clip_mode: u8,
    pub clip: [u32; 4],
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vertex {
    pub x: f32,
    pub y: f32,
    /// 1/w, larger for what is nearer.
    pub z: f32,
    pub u: f32,
    pub v: f32,
    pub base: [f32; 4],
    pub offset: [f32; 4],
}

/// A strip of triangles, or a sprite (a quad from three vertices and a fourth worked out), with its header.
#[derive(Clone, Debug, Default)]
pub struct Strip {
    pub header: Header,
    pub vertices: Vec<Vertex>,
    pub sprite: bool,
}

/// A modifier volume: the triangles that follow one modifier-volume header, which is a shadow's shape. The header
/// says whether this is the last of the volume (a volume may take several headers) and how it combines with the
/// ones before it.
#[derive(Clone, Debug, Default)]
pub struct Volume {
    /// The header's ISP word: bits 31-29 are the volume instruction (0 normal, 1 inside last, 2 outside last).
    pub isp: u32,
    pub last: bool,
    /// Three corners each, as x, y and 1/w.
    pub triangles: Vec<[[f32; 3]; 3]>,
}

fn float(word: u32) -> f32 {
    f32::from_bits(word)
}

fn argb(word: u32) -> [f32; 4] {
    [(word >> 24) as f32 / 255.0, (word >> 16 & 255) as f32 / 255.0, (word >> 8 & 255) as f32 / 255.0, (word & 255) as f32 / 255.0]
}

/// The two halves of a packed 16-bit UV word: the high 16 bits of two floats.
fn uv16(word: u32) -> (f32, f32) {
    (f32::from_bits(word & 0xFFFF_0000), f32::from_bits(word << 16))
}

/// How many words (8 or 16) a polygon header of this control word takes, and how many each of its vertices;
/// None for a combination the hardware does not define.
pub fn polygon_sizes(pcw: u32) -> Option<(usize, usize)> {
    let (volume, col, texture, offset) = (pcw >> 6 & 1, pcw >> 4 & 3, pcw >> 3 & 1, pcw >> 2 & 1);
    let header = if volume == 0 {
        if col == 2 && texture == 1 && offset == 1 { 16 } else { 8 }
    } else {
        match col {
            0 | 3 => 8,
            2 => 16,
            _ => return None,
        }
    };
    // Vertices: floating-colour textured ones, and every textured one with two volumes, are 64 bytes.
    let vertex = match (volume, texture, col) {
        (0, 1, 1) => 16,
        (1, 1, _) => 16,
        (1, 0, 1) => return None,
        _ => 8,
    };
    Some((header, vertex))
}

#[derive(Clone, Debug, Default)]
pub struct Ta {
    pending: Vec<u32>,
    /// The list being filled: 0-4.
    list: Option<usize>,
    /// Words per vertex packet for the header last seen.
    vertex_words: usize,
    /// The words of every packet received since the lists were initialised, by list.
    pub lists: [Vec<u32>; 5],
    /// The same, as strips of vertices, by list.
    pub strips: [Vec<Strip>; 5],
    /// The modifier volumes of the opaque (0) and translucent (1) modifier lists.
    pub volumes: [Vec<Volume>; 2],
    current: Option<Strip>,
    header: Header,
    clip_mode: u8,
    clip: [u32; 4],
    pub packets: u64,
    /// Packets the TA could not make sense of.
    pub bad: u64,
}

impl Ta {
    /// TA_LIST_INIT: forget the lists and begin a new frame.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.list = None;
        self.vertex_words = 8;
        for l in &mut self.lists {
            l.clear();
        }
        for l in &mut self.strips {
            l.clear();
        }
        for l in &mut self.volumes {
            l.clear();
        }
        self.current = None;
        self.clip_mode = 0;
        self.clip = [0, 0, 39, 14];
    }

    /// Takes one word of the command stream. Returns the ISTNRM bits it raises: the end of a list.
    pub fn write(&mut self, word: u32) -> u32 {
        self.pending.push(word);
        let mut raised = 0;
        while let Some(len) = self.packet_len() {
            if self.pending.len() < len {
                break;
            }
            let packet: Vec<u32> = self.pending.drain(..len).collect();
            raised |= self.packet(&packet);
        }
        raised
    }

    fn finish_strip(&mut self) {
        if let (Some(strip), Some(list)) = (self.current.take(), self.list)
            && !strip.vertices.is_empty()
        {
            self.strips[list].push(strip);
        }
    }

    fn decode_header(&mut self, w: &[u32], sprite: bool) -> Header {
        let pcw = w[0];
        let mut h = Header { pcw, isp: w[1], tsp: w[2], tcw: w[3], face: self.header.face, ..Header::default() };
        h.clip_mode = if pcw >> 16 & 3 >= 2 { (pcw >> 16 & 3) as u8 } else { 0 };
        h.clip = self.clip;
        if sprite {
            h.sprite_base = w[4];
            h.sprite_offset = w[5];
        } else {
            // Intensity colours scale the face colour in the header (mode 2 keeps the previous one). A 32-byte
            // header holds it in words 4-7; a 64-byte one (offset colour, or two volumes) after its 32 bytes,
            // in words 8-11, with the offset colour in 12-15.
            if pcw >> 4 & 3 == 2 {
                let at = if w.len() >= 16 { 8 } else { 4 };
                h.face = [float(w[at]), float(w[at + 1]), float(w[at + 2]), float(w[at + 3])];
                if w.len() >= 16 && pcw >> 2 & 1 == 1 {
                    h.face_offset = [float(w[12]), float(w[13]), float(w[14]), float(w[15])];
                }
            }
        }
        h
    }

    fn packet_len(&self) -> Option<usize> {
        let pcw = *self.pending.first()?;
        Some(match Param::of(pcw) {
            Param::PolygonHeader => match self.list {
                // A modifier volume's header is 32 bytes.
                _ if matches!(pcw >> 24 & 7, 1 | 3) => 8,
                _ => polygon_sizes(pcw).map_or(8, |s| s.0),
            },
            Param::Vertex => self.vertex_words,
            _ => 8,
        })
    }

    fn packet(&mut self, words: &[u32]) -> u32 {
        let pcw = words[0];
        self.packets += 1;
        match Param::of(pcw) {
            Param::EndOfList => {
                let done = self.list.take().map_or(0, |l| LIST_DONE[l]);
                // The list type the packet names tells which list ends even when no header opened one.
                let named = (pcw >> 24 & 7) as usize;
                if done == 0 && named < 5 { LIST_DONE[named] } else { done }
            }
            Param::PolygonHeader | Param::SpriteHeader => {
                let kind = (pcw >> 24 & 7) as usize;
                if kind > 4 {
                    self.bad += 1;
                    return 0;
                }
                self.finish_strip();
                self.list = Some(kind);
                let sprite = Param::of(pcw) == Param::SpriteHeader;
                self.vertex_words = match Param::of(pcw) {
                    Param::SpriteHeader => 16,
                    _ if matches!(kind, 1 | 3) => 16,
                    _ => polygon_sizes(pcw).map_or(8, |s| s.1),
                };
                self.lists[kind].extend_from_slice(words);
                if matches!(kind, 1 | 3) {
                    self.volumes[kind / 2].push(Volume { isp: words[1], last: pcw >> 6 & 1 == 1, triangles: Vec::new() });
                }
                self.header = self.decode_header(words, sprite);
                self.current = Some(Strip { header: self.header.clone(), vertices: Vec::new(), sprite });
                0
            }
            Param::Vertex => {
                if let Some(l) = self.list {
                    self.lists[l].extend_from_slice(words);
                    if matches!(l, 1 | 3) {
                        // A modifier volume's triangle: nine floats after the control word, in 64 bytes.
                        if let (Some(volume), true) = (self.volumes[l / 2].last_mut(), words.len() >= 10) {
                            let f = |i: usize| float(words[i]);
                            volume.triangles.push([[f(1), f(2), f(3)], [f(4), f(5), f(6)], [f(7), f(8), f(9)]]);
                        }
                        return 0;
                    }
                    if let Some(strip) = &mut self.current {
                        let vertex = if strip.sprite { None } else { Some(decode_vertex(&strip.header, words)) };
                        match vertex {
                            Some(v) => strip.vertices.push(v),
                            None => {
                                strip.vertices = decode_sprite(&strip.header, words);
                            }
                        }
                    }
                    // A strip ends at its end-of-strip vertex; a sprite is one vertex packet.
                    if pcw & (1 << 28) != 0 || self.current.as_ref().is_some_and(|s| s.sprite) {
                        self.finish_strip();
                        // More vertices without a new header start another strip with the same state.
                        self.current = Some(Strip { header: self.header.clone(), vertices: Vec::new(), sprite: self.header.pcw >> 29 == 5 });
                    }
                } else {
                    self.bad += 1;
                }
                0
            }
            Param::Reserved => {
                self.bad += 1;
                0
            }
            Param::UserTileClip => {
                self.clip = [words[3] & 63, words[4] & 31, words[5] & 63, words[6] & 31];
                0
            }
            Param::ObjectListSet => 0,
        }
    }
}

/// Decodes a vertex packet by the format the header names.
fn decode_vertex(h: &Header, w: &[u32]) -> Vertex {
    let (volume, col, texture, uv16_on) = (h.pcw >> 6 & 1, h.pcw >> 4 & 3, h.pcw >> 3 & 1, h.pcw & 1);
    let mut v = Vertex { x: float(w[1]), y: float(w[2]), z: float(w[3]), ..Vertex::default() };
    if texture == 1 {
        if uv16_on == 1 {
            (v.u, v.v) = uv16(w[4]);
        } else {
            v.u = float(w[4]);
            v.v = float(w[5]);
        }
    }
    let intensity = |i: f32, o: f32, face: [f32; 4], off: [f32; 4]| {
        ([face[0], face[1] * i, face[2] * i, face[3] * i], [off[0], off[1] * o, off[2] * o, off[3] * o])
    };
    match (col, texture) {
        (0, 1) => {
            v.base = argb(w[6]);
            v.offset = argb(w[7]);
        }
        (0, 0) => {
            v.base = argb(if volume == 1 { w[4] } else { w[6] });
        }
        (1, 1) => {
            v.base = [float(w[8]), float(w[9]), float(w[10]), float(w[11])];
            v.offset = [float(w[12]), float(w[13]), float(w[14]), float(w[15])];
        }
        (1, 0) => {
            v.base = [float(w[4]), float(w[5]), float(w[6]), float(w[7])];
        }
        (_, 1) => {
            (v.base, v.offset) = intensity(float(w[6]), float(w[7]), h.face, h.face_offset);
        }
        (_, _) => {
            let i = if volume == 1 { float(w[4]) } else { float(w[6]) };
            (v.base, v.offset) = intensity(i, 0.0, h.face, h.face_offset);
        }
    }
    v
}

/// A sprite: three corners and a fourth worked out, with their texture coordinates, as four vertices in strip order.
fn decode_sprite(h: &Header, w: &[u32]) -> Vec<Vertex> {
    let (ax, ay, az) = (float(w[1]), float(w[2]), float(w[3]));
    let (bx, by, bz) = (float(w[4]), float(w[5]), float(w[6]));
    let (cx, cy, cz) = (float(w[7]), float(w[8]), float(w[9]));
    // D completes the parallelogram.
    let (dx, dy) = (float(w[10]), float(w[11]));
    let dz = az + cz - bz;
    let textured = h.pcw >> 3 & 1 == 1;
    let (au, av) = if textured { uv16(w[13]) } else { (0.0, 0.0) };
    let (bu, bv) = if textured { uv16(w[14]) } else { (0.0, 0.0) };
    let (cu, cv) = if textured { uv16(w[15]) } else { (0.0, 0.0) };
    let (du, dv) = (au + cu - bu, av + cv - bv);
    let base = argb(h.sprite_base);
    let offset = argb(h.sprite_offset);
    let mk = |x, y, z, u, v| Vertex { x, y, z, u, v, base, offset };
    // The strip A, B, D, C draws the quad as two triangles.
    vec![mk(ax, ay, az, au, av), mk(bx, by, bz, bu, bv), mk(dx, dy, dz, du, dv), mk(cx, cy, cz, cu, cv)]
}

savestate::state!(Header {
    pcw, isp, tsp, tcw, face, face_offset, sprite_base, sprite_offset, clip_mode, clip,
});

savestate::state!(Vertex { x, y, z, u, v, base, offset });

impl savestate::State for Strip {
    fn save(&self, out: &mut Vec<u8>) {
        self.header.save(out);
        crate::state::save_list(&self.vertices, out);
        self.sprite.save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        self.header.load(input)?;
        crate::state::load_list(&mut self.vertices, input)?;
        self.sprite.load(input)?;
        Ok(())
    }
}

impl savestate::State for Volume {
    fn save(&self, out: &mut Vec<u8>) {
        self.isp.save(out);
        self.last.save(out);
        crate::state::save_list(&self.triangles, out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        self.isp.load(input)?;
        self.last.load(input)?;
        crate::state::load_list(&mut self.triangles, input)?;
        Ok(())
    }
}

impl savestate::State for Ta {
    fn save(&self, out: &mut Vec<u8>) {
        crate::state::save_list(&self.pending, out);
        self.list.save(out);
        self.vertex_words.save(out);
        for list in &self.lists { crate::state::save_list(list, out); }
        for list in &self.strips { crate::state::save_list(list, out); }
        for list in &self.volumes { crate::state::save_list(list, out); }
        self.current.save(out);
        self.header.save(out);
        self.clip_mode.save(out);
        self.clip.save(out);
        self.packets.save(out);
        self.bad.save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        crate::state::load_list(&mut self.pending, input)?;
        self.list.load(input)?;
        self.vertex_words.load(input)?;
        for list in &mut self.lists { crate::state::load_list(list, input)?; }
        for list in &mut self.strips { crate::state::load_list(list, input)?; }
        for list in &mut self.volumes { crate::state::load_list(list, input)?; }
        self.current.load(input)?;
        self.header.load(input)?;
        self.clip_mode.load(input)?;
        self.clip.load(input)?;
        self.packets.load(input)?;
        self.bad.load(input)?;
        if self.pending.len() >= 16 || self.list.is_some_and(|l| l >= 5)
            || !(matches!(self.vertex_words, 8 | 16) || (self.vertex_words == 0 && self.list.is_none()))
        {
            return Err(savestate::BadState);
        }
        Ok(())
    }
}
