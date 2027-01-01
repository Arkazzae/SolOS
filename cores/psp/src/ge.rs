//! Graphics Engine command lists and a software renderer with VRAM-backed
//! surfaces. Command encodings and packed vertex layouts follow the PSPSDK:
//! <https://github.com/pspdev/pspsdk/blob/master/src/gu/guInternal.h>
//! <https://github.com/pspdev/pspsdk/blob/master/src/gu/pspgu.h>
//! Firmware stack register layout and list-context lifetime are described by
//! <https://github.com/uofw/uofw/blob/master/src/kd/ge/ge.c>.
//!
//! This is functional execution, without cache or GPU cycle timing. Features
//! outside the implemented raster pipeline stop with their command and PC.

#[path = "ge/dxt.rs"]
mod dxt;
#[path = "ge/pool.rs"]
mod pool;
#[path = "ge/raster.rs"]
mod raster;

use crate::memory::{Memory, MemoryError};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};

pub use raster::scene::{Draw, Geometry, Scene, SceneRenderer, Screen};
pub use raster::{framebuffer_rgb565, framebuffer_rgba, set_gpu_sprite_floor};

/// The framebuffer and depth buffer a handed-off draw writes: where its pixels and depths
/// go back to. A GPU renderer draws into a buffer of its own between flushes instead
/// (`Ge::set_renderer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Surface {
    /// The framebuffer's address and its row stride in bytes (32-bit pixels for now).
    pub frame: u32,
    pub stride: usize,
    /// The depth buffer's address and its row stride in bytes (16-bit depths).
    pub depth: u32,
    pub depth_stride: usize,
}

/// A renderer drawing the GE's clear-mode sprites on a GPU (docs/psp.md, the GPU path). It
/// runs on the machine's thread, where its context stays current. Its pictures join the
/// software rasterizer's byte for byte - that one stays the reference, and everything a
/// renderer does not take draws through it (tests/ge.rs, the capture of `run-gl` against
/// `psp-capture.py`).
pub trait Renderer: Send {
    /// A clear-mode sprite: its screen rectangle (left, top, right, bottom - the bottom
    /// and right edges excluded, inside 1024 rows and `stride / 4` columns), the colour
    /// and depth its second vertex brought, and the GE's clear register: its 0x100 bit
    /// writes the red, green and blue, its 0x200 the alpha, its 0x400 the depth. The
    /// renderer keeps what it drew until `take`.
    fn clear(&mut self, surface: Surface, rect: [i32; 4], color: [u8; 4], channels: u32, depth: u16);
    /// A textured sprite: every texel the draw reads is one the device decoded from
    /// memory the way the rows would, told as whole rows of RGBA8, and the column and
    /// row indices say which texel each pixel of `draw.rect` samples - no filtering is
    /// the renderer's to guess. Its colour, the texture combine and the blend's arithmetic
    /// are the GE's, done in integers, and a blend reads back what memory held under the
    /// rectangle as `draw.blend` carries it. The renderer keeps what it drew until `take`.
    fn sprite(&mut self, surface: Surface, draw: &SpriteDraw);
    /// Gives a rectangle of the surface back as rows, left to right and top down: RGBA8
    /// bytes, `width * height * 4` of them, and `width * height` 16-bit depths when
    /// `depth` is Some. The GPU's work is done by return.
    fn take(&mut self, surface: Surface, rect: [i32; 4], pixels: &mut [u8], depth: Option<&mut [u16]>);
}

/// One texture level decoded for the renderer: RGBA8 texels in the GE's own row order
/// (row 0 first), `width * height * 4` bytes. A shared one serves every sprite of a
/// batch that samples the same level, decoded once for all of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextureImage {
    pub rgba: Vec<u8>,
    pub width: u16,
    pub height: u16,
}

/// The source-alpha blend a handed-off sprite does over what memory held under its
/// rectangle: the GE's own integer arithmetic, `(source * alpha + dest * factor) / 255`
/// added and clamped. The factor is one minus the source alpha, or the blend register's
/// fixed colour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpriteBlend {
    pub fixed: bool,
    pub fixed_rgb: [u8; 3],
    /// The rectangle's pixels as memory held them before the draw: RGBA8 rows, like `take`.
    pub dest: Vec<u8>,
}

/// One textured sprite the renderer takes: its screen rectangle (as `clear` reads it),
/// the texel to sample per column and per row of it (`columns.len() == rect.2 - rect.0`,
/// `rows.len() == rect.3 - rect.1`, indices into `texture`), the second vertex's colour
/// the texture combine runs over, the GE's texture-combine register and constant colour,
/// and the blend over memory when there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpriteDraw {
    pub rect: [i32; 4],
    pub columns: Vec<u16>,
    pub rows: Vec<u16>,
    pub texture: std::sync::Arc<TextureImage>,
    pub color: [u8; 4],
    pub combine: u32,
    pub constant: [u8; 4],
    pub blend: Option<SpriteBlend>,
}

/// One handed-off draw, kept until its pixels go back to memory.
#[derive(Clone, Copy)]
enum HandedOff {
    /// A clear: its channels say what writes, and masked ones read their previous back
    /// from memory at the write-back.
    Clear {
        rect: [i32; 4],
        channels: u32,
        depth: bool,
    },
    /// A textured sprite: the renderer's red, green and blue per pixel and the alpha
    /// memory holds, which only stencil operations - none of these draws' states - move.
    Sprite { rect: [i32; 4] },
}

/// The renderer and the draws whose pixels it holds back, shared by every clone of the
/// device.
#[derive(Default)]
struct RendererSlot {
    renderer: Option<Box<dyn Renderer>>,
    /// The surface the draws waiting in `draws` were drawn onto.
    surface: Option<Surface>,
    draws: Vec<HandedOff>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GeError {
    Memory(MemoryError),
    Invalid(&'static str),
    UnknownList(u32),
    Unsupported {
        pc: u32,
        command: u8,
        value: u32,
        feature: &'static str,
    },
}

impl From<MemoryError> for GeError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

impl fmt::Display for GeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "GE: {error}"),
            Self::Invalid(reason) => write!(f, "invalid GE state: {reason}"),
            Self::UnknownList(id) => write!(f, "unknown GE list {id}"),
            Self::Unsupported {
                pc,
                command,
                value,
                feature,
            } => write!(
                f,
                "unsupported GE {feature} at {pc:#010x}, command {command:#04x} value {value:#08x}"
            ),
        }
    }
}

impl std::error::Error for GeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Memory(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum ListStatus {
    Done = 0,
    Queued = 1,
    Drawing = 2,
    Stalled = 3,
    Cancelled = 4,
    Faulted = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeStop {
    Idle,
    BudgetExhausted,
    Stalled { id: u32 },
    Finished { id: u32, signal: u16 },
    Signal { id: u32, signal: u16, behavior: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeRun {
    pub commands: usize,
    pub reason: GeStop,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GeStats {
    pub commands: u64,
    pub draw_calls: u64,
    pub primitives: u64,
    pub pixels: u64,
    /// Triangle batches drawn on the cores' row bands.
    pub banded_draws: u64,
    /// Wall time spent inside `Ge::run`, in nanoseconds.
    pub run_nanos: u64,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct CallFrame {
    pc: u32,
    offset: u32,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct DisplayList {
    pc: u32,
    stall: u32,
    offset: u32,
    status: ListStatus,
    hardware_stack: [CallFrame; 2],
    hardware_depth: usize,
    signal_stack: Vec<[u32; 8]>,
    stack_count: usize,
    stacks: Option<u32>,
    context: Option<u32>,
    finish_callback: bool,
    pending_finish: bool,
    previous: u32,
    paused: bool,
    started: bool,
    bbox_visible: bool,
    sync_finish: bool,
    pause_signal: Option<u16>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Ge {
    #[serde(with = "serde_big_array::BigArray")]
    registers: [u32; 256],
    #[serde(skip, default = "empty_counts")]
    command_counts: [u64; 256],
    world: [f32; 12],
    view: [f32; 12],
    projection: [f32; 16],
    texture_matrix: [f32; 12],
    #[serde(with = "serde_big_array::BigArray")]
    bones: [f32; 96],
    matrix_indices: [usize; 5],
    vertex_address: u32,
    index_address: u32,
    #[serde(with = "serde_big_array::BigArray")]
    clut: [u8; 2048],
    palette_version: u64,
    /// The base CLUT8 level depends only on the loaded bytes and CLUTFORMAT.
    /// Small triangle fans often share it across hundreds of draws.
    #[serde(skip)]
    clut8: std::sync::OnceLock<Box<[Option<[u8; 4]>]>>,
    lists: BTreeMap<u32, DisplayList>,
    queue: VecDeque<u32>,
    next_id: u32,
    current_pc: u32,
    current_word: u32,
    #[serde(skip)]
    stats: GeStats,
    immediate_vertices: Vec<raster::Vertex>,
    immediate_primitive: Option<u32>,
    immediate_flags: u32,
    immediate_count: u64,
    /// The sprite draws' buffers, kept warm from one draw to the next.
    #[serde(skip)]
    sprite_scratch: raster::SpriteScratch,
    /// Cores a large sprite's rows are drawn on.
    #[serde(skip)]
    draw_threads: usize,
    /// The threads behind them, parked between draws.
    #[serde(skip, default = "empty_pool")]
    pool: Arc<pool::Pool>,
    /// The GPU renderer, once attached, and the pixels it holds back (docs/psp.md, the
    /// GPU path). Every clone of the device shares it.
    #[serde(skip)]
    renderer: Arc<Mutex<RendererSlot>>,
    #[serde(skip)]
    scene: Option<Arc<Mutex<raster::scene::Recorder>>>,
    /// With `PSP_GE_STATES` set: for each way of drawing (a state signature), the draw calls, the pixels
    /// and the wall nanoseconds they took.
    #[serde(skip)]
    pub state_stats: BTreeMap<String, (u64, u64, u64)>,
}

impl fmt::Debug for Ge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ge")
            .field("current_list", &self.current_list_id())
            .field("queued_lists", &self.queue.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl Default for Ge {
    fn default() -> Self {
        Self::new()
    }
}

impl Ge {
    /// Draws large sprites on up to this many cores (at least one); by default the machine's, at most four.
    /// The pixels are the same whatever the count.
    pub fn set_draw_threads(&mut self, threads: usize) {
        self.draw_threads = threads.max(1);
        self.pool = Arc::new(pool::Pool::new(self.draw_threads - 1));
    }

    /// The pool the row bands of a large draw run on.
    pub(super) fn pool(&self) -> &pool::Pool {
        &self.pool
    }

    /// Attaches a GPU renderer taking the clear-mode sprite draws, or takes it away. The
    /// pixels the old one held back are forgotten, so it attaches and detaches between
    /// frames, when the machine is not drawing (`run-gl`).
    pub fn set_renderer(&mut self, renderer: Option<Box<dyn Renderer>>) {
        let mut slot = self.renderer.lock().unwrap();
        slot.renderer = renderer;
        slot.surface = None;
        slot.draws.clear();
    }

    /// Whether the GPU renderer can take a draw.
    pub(super) fn renderer_attached(&self) -> bool {
        self.renderer.lock().unwrap().renderer.is_some()
    }

    /// Whether the renderer holds pixels memory has not seen yet.
    pub(super) fn renderer_pending(&self) -> bool {
        !self.renderer.lock().unwrap().draws.is_empty()
    }

    /// Offers the renderer one clear-mode sprite: false leaves the draw to the software
    /// rasterizer (no renderer is attached, or the rows would spill over the surface's
    /// stride, which a renderer's own buffer has no layout for). A new surface first
    /// flushes what the renderer holds back.
    pub(super) fn renderer_offer(
        &self,
        memory: &mut Memory,
        surface: Surface,
        rect: [i32; 4],
        color: [u8; 4],
        channels: u32,
        depth: u16,
    ) -> Result<bool, GeError> {
        if (rect[2] as usize) * 4 > surface.stride
            || channels & 0x400 != 0 && (rect[2] as usize) * 2 > surface.depth_stride
        {
            return Ok(false);
        }
        if self.renderer.lock().unwrap().surface.is_some_and(|held| held != surface) {
            self.renderer_flush(memory)?;
        }
        let mut slot = self.renderer.lock().unwrap();
        let Some(renderer) = slot.renderer.as_mut() else {
            return Ok(false);
        };
        renderer.clear(surface, rect, color, channels, depth);
        slot.surface = Some(surface);
        slot.draws.push(HandedOff::Clear {
            rect,
            channels,
            depth: channels & 0x400 != 0,
        });
        Ok(true)
    }

    /// Offers the renderer one textured sprite, on the same terms as the clear: false
    /// leaves the draw to the software rasterizer, and a new surface flushes first.
    pub(super) fn renderer_offer_sprite(
        &self,
        memory: &mut Memory,
        surface: Surface,
        draw: &SpriteDraw,
    ) -> Result<bool, GeError> {
        if (draw.rect[2] as usize) * 4 > surface.stride {
            return Ok(false);
        }
        if self.renderer.lock().unwrap().surface.is_some_and(|held| held != surface) {
            self.renderer_flush(memory)?;
        }
        let mut slot = self.renderer.lock().unwrap();
        let Some(renderer) = slot.renderer.as_mut() else {
            return Ok(false);
        };
        renderer.sprite(surface, draw);
        slot.surface = Some(surface);
        slot.draws.push(HandedOff::Sprite { rect: draw.rect });
        Ok(true)
    }

    /// The machine's cores, at most four; `PSP_GE_THREADS=N` says otherwise.
    fn default_threads() -> usize {
        if cfg!(target_arch = "wasm32") { return 1; }
        std::env::var("PSP_GE_THREADS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get().min(4)))
    }

    pub fn new() -> Self {
        Self {
            registers: [0; 256],
            command_counts: [0; 256],
            world: [0.0; 12],
            view: [0.0; 12],
            projection: [0.0; 16],
            texture_matrix: [0.0; 12],
            bones: [0.0; 96],
            matrix_indices: [0; 5],
            vertex_address: 0,
            index_address: 0,
            clut: [0; 2048],
            palette_version: 0,
            clut8: Default::default(),
            lists: BTreeMap::new(),
            queue: VecDeque::new(),
            next_id: 0,
            current_pc: 0,
            current_word: 0,
            stats: GeStats::default(),
            immediate_vertices: Vec::new(),
            immediate_primitive: None,
            immediate_flags: 0,
            immediate_count: 0,
            sprite_scratch: raster::SpriteScratch::default(),
            draw_threads: Self::default_threads(),
            pool: Arc::new(pool::Pool::new(Self::default_threads() - 1)),
            renderer: Arc::new(Mutex::new(RendererSlot::default())),
            scene: None,
            state_stats: BTreeMap::new(),
        }
    }

    /// Changes the shared EDRAM mapping and returns its previous width. This
    /// is global hardware state, outside command-list register contexts.
    pub fn set_edram_translation(
        &mut self,
        memory: &mut Memory,
        width: u32,
    ) -> Result<u32, GeError> {
        memory
            .set_edram_translation_width(width)
            .ok_or(GeError::Invalid("invalid EDRAM address-translation width"))
    }

    pub fn enqueue(&mut self, list: u32, stall: u32) -> Result<u32, GeError> {
        Self::aligned(list)?;
        Self::aligned(stall)?;
        if self.queue.len() >= 64 {
            return Err(GeError::Invalid("display list queue is full"));
        }
        // Keep recent completion states for ListSync, without growing forever
        // in games that submit several lists every frame.
        if self.lists.len() >= 256 {
            let old = self.lists.iter().find_map(|(&id, list)| {
                matches!(list.status, ListStatus::Done | ListStatus::Cancelled).then_some(id)
            });
            if let Some(id) = old {
                self.lists.remove(&id);
            }
        }
        while self.lists.contains_key(&self.next_id) {
            self.next_id = self.next_id.wrapping_add(1) & 0x7fff_ffff;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1) & 0x7fff_ffff;
        self.lists.insert(
            id,
            DisplayList {
                pc: list & 0x0fff_ffff,
                stall: stall & 0x0fff_ffff,
                offset: 0,
                status: ListStatus::Queued,
                hardware_stack: [CallFrame::default(); 2],
                hardware_depth: 0,
                signal_stack: Vec::new(),
                // The original GE driver provides a 32-entry internal stack.
                // HLE can configure zero for SDKs that require an explicit one.
                stack_count: 32,
                stacks: None,
                context: None,
                finish_callback: false,
                pending_finish: false,
                previous: 0,
                paused: false,
                started: false,
                bbox_visible: false,
                sync_finish: false,
                pause_signal: None,
            },
        );
        self.queue.push_back(id);
        Ok(id)
    }

    /// Set the optional PSP driver context and SIGNAL CALL stack before a list
    /// starts. Entries in the guest stack occupy eight little-endian words:
    /// EXEC, next PC, OADR, OADR1, OADR2, RADR1, RADR2, and the BASE command.
    /// Memory bounds are also checked before the list starts, including stalls.
    pub fn configure_list(
        &mut self,
        id: u32,
        context: Option<u32>,
        stack_count: u32,
        stacks: Option<u32>,
    ) -> Result<(), GeError> {
        if stack_count >= 256 {
            return Err(GeError::Invalid("SIGNAL stack count must be below 256"));
        }
        if let Some(address) = context {
            Self::aligned(address)?;
        }
        if let Some(address) = stacks {
            Self::aligned(address)?;
        }
        if stack_count != 0 && stacks.is_none() {
            return Err(GeError::Invalid("SIGNAL stack buffer is absent"));
        }
        let list = self.lists.get_mut(&id).ok_or(GeError::UnknownList(id))?;
        if list.started || list.status != ListStatus::Queued {
            return Err(GeError::Invalid("display list has already started"));
        }
        list.context = context;
        list.stack_count = stack_count as usize;
        list.stacks = stacks;
        Ok(())
    }

    /// Hold completion after FINISH while the HLE executes its finish callback.
    pub fn set_finish_callback(&mut self, id: u32, enabled: bool) -> Result<(), GeError> {
        let list = self.lists.get_mut(&id).ok_or(GeError::UnknownList(id))?;
        if list.pending_finish {
            return Err(GeError::Invalid("finish callback is already pending"));
        }
        list.finish_callback = enabled;
        Ok(())
    }

    /// Acknowledge a finish callback, restore its optional context, and allow
    /// the next queued list to start. The callback sees the completed list state.
    pub fn complete_finish(&mut self, id: u32, memory: &Memory) -> Result<(), GeError> {
        let list = self.lists.get(&id).ok_or(GeError::UnknownList(id))?;
        if !list.pending_finish || self.queue.front() != Some(&id) {
            return Err(GeError::Invalid(
                "display list has no pending finish callback",
            ));
        }
        self.restore_list_context(id, memory)?;
        self.lists.get_mut(&id).unwrap().pending_finish = false;
        self.queue.pop_front();
        Ok(())
    }

    /// Return a SIGNAL CALL stack entry. Hardware CALL slots are represented
    /// inside each entry's EXEC/RADR/OADR registers, not separate stack entries.
    pub fn get_stack(&self, index: usize, memory: &Memory) -> Result<Option<[u32; 8]>, GeError> {
        let Some(id) = self.current_list_id() else {
            return Ok(None);
        };
        let list = &self.lists[&id];
        if index >= list.signal_stack.len() {
            return Err(GeError::Invalid("SIGNAL stack index is out of range"));
        }
        Ok(Some(Self::read_stack(list, index, memory)?))
    }

    pub fn stack_depth(&self) -> usize {
        self.current_list_id()
            .map_or(0, |id| self.lists[&id].signal_stack.len())
    }

    pub fn enqueue_head(&mut self, list: u32, stall: u32) -> Result<u32, GeError> {
        let id = self.enqueue(list, stall)?;
        self.queue.pop_back();
        // A currently executing list keeps the hardware until its next END.
        if self
            .queue
            .front()
            .is_some_and(|front| self.lists[front].started)
        {
            self.queue.insert(1, id);
        } else {
            self.queue.push_front(id);
        }
        Ok(id)
    }

    pub fn update_stall(&mut self, id: u32, stall: u32) -> Result<(), GeError> {
        Self::aligned(stall)?;
        let list = self.lists.get_mut(&id).ok_or(GeError::UnknownList(id))?;
        list.stall = stall & 0x0fff_ffff;
        if list.status == ListStatus::Stalled && !list.paused && list.pc != list.stall {
            list.status = ListStatus::Queued;
        }
        Ok(())
    }

    pub fn cancel(&mut self, id: u32) -> Result<(), GeError> {
        let list = self.lists.get_mut(&id).ok_or(GeError::UnknownList(id))?;
        list.status = ListStatus::Cancelled;
        self.queue.retain(|&queued| queued != id);
        Ok(())
    }

    pub fn resume(&mut self, id: u32) -> Result<(), GeError> {
        let list = self.lists.get_mut(&id).ok_or(GeError::UnknownList(id))?;
        if list.paused {
            list.paused = false;
            list.status = ListStatus::Queued;
        }
        Ok(())
    }

    pub fn list_status(&self, id: u32) -> Result<ListStatus, GeError> {
        self.lists
            .get(&id)
            .map(|list| list.status)
            .ok_or(GeError::UnknownList(id))
    }

    pub fn list_pc(&self, id: u32) -> Result<u32, GeError> {
        self.lists
            .get(&id)
            .map(|list| list.pc)
            .ok_or(GeError::UnknownList(id))
    }

    pub fn command(&self, command: u8) -> u32 {
        self.registers[command as usize]
    }

    /// The CPU-visible sceGeGetCmd ABI includes the opcode byte. Matrix DATA
    /// arguments read as zero, while NUMBER exposes only its hardware index.
    pub fn get_command(&self, command: u32) -> Result<u32, GeError> {
        let Some(&value) = self.registers.get(command as usize) else {
            return Err(GeError::Invalid("command index is out of range"));
        };
        let argument = match command {
            0x2b | 0x3b | 0x3d | 0x3f | 0x41 => 0,
            0x2a => value & 127,
            0x3a | 0x3c | 0x3e | 0x40 => value & 15,
            _ => value,
        };
        Ok(command << 24 | argument)
    }

    pub fn stats(&self) -> GeStats {
        self.stats
    }

    pub fn command_counts(&self) -> &[u64; 256] {
        &self.command_counts
    }

    pub fn busy(&self) -> bool {
        !self.queue.is_empty()
    }

    pub fn is_idle(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn current_list_id(&self) -> Option<u32> {
        self.queue.front().copied()
    }

    /// Matrix numbering matches sceGeGetMtx: bones 0..7, world 8, view 9,
    /// projection 10, texture generation 11.
    pub fn matrix(&self, kind: u32) -> Result<&[f32], GeError> {
        match kind {
            0..=7 => Ok(&self.bones[kind as usize * 12..kind as usize * 12 + 12]),
            8 => Ok(&self.world),
            9 => Ok(&self.view),
            10 => Ok(&self.projection),
            11 => Ok(&self.texture_matrix),
            _ => Err(GeError::Invalid("invalid matrix number")),
        }
    }

    /// Opaque 512-word HLE context. It saves drawing registers, matrices and
    /// address cursors, without replacing queued lists or the CLUT cache.
    pub fn save_context(&self) -> [u32; 512] {
        let mut context = [0; 512];
        context[..256].copy_from_slice(&self.registers);
        let mut cursor = 256;
        for matrix in [
            &self.world[..],
            &self.view,
            &self.projection,
            &self.texture_matrix,
            &self.bones,
        ] {
            for &value in matrix {
                context[cursor] = value.to_bits();
                cursor += 1;
            }
        }
        for &index in &self.matrix_indices {
            context[cursor] = index as u32;
            cursor += 1;
        }
        context[409] = self.vertex_address;
        context[410] = self.index_address;
        if let Some(id) = self.current_list_id() {
            context[411] = self.lists[&id].offset;
        }
        context
    }

    pub fn restore_context(&mut self, context: &[u32; 512]) {
        self.clut8.take();
        for (register, &value) in self.registers.iter_mut().zip(&context[..256]) {
            *register = value & 0x00ff_ffff;
        }
        let mut cursor = 256;
        for matrix in [
            &mut self.world[..],
            &mut self.view,
            &mut self.projection,
            &mut self.texture_matrix,
            &mut self.bones,
        ] {
            for value in matrix {
                *value = f32::from_bits(context[cursor]);
                cursor += 1;
            }
        }
        for index in &mut self.matrix_indices {
            *index = context[cursor] as usize & 0x00ff_ffff;
            cursor += 1;
        }
        self.vertex_address = context[409] & 0x0fff_ffff;
        self.index_address = context[410] & 0x0fff_ffff;
        if let Some(id) = self.current_list_id() {
            self.lists.get_mut(&id).unwrap().offset = context[411];
        }
    }

    pub fn run(&mut self, memory: &mut Memory, budget: usize) -> Result<GeRun, GeError> {
        // Nothing queued is the first thing `run_commands` finds: say so without reading the clock
        // twice (a system call on some builds), which `run` does for every 256 instructions.
        if budget > 0 && self.queue.is_empty() {
            // Pixels an earlier list handed off go back before the machine reads the
            // framebuffer again.
            self.renderer_flush(memory)?;
            return Ok(GeRun {
                commands: 0,
                reason: GeStop::Idle,
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        let result = self.run_commands(memory, budget);
        #[cfg(not(target_arch = "wasm32"))]
        { self.stats.run_nanos += started.elapsed().as_nanos() as u64; }
        // The machine reads the framebuffer once the GE stops (the display, a copy, the
        // CPU): what the GPU renderer held back goes back to memory before `run` returns.
        match (result, self.renderer_flush(memory)) {
            (result, Ok(())) => result,
            (Ok(_), Err(error)) => Err(error),
            (Err(fault), Err(_)) => Err(fault),
        }
    }

    fn run_commands(&mut self, memory: &mut Memory, budget: usize) -> Result<GeRun, GeError> {
        if budget == 0 {
            return Ok(GeRun {
                commands: 0,
                reason: GeStop::BudgetExhausted,
            });
        }
        let Some(&id) = self.queue.front() else {
            return Ok(GeRun {
                commands: 0,
                reason: GeStop::Idle,
            });
        };
        let list = &self.lists[&id];
        if list.status == ListStatus::Faulted {
            return Err(GeError::Invalid("head display list has faulted"));
        }
        if list.pending_finish {
            return Ok(GeRun {
                commands: 0,
                reason: GeStop::Stalled { id },
            });
        }
        if !list.started
            && let Err(error) = self.start_list(id, memory)
        {
            self.lists.get_mut(&id).unwrap().status = ListStatus::Faulted;
            return Err(error);
        }
        // The queue head cannot change until the GE yields. Borrow its state once
        // per slice instead of looking it up in the history of completed lists
        // several times per command. Context save/restore needs the complete map.
        let mut lists = std::mem::take(&mut self.lists);
        let list = lists.get_mut(&id).unwrap();
        let result = self.run_list(id, list, memory, budget);
        let restore = matches!(
            result,
            Ok(GeRun {
                reason: GeStop::Finished { .. },
                ..
            })
        ) && !list.finish_callback;
        if result.is_err() {
            list.status = ListStatus::Faulted;
        }
        self.lists = lists;
        if restore {
            if let Err(error) = self.restore_list_context(id, memory) {
                self.lists.get_mut(&id).unwrap().status = ListStatus::Faulted;
                return Err(error);
            }
            self.queue.pop_front();
        }
        result
    }

    fn run_list(
        &mut self,
        id: u32,
        list: &mut DisplayList,
        memory: &mut Memory,
        budget: usize,
    ) -> Result<GeRun, GeError> {
        // One lock per slice. The display can only consume a scene after
        // run() returns. A single list can contain thousands of tiny strips.
        let scene = self.scene.clone();
        let mut recorder = scene.as_ref().map(|slot| slot.lock().unwrap());
        let mut commands = 0;
        while commands < budget {
            if list.paused || (list.stall != 0 && list.pc == list.stall) {
                list.status = ListStatus::Stalled;
                return Ok(GeRun {
                    commands,
                    reason: GeStop::Stalled { id },
                });
            }
            self.current_pc = list.pc;
            let word = memory.read_u32(list.pc)?;
            self.current_word = word;
            list.status = ListStatus::Drawing;
            let action = self.execute(id, list, word, memory, recorder.as_deref_mut())?;
            list.previous = word;
            commands += 1;
            self.stats.commands += 1;
            self.command_counts[(word >> 24) as usize] += 1;
            if let Some(reason) = action {
                return Ok(GeRun { commands, reason });
            }
        }
        Ok(GeRun {
            commands,
            reason: GeStop::BudgetExhausted,
        })
    }

    fn aligned(address: u32) -> Result<(), GeError> {
        if address & 3 != 0 {
            return Err(GeError::Invalid(
                "list or stall address is not word aligned",
            ));
        }
        Ok(())
    }

    fn start_list(&mut self, id: u32, memory: &mut Memory) -> Result<(), GeError> {
        let list = &self.lists[&id];
        // Validate every optional output before writing the saved context.
        if let Some(address) = list.context {
            memory.check_range(address, 512 * 4)?;
        }
        if let Some(address) = list.stacks {
            memory.check_range(address, list.stack_count * 32)?;
        }
        if let Some(address) = list.context {
            let bytes: Vec<u8> = self
                .save_context()
                .iter()
                .flat_map(|word| word.to_le_bytes())
                .collect();
            memory.load(address, &bytes)?;
        }
        self.lists.get_mut(&id).unwrap().started = true;
        Ok(())
    }

    fn restore_list_context(&mut self, id: u32, memory: &Memory) -> Result<(), GeError> {
        if let Some(address) = self.lists[&id].context {
            let bytes = memory.read_copy(address, 512 * 4)?;
            let context = std::array::from_fn(|index| {
                u32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap())
            });
            self.restore_context(&context);
        }
        Ok(())
    }

    fn read_stack(list: &DisplayList, index: usize, memory: &Memory) -> Result<[u32; 8], GeError> {
        if let Some(address) = list.stacks {
            let bytes = memory.read_copy(address + index as u32 * 32, 32)?;
            Ok(std::array::from_fn(|index| {
                u32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap())
            }))
        } else {
            Ok(list.signal_stack[index])
        }
    }

    fn unsupported(&self, feature: &'static str) -> GeError {
        GeError::Unsupported {
            pc: self.current_pc,
            command: (self.current_word >> 24) as u8,
            value: self.current_word & 0x00ff_ffff,
            feature,
        }
    }

    fn relative(&self, list: &DisplayList, value: u32) -> u32 {
        (((self.registers[0x10] & 0x000f_0000) << 8) | value).wrapping_add(list.offset)
            & 0x0fff_ffff
    }

    fn execute(
        &mut self,
        id: u32,
        list: &mut DisplayList,
        word: u32,
        memory: &mut Memory,
        recorder: Option<&mut raster::scene::Recorder>,
    ) -> Result<Option<GeStop>, GeError> {
        let command = (word >> 24) as usize;
        let value = word & 0x00ff_ffff;
        let pc = self.current_pc;
        let mut next = pc.wrapping_add(4);
        if command == 0xc5 && self.registers[command] != value {
            self.clut8.take();
        }
        self.registers[command] = value;
        match command {
            0x00 | 0x0f | 0x10 | 0x12 | 0xff => {}
            0x01 => self.vertex_address = self.relative(list, value),
            0x02 => self.index_address = self.relative(list, value),
            0x04 => self.draw_primitive(memory, value, recorder)?,
            0x05 | 0x06 => self.draw_patch(memory, command == 0x06, value)?,
            0x07 => {
                let visible = self.bounding_box(memory, value)?;
                list.bbox_visible = visible;
            }
            0x08 => next = self.relative(list, value & !3),
            0x09 => {
                if !list.bbox_visible {
                    next = self.relative(list, value & !3);
                }
            }
            0x0a => {
                let target = self.relative(list, value & !3);
                // Allegrex's GE has two hardware CALL return slots. An extra
                // CALL does not overwrite the earlier return addresses.
                if list.hardware_depth < 2 {
                    list.hardware_stack[list.hardware_depth] = CallFrame {
                        pc: next,
                        offset: list.offset,
                    };
                    list.hardware_depth += 1;
                    next = target;
                }
            }
            0x0b => {
                if list.hardware_depth != 0 {
                    list.hardware_depth -= 1;
                    let frame = list.hardware_stack[list.hardware_depth];
                    next = frame.pc;
                    list.offset = frame.offset;
                }
            }
            0x0c => {
                let previous = memory.read_u32(pc.wrapping_sub(4)).unwrap_or(list.previous);
                if previous >> 24 == 0x0e {
                    let behavior = (previous >> 16) as u8;
                    let signal = previous as u16;
                    match behavior {
                        0 => {}
                        1 | 2 => {
                            list.pc = next;
                            list.paused = behavior == 1;
                            if list.paused {
                                list.status = ListStatus::Stalled;
                            }
                            return Ok(Some(GeStop::Signal {
                                id,
                                signal,
                                behavior,
                            }));
                        }
                        3 => list.pause_signal = Some(signal),
                        8 => list.sync_finish = true,
                        0x10 | 0x11 | 0x13..=0x16 => {
                            let address = (u32::from(signal) << 16) | (value & 0xffff);
                            let target = match behavior {
                                0x13 | 0x14 => pc.wrapping_sub(4).wrapping_add(address),
                                0x15 | 0x16 => self.relative(list, address),
                                _ => address,
                            } & 0x0fff_fffc;
                            if matches!(behavior, 0x11 | 0x14 | 0x16) {
                                if list.signal_stack.len() >= list.stack_count {
                                    return Err(GeError::Invalid("signal CALL stack overflow"));
                                }
                                // A firmware SIGNAL CALL snapshots the actual
                                // two-slot hardware stack, then clears depth.
                                // EXEC is stopped at END (running bit is zero).
                                let entry = [
                                    if list.bbox_visible { 0 } else { 2 }
                                        | if list.hardware_depth >= 1 { 0x100 } else { 0 }
                                        | if list.hardware_depth >= 2 { 0x200 } else { 0 },
                                    next,
                                    list.offset,
                                    list.hardware_stack[0].offset,
                                    list.hardware_stack[1].offset,
                                    list.hardware_stack[0].pc,
                                    list.hardware_stack[1].pc,
                                    0x1000_0000 | self.registers[0x10],
                                ];
                                if let Some(address) = list.stacks {
                                    let address = address + list.signal_stack.len() as u32 * 32;
                                    let bytes: Vec<u8> =
                                        entry.iter().flat_map(|word| word.to_le_bytes()).collect();
                                    memory.load(address, &bytes)?;
                                }
                                list.signal_stack.push(entry);
                                list.hardware_depth = 0;
                            }
                            next = target;
                        }
                        0x12 => {
                            let Some(index) = list.signal_stack.len().checked_sub(1) else {
                                return Err(GeError::Invalid("signal RET stack underflow"));
                            };
                            let entry = Self::read_stack(list, index, memory)?;
                            list.signal_stack.pop();
                            next = entry[1] & 0x0fff_fffc;
                            list.offset = entry[2];
                            list.hardware_stack = [
                                CallFrame {
                                    pc: entry[5] & 0x0fff_fffc,
                                    offset: entry[3],
                                },
                                CallFrame {
                                    pc: entry[6] & 0x0fff_fffc,
                                    offset: entry[4],
                                },
                            ];
                            list.hardware_depth = if entry[0] & 0x200 != 0 {
                                2
                            } else {
                                usize::from(entry[0] & 0x100 != 0)
                            };
                            list.bbox_visible = entry[0] & 2 == 0;
                            self.registers[0x10] = entry[7] & 0x00ff_ffff;
                        }
                        _ => return Err(self.unsupported("SIGNAL control behavior")),
                    }
                } else if previous >> 24 == 0x0f {
                    if list.sync_finish {
                        list.sync_finish = false;
                    } else if let Some(signal) = list.pause_signal.take() {
                        list.pc = next;
                        list.paused = true;
                        list.status = ListStatus::Stalled;
                        return Ok(Some(GeStop::Signal {
                            id,
                            signal,
                            behavior: 3,
                        }));
                    } else {
                        list.pc = next;
                        list.status = ListStatus::Done;
                        list.pending_finish = list.finish_callback;
                        return Ok(Some(GeStop::Finished {
                            id,
                            signal: previous as u16,
                        }));
                    }
                }
            }
            0x0e => {}
            0x13 => list.offset = value << 8,
            0x14 => list.offset = pc,
            0x2a | 0x3a | 0x3c | 0x3e | 0x40 => {
                let bank = match command {
                    0x2a => 0,
                    0x3a => 1,
                    0x3c => 2,
                    0x3e => 3,
                    _ => 4,
                };
                self.matrix_indices[bank] = value as usize & if bank == 0 { 127 } else { 15 };
                self.registers[command] = self.matrix_indices[bank] as u32;
            }
            0x2b | 0x3b | 0x3d | 0x3f | 0x41 => {
                let bank = match command {
                    0x2b => 0,
                    0x3b => 1,
                    0x3d => 2,
                    0x3f => 3,
                    _ => 4,
                };
                let matrix: &mut [f32] = match bank {
                    0 => &mut self.bones,
                    1 => &mut self.world,
                    2 => &mut self.view,
                    3 => &mut self.projection,
                    _ => &mut self.texture_matrix,
                };
                let index = self.matrix_indices[bank];
                if index < matrix.len() {
                    matrix[index] = f32::from_bits(value << 8);
                }
                self.matrix_indices[bank] = if bank == 3 {
                    (index + 1).min(16)
                } else {
                    (index + 1) & 0x00ff_ffff
                };
                let number_command = [0x2a, 0x3a, 0x3c, 0x3e, 0x40][bank];
                self.registers[number_command] = self.matrix_indices[bank] as u32;
                self.registers[command] = 0;
            }
            0xc4 => {
                let address = (self.registers[0xb0] & 0x00ff_fff0)
                    | ((self.registers[0xb1] & 0x000f_0000) << 8);
                let size = (value as usize & 63) * 32;
                if size != 0 {
                    memory.read_into(address, &mut self.clut[..size])?;
                    self.clut8.take();
                    self.palette_version = self.palette_version.wrapping_add(1);
                }
            }
            0xea => self.transfer(memory, value)?,
            0xf0..=0xf6 | 0xf8..=0xf9 => {}
            0xf7 => self.immediate_vertex(memory, value)?,
            // Keep all render state even if a feature is currently disabled.
            // Draw validation is where enabled unsupported features stop.
            0x15..=0xe9 | 0xeb..=0xee => {}
            _ => return Err(self.unsupported("command")),
        }
        list.pc = next;
        Ok(None)
    }
}

fn empty_counts() -> [u64; 256] {
    [0; 256]
}

fn empty_pool() -> Arc<pool::Pool> {
    Arc::new(pool::Pool::new(0))
}

impl Ge {
    // At a host frame boundary the GE has already returned its draws to memory.
    pub(crate) fn restore_host(&mut self, live: &mut Ge) {
        self.draw_threads = live.draw_threads;
        self.pool = live.pool.clone();
        self.renderer = live.renderer.clone();
        self.scene = live.scene.take();
    }
}
