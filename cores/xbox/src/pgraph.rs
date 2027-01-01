//! PGRAPH: the objects a channel binds and the methods it sends them.
//!
//! Kelvin (NV097, the 3D class) keeps every state method in its context, as
//! the hardware latches them for the next draw, with the transform program
//! and constant memories loaded through their auto-incrementing pointers; it
//! clears pitched surfaces into the shared physical RAM and releases
//! semaphores. Draws (begin/end, arrays, inline vertices) stop the run. The
//! 2D classes keep their state the same way and run their copy operations:
//! NV039 memory-to-memory format and NV09F image blit (SRCCOPY) through
//! NV062 surfaces. Clear effects count touched pixels only.
//! Nonzero surface-clip origins are explicitly unsupported until their clear
//! behavior is validated; clear-rectangle ends are inclusive 12-bit values.
//!
//! Register/format references: XboxDev/nxdk `lib/pbkit/nv_regs.h` and
//! `pbkit_draw.c`; xemu `hw/xbox/nv2a/pgraph/pgraph.c`, `gl/draw.c` and
//! `nv2a_regs.h`. This is an independent implementation of those layouts.

use crate::memory::{Memory, MemoryError};
use crate::nv2a::{self, Method, PRAMIN_BASE, PRAMIN_SIZE};
use crate::vertex::{self, Format};
use crate::xvs::{self, Vec4};
use std::collections::BTreeMap;

mod attribute;
mod combiner;
mod draw;
mod swizzle;
mod texture;

use draw::blit;
pub use blit::{Blit, Renderer, RendererStats};

pub mod method {
    pub const SET_OBJECT: u16 = 0x0000;
    pub const NO_OPERATION: u16 = 0x0100;
    pub const DMA_NOTIFIES: u16 = 0x0180;
    pub const DMA_A: u16 = 0x0184;
    pub const DMA_B: u16 = 0x0188;
    pub const DMA_STATE: u16 = 0x0190;
    pub const DMA_COLOR: u16 = 0x0194;
    pub const DMA_ZETA: u16 = 0x0198;
    pub const DMA_VERTEX_A: u16 = 0x019c;
    pub const DMA_VERTEX_B: u16 = 0x01a0;
    pub const DMA_SEMAPHORE: u16 = 0x01a4;
    pub const DMA_REPORT: u16 = 0x01a8;
    pub const CLIP_HORIZONTAL: u16 = 0x0200;
    pub const CLIP_VERTICAL: u16 = 0x0204;
    pub const SURFACE_FORMAT: u16 = 0x0208;
    pub const SURFACE_PITCH: u16 = 0x020c;
    pub const COLOR_OFFSET: u16 = 0x0210;
    pub const ZETA_OFFSET: u16 = 0x0214;
    pub const ZSTENCIL_CLEAR_VALUE: u16 = 0x1d8c;
    pub const COLOR_CLEAR_VALUE: u16 = 0x1d90;
    pub const CLEAR_SURFACE: u16 = 0x1d94;
    pub const CLEAR_RECT_HORIZONTAL: u16 = 0x1d98;
    pub const CLEAR_RECT_VERTICAL: u16 = 0x1d9c;
}

pub const COLOR_RGB565: u32 = 3;
pub const COLOR_ARGB8888: u32 = 8;
pub const ZETA_Z16: u32 = 1;
pub const ZETA_Z24S8: u32 = 2;
pub const LAYOUT_PITCH: u32 = 1;
pub const LAYOUT_SWIZZLE: u32 = 2;
pub const MAX_CLEAR_PIXELS: u64 = 4 * 1024 * 1024;
const RAM_END: u64 = 64 * 1024 * 1024;
const MAX_CONTEXTS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Memory(MemoryError),
    Device(nv2a::Error),
    MissingDevice,
    InvalidBinding(&'static str),
    MissingState(&'static str),
    UnsupportedClass { class: u16 },
    UnsupportedMethod { method: u16 },
    UnsupportedFormat { format: u32 },
    UnsupportedLayout { layout: u32 },
    UnsupportedAntiAliasing { mode: u32 },
    UnsupportedClipOrigin { x: u32, y: u32 },
    UnsupportedClearMask { mask: u32 },
    InvalidGeometry(&'static str),
    DmaObject { instance: u32, reason: &'static str },
    OutOfBounds { address: u64, bytes: u64 },
    OverlappingSurfaces,
    LimitExceeded,
    /// A vertex attribute format the NV2A does not have.
    Vertex(vertex::Error),
    /// The vertex program failed.
    Program(xvs::Error),
    /// A feature of drawing that is not modelled; a title that needs it stops the run.
    Unsupported(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PGRAPH {self:?}")
    }
}
impl std::error::Error for Error {}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    ObjectBound,
    StateChanged,
    NoOperation,
    Clear {
        color_pixels: u64,
        zeta_pixels: u64,
    },
    Copy {
        bytes: u64,
    },
    SemaphoreReleased {
        address: u32,
        value: u32,
    },
    /// The frame is drawn: the flip write counter moved on.
    Flipped {
        write: u32,
    },
    /// NO_OPERATION with a nonzero parameter: Direct3D's software method,
    /// trapped to the CPU through PGRAPH's ERROR interrupt.
    Trapped {
        parameter: u32,
    },
    /// The engine waits (FLIP_STALL while the next buffer is still shown);
    /// the method stays queued and runs again later.
    Stalled,
    /// A begin/end draw ended (survey mode: its vertices were counted, not drawn).
    Draw {
        primitive: u32,
        vertices: u64,
        /// Pixels written (0 in a survey, which draws nothing).
        pixels: u64,
    },
}

/// The classes a channel can bind: Kelvin and the 2D objects Direct3D sets up.
pub const KELVIN: u16 = 0x97;
pub const M2MF: u16 = 0x39;
pub const SURFACES_2D: u16 = 0x62;
pub const IMAGE_BLIT: u16 = 0x9f;
const OBJECT_CLASSES: [u16; 11] = [
    KELVIN,
    M2MF,
    SURFACES_2D,
    IMAGE_BLIT,
    0x44,
    0x57,
    0x43,
    0x12,
    0x72,
    0x19,
    0x30,
];

/// `BYTE_TO_UNIT[i]` is `i / 255` as a float: the same values as dividing, without the division.
const BYTE_TO_UNIT: [f32; 256] = {
    let mut table = [0.0; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = i as f32 / 255.0;
        i += 1;
    }
    table
};

/// Kelvin transform memories: 136 program slots and 192 constants of four words.
const PROGRAM_SLOTS: usize = 136;
const CONSTANTS: usize = 192;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct State {
    /// Every latched Kelvin state method, by method address.
    latch: BTreeMap<u16, u32>,
    program: Vec<[u32; 4]>,
    program_load: u32,
    constants: Vec<[u32; 4]>,
    constant_load: u32,
    dma: [Option<u32>; 10],
    clip_horizontal: Option<(u32, u32)>,
    clip_vertical: Option<(u32, u32)>,
    format: Option<u32>,
    pitch: Option<u32>,
    color_offset: u32,
    zeta_offset: u32,
    color_clear: u32,
    zstencil_clear: u32,
    clear_horizontal: u32,
    clear_vertical: u32,
    /// Between SET_BEGIN_END's begin and end (survey mode).
    draw: Option<Draw>,
    /// The values the immediate-mode attribute methods wrote.
    current: attribute::Current,
}

/// How a vertex reaches a draw.
pub mod path {
    pub const ELEMENTS16: u8 = 1;
    pub const ELEMENTS32: u8 = 2;
    pub const ARRAYS: u8 = 4;
    pub const INLINE: u8 = 8;
    pub const IMMEDIATE: u8 = 16;
}

/// A draw in progress: its primitive and what has been submitted so far.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Draw {
    primitive: u32,
    /// Vertices named by index lists, array ranges and immediate attributes.
    vertices: u64,
    /// INLINE_ARRAY words; vertices follow from the attribute formats at the end.
    inline_words: u64,
    paths: u8,
    /// With rendering on: the indices of the index lists and array ranges, and the inline words.
    indices: Vec<u32>,
    inline: Vec<u32>,
    /// The vertices of immediate-mode attributes, as the sixteen current values at each.
    immediate: Vec<[Vec4; 16]>,
}

/// The most inline words a draw keeps for inspection.
const INLINE_KEEP: usize = 4096;

/// What a draw looked like, for the survey of a title's first frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawRecord {
    pub primitive: u32,
    pub vertices: u64,
    /// `path::*` bits.
    pub paths: u8,
    /// Which of the sixteen vertex attributes have an array format (bit n for attribute n).
    pub arrays: u16,
    /// SET_TRANSFORM_EXECUTION_MODE (0x1e94) as latched.
    pub transform_mode: u32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            latch: BTreeMap::new(),
            program: vec![[0; 4]; PROGRAM_SLOTS],
            program_load: 0,
            constants: vec![[0; 4]; CONSTANTS],
            constant_load: 0,
            dma: [None; 10],
            clip_horizontal: None,
            clip_vertical: None,
            format: None,
            pitch: None,
            color_offset: 0,
            zeta_offset: 0,
            color_clear: 0,
            zstencil_clear: 0,
            clear_horizontal: 0,
            clear_vertical: 0,
            draw: None,
            current: attribute::Current::default(),
        }
    }
}

/// A 2D object's state: its object/DMA handles (methods 0x180..0x1fc, as
/// PRAMIN instances) and its latched methods.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Object {
    class: u16,
    handles: BTreeMap<u16, u32>,
    latch: BTreeMap<u16, u32>,
}

impl Object {
    fn get(&self, method: u16) -> Result<u32, Error> {
        self.latch
            .get(&method)
            .copied()
            .ok_or(Error::MissingState("2D object method not set"))
    }
}

/// Draws kept in the survey log.
pub const DRAW_LOG_LIMIT: usize = 4096;

/// A Kelvin object's latched state, for looking at what a title has set up.
#[derive(Clone, Debug, Default)]
pub struct KelvinDump {
    /// Every latched state method and its last value, by method address.
    pub latch: Vec<(u16, u32)>,
    pub program: Vec<[u32; 4]>,
    pub constants: Vec<[u32; 4]>,
    /// The first words of the last finished draw's INLINE_ARRAY data.
    pub inline_words: Vec<u32>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Pgraph {
    contexts: BTreeMap<(u8, u32), State>,
    objects: BTreeMap<(u8, u32), Object>,
    bindings: [[Option<u32>; 8]; 32],
    /// Accept begin/end draws and count their vertices instead of stopping
    /// at the first one; nothing is drawn.
    survey: bool,
    /// Draw what the survey counts (implies the survey).
    render: bool,
    /// Host resources and diagnostics have no guest-visible state. Every
    /// accelerated operation writes back to physical RAM before returning.
    #[serde(skip)]
    device: blit::Device,
    #[serde(skip)]
    draw_log: Vec<DrawRecord>,
    inline_words: Vec<u32>,
    /// The Kelvin object most recently bound or sent a method, for `kelvin_dump`.
    last_kelvin: Option<(u8, u32)>,
}

impl Pgraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Survey mode: draws are accepted and counted (see `DrawRecord`), not rasterised.
    pub fn set_survey(&mut self, on: bool) {
        self.survey = on;
    }

    /// Rendering: draws are carried out (and counted, as in a survey). A draw that needs
    /// something that is not modelled stops the run.
    pub fn set_render(&mut self, on: bool) {
        self.render = on;
        if on {
            self.survey = true;
        }
    }

    /// Attach an optional accelerator for supported draws in render mode.
    pub fn set_renderer(&mut self, renderer: Box<dyn Renderer>) {
        self.device = blit::Device::new(renderer);
    }

    pub fn renderer_stats(&self) -> RendererStats {
        self.device.stats
    }

    /// Carry the live renderer and its diagnostics over to a restored machine.
    pub fn reconnect_renderer(&mut self, live: &mut Self) {
        self.device = std::mem::take(&mut live.device);
    }

    /// The first `DRAW_LOG_LIMIT` draws of a survey.
    pub fn draw_log(&self) -> &[DrawRecord] {
        &self.draw_log
    }

    /// The color surface the last Kelvin object draws to, as (width, height, red-green-blue bytes).
    pub fn read_color_surface(&self, memory: &Memory) -> Result<(u32, u32, Vec<u8>), Error> {
        let key = self.last_kelvin.ok_or(Error::MissingState("a Kelvin object"))?;
        let state = self.contexts.get(&key).ok_or(Error::MissingState("a Kelvin object"))?;
        draw::read_color(state, memory)
    }

    /// The state of the Kelvin object that last received a method.
    pub fn kelvin_dump(&self) -> Option<KelvinDump> {
        let state = self.contexts.get(&self.last_kelvin?)?;
        Some(KelvinDump {
            latch: state.latch.iter().map(|(&method, &value)| (method, value)).collect(),
            program: state.program.clone(),
            constants: state.constants.clone(),
            inline_words: self.inline_words.clone(),
        })
    }

    /// Execute one captured PFIFO method. Every surface clear is preflighted
    /// for all requested targets before the first shared-RAM byte changes.
    pub fn execute(&mut self, command: &Method, memory: &mut Memory) -> Result<Effect, Error> {
        if command.channel >= 32 || command.subchannel >= 8 {
            return Err(Error::InvalidBinding("channel or subchannel range"));
        }
        let object = command
            .object
            .ok_or(Error::InvalidBinding("missing captured object"))?;
        if !OBJECT_CLASSES.contains(&object.class) {
            return Err(Error::UnsupportedClass {
                class: object.class,
            });
        }
        if object.context[0] & 0xff != u32::from(object.class) {
            return Err(Error::InvalidBinding(
                "class disagrees with captured context",
            ));
        }
        check_instance(object.instance)?;
        let key = (command.channel, object.instance);
        if command.method == method::SET_OBJECT {
            if command.resolved_parameter != Some(object.instance)
                || command.parameter != object.handle
            {
                return Err(Error::InvalidBinding("object handle/instance resolution"));
            }
            if !self.contexts.contains_key(&key)
                && !self.objects.contains_key(&key)
                && self.contexts.len() + self.objects.len() == MAX_CONTEXTS
            {
                return Err(Error::LimitExceeded);
            }
            if object.class == KELVIN {
                self.contexts.entry(key).or_default();
            } else {
                self.objects.entry(key).or_insert_with(|| Object {
                    class: object.class,
                    ..Object::default()
                });
            }
            self.bindings[usize::from(command.channel)][usize::from(command.subchannel)] =
                Some(object.instance);
            return Ok(Effect::ObjectBound);
        }
        if self.bindings[usize::from(command.channel)][usize::from(command.subchannel)]
            != Some(object.instance)
        {
            return Err(Error::InvalidBinding(
                "object has not been bound on this subchannel",
            ));
        }
        if object.class != KELVIN {
            return self.object_method(command, key, memory);
        }
        self.last_kelvin = Some(key);
        let state = self
            .contexts
            .get_mut(&key)
            .ok_or(Error::InvalidBinding("missing object state"))?;
        let parameter = command.parameter;
        if let Some(slot) = dma_slot(command.method) {
            let instance = command
                .resolved_parameter
                .ok_or(Error::InvalidBinding("unresolved DMA object handle"))?;
            check_instance(instance)?;
            state.dma[slot] = Some(instance);
            return Ok(Effect::StateChanged);
        }
        match command.method {
            method::NO_OPERATION if parameter == 0 => return Ok(Effect::NoOperation),
            method::NO_OPERATION => return Ok(Effect::Trapped { parameter }),
            method::CLIP_HORIZONTAL => {
                state.clip_horizontal = Some((parameter & 0xffff, parameter >> 16))
            }
            method::CLIP_VERTICAL => {
                state.clip_vertical = Some((parameter & 0xffff, parameter >> 16))
            }
            method::SURFACE_FORMAT => {
                validate_format(parameter)?;
                state.format = Some(parameter);
            }
            method::SURFACE_PITCH => state.pitch = Some(parameter),
            method::COLOR_OFFSET => state.color_offset = parameter & 0x0fff_ffff,
            method::ZETA_OFFSET => state.zeta_offset = parameter & 0x0fff_ffff,
            // The clear values also land in PGRAPH's registers, where the
            // CPU reads them back (Direct3D's software method arguments).
            method::COLOR_CLEAR_VALUE => {
                state.color_clear = parameter;
                memory.write32(0xfd40_186c, parameter)?;
            }
            method::ZSTENCIL_CLEAR_VALUE => {
                state.zstencil_clear = parameter;
                memory.write32(0xfd40_1a88, parameter)?;
            }
            method::CLEAR_RECT_HORIZONTAL => state.clear_horizontal = parameter & 0x0fff_0fff,
            method::CLEAR_RECT_VERTICAL => state.clear_vertical = parameter & 0x0fff_0fff,
            method::CLEAR_SURFACE => return clear(state, memory, parameter),
            // WAIT_FOR_IDLE: methods run to completion one by one here.
            0x0110 => return Ok(Effect::NoOperation),
            // SET_SEMAPHORE_OFFSET, then BACK_END_WRITE_SEMAPHORE_RELEASE
            // writes the value at that offset of the semaphore DMA object.
            0x1d70 => {
                let instance = state.dma[8].ok_or(Error::MissingState("semaphore DMA object"))?;
                let offset = state.latch.get(&0x1d6c).copied().unwrap_or(0);
                let address = dma_address(memory, instance, offset, 4, true)?;
                memory.write32(0x8000_0000 | address, parameter)?;
                return Ok(Effect::SemaphoreReleased {
                    address,
                    value: parameter,
                });
            }
            // SET_TRANSFORM_PROGRAM / SET_TRANSFORM_CONSTANT: words go to the
            // slot the load pointer names; every fourth word moves it on.
            0x0b00..=0x0b7c | 0x0b80..=0x0bfc => {
                let word = usize::from((command.method - 0x0b00) / 4 % 4);
                let (memory_slots, load) = if command.method < 0x0b80 {
                    (&mut state.program, &mut state.program_load)
                } else {
                    (&mut state.constants, &mut state.constant_load)
                };
                let slot = memory_slots
                    .get_mut(*load as usize)
                    .ok_or(Error::InvalidGeometry(
                        "transform load pointer past its memory",
                    ))?;
                slot[word] = parameter;
                if word == 3 {
                    *load += 1;
                }
            }
            // SET_FLIP_READ / SET_FLIP_WRITE / SET_FLIP_MODULO set the 3D
            // flip counters in PGRAPH_SURFACE.
            0x0120 | 0x0124 | 0x0128 => {
                let field = match command.method {
                    0x0120 => crate::nv2a::FLIP_READ,
                    0x0124 => crate::nv2a::FLIP_WRITE,
                    _ => crate::nv2a::FLIP_MODULO,
                };
                memory
                    .nv2a_mut()
                    .ok_or(Error::MissingDevice)?
                    .set_flip_counter(field, parameter);
            }
            0x012c => {
                let gpu = memory.nv2a_mut().ok_or(Error::MissingDevice)?;
                gpu.flip_increment_write().map_err(Error::Device)?;
                return Ok(Effect::Flipped {
                    write: gpu.flip_counters().1,
                });
            }
            0x0130 => {
                let gpu = memory.nv2a().ok_or(Error::MissingDevice)?;
                return Ok(if gpu.flip_stalled() {
                    Effect::Stalled
                } else {
                    Effect::NoOperation
                });
            }
            0x1e9c => state.program_load = parameter,
            0x1ea4 => state.constant_load = parameter,
            // SET_BEGIN_END: a primitive type begins a draw, 0 ends it.
            0x17fc if self.survey => {
                if parameter != 0 {
                    if state.draw.is_some() {
                        return Err(Error::InvalidGeometry("begin inside a draw"));
                    }
                    if parameter > 10 {
                        return Err(Error::InvalidGeometry("unknown primitive type"));
                    }
                    state.draw = Some(Draw {
                        primitive: parameter,
                        ..Draw::default()
                    });
                } else {
                    let draw = state
                        .draw
                        .take()
                        .ok_or(Error::InvalidGeometry("end without begin"))?;
                    let arrays = array_mask(&state.latch);
                    let per_vertex = u64::from(dwords_per_vertex(&state.latch));
                    let inline = if per_vertex == 0 {
                        0
                    } else {
                        draw.inline_words / per_vertex
                    };
                    let vertices = draw.vertices + inline;
                    let mut pixels = 0;
                    if self.render {
                        let attributes = gather(state, memory, &draw)?;
                        pixels = self::draw::draw(state, memory, draw.primitive, &attributes, &mut self.device)?;
                    }
                    if self.draw_log.len() < DRAW_LOG_LIMIT {
                        self.draw_log.push(DrawRecord {
                            primitive: draw.primitive,
                            vertices,
                            paths: draw.paths,
                            arrays,
                            transform_mode: state.latch.get(&0x1e94).copied().unwrap_or(0),
                        });
                    }
                    return Ok(Effect::Draw {
                        primitive: draw.primitive,
                        vertices,
                        pixels,
                    });
                }
            }
            // ARRAY_ELEMENT16 (two indices a word), ARRAY_ELEMENT32, DRAW_ARRAYS
            // (count - 1 in the top byte) and INLINE_ARRAY (interleaved vertex words).
            0x1800 | 0x1808 | 0x1810 | 0x1818 if self.survey => {
                let draw = state
                    .draw
                    .as_mut()
                    .ok_or(Error::InvalidGeometry("vertices outside begin/end"))?;
                match command.method {
                    0x1800 => {
                        draw.vertices += 2;
                        draw.paths |= path::ELEMENTS16;
                        if self.render {
                            draw.indices.extend([parameter & 0xffff, parameter >> 16]);
                        }
                    }
                    0x1808 => {
                        draw.vertices += 1;
                        draw.paths |= path::ELEMENTS32;
                        if self.render {
                            draw.indices.push(parameter);
                        }
                    }
                    0x1810 => {
                        let count = parameter >> 24;
                        draw.vertices += u64::from(count) + 1;
                        draw.paths |= path::ARRAYS;
                        if self.render {
                            let start = parameter & 0x00ff_ffff;
                            draw.indices.extend(start..=start + count);
                        }
                    }
                    _ => {
                        if draw.inline_words == 0 {
                            self.inline_words.clear();
                        }
                        if self.inline_words.len() < INLINE_KEEP {
                            self.inline_words.push(parameter);
                        }
                        draw.inline_words += 1;
                        draw.paths |= path::INLINE;
                        if self.render {
                            draw.inline.push(parameter);
                        }
                    }
                }
                return Ok(Effect::StateChanged);
            }
            method if kelvin_action(method) => {
                return Err(Error::UnsupportedMethod { method });
            }
            method if (0x0100..=0x1ffc).contains(&method) && method % 4 == 0 => {
                // An immediate vertex is complete with the last word of its position.
                if state.current.set(method, parameter) == Some(true)
                    && let Some(draw) = state.draw.as_mut()
                {
                    draw.vertices += 1;
                    draw.paths |= path::IMMEDIATE;
                    if self.render {
                        draw.immediate.push(state.current.0);
                    }
                }
                state.latch.insert(method, parameter);
            }
            _ => {
                return Err(Error::UnsupportedMethod {
                    method: command.method,
                });
            }
        }
        if (0x0100..=0x1ffc).contains(&command.method) {
            state.latch.insert(command.method, parameter);
        }
        Ok(Effect::StateChanged)
    }

    /// A latched Kelvin state method's last value.
    pub fn kelvin_state(&self, channel: u8, instance: u32, method: u16) -> Option<u32> {
        self.contexts
            .get(&(channel, instance))?
            .latch
            .get(&method)
            .copied()
    }

    /// A Kelvin transform constant (0..191) as four words.
    pub fn transform_constant(&self, channel: u8, instance: u32, index: usize) -> Option<[u32; 4]> {
        self.contexts
            .get(&(channel, instance))?
            .constants
            .get(index)
            .copied()
    }

    fn object_method(
        &mut self,
        command: &Method,
        key: (u8, u32),
        memory: &mut Memory,
    ) -> Result<Effect, Error> {
        let object = self
            .objects
            .get_mut(&key)
            .ok_or(Error::InvalidBinding("missing object state"))?;
        let (method, parameter) = (command.method, command.parameter);
        match method {
            0x0100 if parameter == 0 => return Ok(Effect::NoOperation),
            0x0100 => return Ok(Effect::Trapped { parameter }),
            0x0180..=0x01fc => {
                let instance = command
                    .resolved_parameter
                    .ok_or(Error::InvalidBinding("unresolved object handle"))?;
                check_instance(instance)?;
                object.handles.insert(method, instance);
                return Ok(Effect::StateChanged);
            }
            _ => {}
        }
        let state_method = match object.class {
            M2MF => matches!(method, 0x0104 | 0x030c..=0x0324),
            SURFACES_2D => matches!(method, 0x0300..=0x030c),
            IMAGE_BLIT => matches!(method, 0x02fc..=0x0304),
            0x44 => matches!(method, 0x0300..=0x031c | 0x0400..=0x07fc),
            0x57 | 0x19 => matches!(method, 0x0300..=0x0304),
            0x43 | 0x12 | 0x72 => method == 0x0300,
            _ => false,
        };
        if state_method && method % 4 == 0 {
            object.latch.insert(method, parameter);
            return Ok(Effect::StateChanged);
        }
        match (object.class, method) {
            (M2MF, 0x0328) => {
                let object = object.clone();
                memory_to_memory(&object, parameter, memory)
            }
            (IMAGE_BLIT, 0x0308) => {
                let blit = object.clone();
                let surfaces = blit
                    .handles
                    .get(&0x019c)
                    .and_then(|instance| self.objects.get(&(key.0, *instance)))
                    .filter(|surfaces| surfaces.class == SURFACES_2D)
                    .cloned()
                    .ok_or(Error::MissingState("image blit surfaces object"))?;
                image_blit(&blit, &surfaces, parameter, memory)
            }
            _ => Err(Error::UnsupportedMethod { method }),
        }
    }
}

/// Kelvin methods that act rather than set state: notifies, flips, the
/// performance trigger, reports, begin/end and array draws. Vertex attribute
/// methods outside begin/end only set current values, so they latch. Until
/// these are implemented they stop.
fn kelvin_action(method: u16) -> bool {
    matches!(
        method,
        0x0104 | 0x0140 | 0x17c8 | 0x17d0 | 0x17fc | 0x1800 | 0x1808 | 0x1810 | 0x1818
    )
}

/// Bit n set when vertex attribute n has an array format (a nonzero size).
fn array_mask(latch: &BTreeMap<u16, u32>) -> u16 {
    (0..16).fold(0, |mask, index| {
        let format = latch.get(&(0x1760 + 4 * index)).copied().unwrap_or(0);
        mask | u16::from((format >> 4) & 15 != 0) << index
    })
}

/// Words one vertex takes in INLINE_ARRAY: the enabled attributes, in bytes, rounded up to words.
fn dwords_per_vertex(latch: &BTreeMap<u16, u32>) -> u32 {
    let bytes: u32 = (0..16)
        .map(|index| {
            let format = latch.get(&(0x1760 + 4 * index)).copied().unwrap_or(0);
            let size = (format >> 4) & 15;
            match format & 15 {
                // floats
                2 => 4 * size,
                // unsigned bytes
                0 | 4 => size,
                // 16-bit
                1 | 5 => 2 * size,
                // compressed normals: one word
                6 => 4,
                _ => 0,
            }
        })
        .sum();
    bytes.div_ceil(4)
}

/// The sixteen attributes of each vertex of a finished draw: from its inline words, or from the
/// vertex arrays at the indices it named.
fn gather(state: &State, memory: &Memory, draw: &Draw) -> Result<Vec<[Vec4; 16]>, Error> {
    let mut formats: [Option<Format>; 16] = [None; 16];
    for (index, slot) in formats.iter_mut().enumerate() {
        let word = state.latch.get(&(0x1760 + 4 * index as u16)).copied().unwrap_or(0);
        *slot = Format::from_word(word).map_err(Error::Vertex)?;
    }
    // What an attribute with no array is: the value last written to it.
    let defaults = state.current.0;
    if draw.paths.count_ones() > 1 && draw.paths != path::ELEMENTS16 | path::ELEMENTS32 {
        return Err(Error::Unsupported("a draw mixing ways to submit vertices"));
    }
    if draw.paths & path::IMMEDIATE != 0 {
        return Ok(draw.immediate.clone());
    }
    if draw.paths & path::INLINE != 0 {
        let size: usize = formats.iter().flatten().map(Format::bytes).sum();
        if size == 0 || !size.is_multiple_of(4) {
            return Err(Error::InvalidGeometry("inline vertex size is not a whole number of words"));
        }
        let bytes: Vec<u8> = draw.inline.iter().flat_map(|word| word.to_le_bytes()).collect();
        return Ok(bytes
            .chunks_exact(size)
            .map(|vertex| {
                let mut attributes = defaults;
                let mut at = 0;
                for (index, format) in formats.iter().enumerate() {
                    if let Some(format) = format {
                        attributes[index] = format.decode(&vertex[at..]);
                        at += format.bytes();
                    }
                }
                attributes
            })
            .collect());
    }
    // Vertex arrays in memory, at the indices the draw named.
    draw.indices
        .iter()
        .map(|&vertex| {
            let mut attributes = defaults;
            for (index, format) in formats.iter().enumerate() {
                let Some(format) = format else { continue };
                let register = state.latch.get(&(0x1720 + 4 * index as u16)).copied().unwrap_or(0);
                let slot = if register & 0x8000_0000 != 0 { 7 } else { 6 };
                let instance = state.dma[slot].ok_or(Error::MissingState("vertex DMA object"))?;
                let offset = (register & 0x7fff_ffff) + vertex * format.stride;
                let address = dma_address(memory, instance, offset, format.bytes() as u64, false)?;
                let mut bytes = [0u8; 16];
                memory.read_bytes(0x8000_0000 + address, &mut bytes[..format.bytes()])?;
                attributes[index] = format.decode(&bytes);
            }
            Ok(attributes)
        })
        .collect()
}

/// The physical address of `size` bytes at `offset` in a DMA object, within
/// its limit and RAM; a write needs a writable object.
fn dma_address(
    memory: &Memory,
    instance: u32,
    offset: u32,
    size: u64,
    write: bool,
) -> Result<u32, Error> {
    check_instance(instance)?;
    let device = memory.nv2a().ok_or(Error::MissingDevice)?;
    let read = |at: u32| {
        device
            .read32(PRAMIN_BASE + instance + at)
            .map_err(Error::Device)
    };
    let (flags, limit, frame) = (read(0)?, read(4)?, read(8)?);
    if !matches!(flags & 0xfff, 0x02 | 0x03 | 0x3d) || (write && flags & 0xfff == 0x02) {
        return Err(Error::DmaObject {
            instance,
            reason: "DMA object does not allow this access",
        });
    }
    let base = u64::from((frame & 0xffff_f000) | (flags >> 20));
    let end = u64::from(offset) + size;
    if end > u64::from(limit) + 1 || base + end > RAM_END {
        return Err(Error::OutOfBounds {
            address: base + u64::from(offset),
            bytes: size,
        });
    }
    Ok((base + u64::from(offset)) as u32)
}

/// NV039 BUFFER_NOTIFY: copy LINE_COUNT lines of LINE_LENGTH_IN bytes from
/// the input buffer to the output buffer, each side with its own pitch.
fn memory_to_memory(object: &Object, notify: u32, memory: &mut Memory) -> Result<Effect, Error> {
    if notify != 0 {
        return Err(Error::UnsupportedMethod { method: 0x0328 });
    }
    let format = object.latch.get(&0x0324).copied().unwrap_or(0x101);
    if format != 0x101 {
        return Err(Error::UnsupportedFormat { format });
    }
    let input = *object
        .handles
        .get(&0x0184)
        .ok_or(Error::MissingState("M2MF input buffer"))?;
    let output = *object
        .handles
        .get(&0x0188)
        .ok_or(Error::MissingState("M2MF output buffer"))?;
    let (offset_in, offset_out) = (object.get(0x030c)?, object.get(0x0310)?);
    let (pitch_in, pitch_out) = (object.get(0x0314)? as i32, object.get(0x0318)? as i32);
    let (length, lines) = (object.get(0x031c)?, object.get(0x0320)?);
    let mut line = vec![0; length as usize];
    for row in 0..lines {
        let from = offset_in.wrapping_add((pitch_in.wrapping_mul(row as i32)) as u32);
        let to = offset_out.wrapping_add((pitch_out.wrapping_mul(row as i32)) as u32);
        let source = dma_address(memory, input, from, u64::from(length), false)?;
        let destination = dma_address(memory, output, to, u64::from(length), true)?;
        memory.read_bytes(0x8000_0000 | source, &mut line)?;
        memory.write_bytes(0x8000_0000 | destination, &line)?;
    }
    Ok(Effect::Copy {
        bytes: u64::from(length) * u64::from(lines),
    })
}

/// NV09F SIZE with SRCCOPY: copy a rectangle between the NV062 surfaces.
fn image_blit(
    blit: &Object,
    surfaces: &Object,
    size: u32,
    memory: &mut Memory,
) -> Result<Effect, Error> {
    let operation = blit.latch.get(&0x02fc).copied().unwrap_or(3);
    if operation != 3 {
        return Err(Error::UnsupportedMethod { method: 0x02fc });
    }
    let format = surfaces.get(0x0300)?;
    let bpp = match format {
        1 => 1,
        2..=5 => 2,
        6..=0x0b => 4,
        _ => return Err(Error::UnsupportedFormat { format }),
    };
    let pitch = surfaces.get(0x0304)?;
    let (pitch_in, pitch_out) = (pitch & 0xffff, pitch >> 16);
    let (offset_in, offset_out) = (surfaces.get(0x0308)?, surfaces.get(0x030c)?);
    let source = *surfaces
        .handles
        .get(&0x0184)
        .ok_or(Error::MissingState("blit source DMA"))?;
    let destination = *surfaces
        .handles
        .get(&0x0188)
        .ok_or(Error::MissingState("blit destination DMA"))?;
    let (point_in, point_out) = (blit.get(0x0300)?, blit.get(0x0304)?);
    let (width, height) = (size & 0xffff, size >> 16);
    let row_bytes = (width * bpp) as usize;
    // Rows go through a buffer, so an overlapping copy reads the original.
    let mut rows = vec![0u8; row_bytes * height as usize];
    for y in 0..height {
        let at = offset_in + ((point_in >> 16) + y) * pitch_in + (point_in & 0xffff) * bpp;
        let address = dma_address(memory, source, at, row_bytes as u64, false)?;
        memory.read_bytes(
            0x8000_0000 | address,
            &mut rows[y as usize * row_bytes..][..row_bytes],
        )?;
    }
    for y in 0..height {
        let at = offset_out + ((point_out >> 16) + y) * pitch_out + (point_out & 0xffff) * bpp;
        let address = dma_address(memory, destination, at, row_bytes as u64, true)?;
        memory.write_bytes(
            0x8000_0000 | address,
            &rows[y as usize * row_bytes..][..row_bytes],
        )?;
    }
    Ok(Effect::Copy {
        bytes: rows.len() as u64,
    })
}

fn dma_slot(method: u16) -> Option<usize> {
    Some(match method {
        method::DMA_NOTIFIES => 0,
        method::DMA_A => 1,
        method::DMA_B => 2,
        method::DMA_STATE => 3,
        method::DMA_COLOR => 4,
        method::DMA_ZETA => 5,
        method::DMA_VERTEX_A => 6,
        method::DMA_VERTEX_B => 7,
        method::DMA_SEMAPHORE => 8,
        method::DMA_REPORT => 9,
        _ => return None,
    })
}

fn check_instance(instance: u32) -> Result<(), Error> {
    if instance & 15 != 0 || u64::from(instance) + 16 > PRAMIN_SIZE as u64 {
        return Err(Error::DmaObject {
            instance,
            reason: "unaligned or out-of-range PRAMIN instance",
        });
    }
    Ok(())
}

/// The log2 width and height of a swizzled surface, from SET_SURFACE_FORMAT's
/// WIDTH (bits 16..23) and HEIGHT (bits 24..31); none for a pitched one.
fn swizzle_size(format: u32) -> Option<(u32, u32)> {
    ((format >> 8) & 0xf == LAYOUT_SWIZZLE).then(|| ((format >> 16) & 0xff, format >> 24))
}

/// Bit masks that deposit x and y into a swizzled offset: x and y bits
/// alternate from the lowest (x first) while both have bits left, then the
/// longer side's remaining bits follow, as xemu's `generate_swizzle_masks`
/// lays them out.
fn swizzle_masks(log2_width: u32, log2_height: u32) -> (u32, u32) {
    let (mut x, mut y, mut next) = (0, 0, 1u32);
    for bit in 0..log2_width.max(log2_height) {
        if bit < log2_width {
            x |= next;
            next <<= 1;
        }
        if bit < log2_height {
            y |= next;
            next <<= 1;
        }
    }
    (x, y)
}

/// Parallel bit deposit: the low bits of `value` placed at the set bits of `mask`.
fn deposit(value: u32, mut mask: u32) -> u32 {
    let (mut result, mut bit) = (0, 1);
    while mask != 0 {
        let lowest = mask & mask.wrapping_neg();
        if value & bit != 0 {
            result |= lowest;
        }
        mask &= mask - 1;
        bit <<= 1;
    }
    result
}

fn validate_format(format: u32) -> Result<(), Error> {
    let layout = (format >> 8) & 0xf;
    if layout != LAYOUT_PITCH && layout != LAYOUT_SWIZZLE {
        return Err(Error::UnsupportedLayout { layout });
    }
    if let Some((width, height)) = swizzle_size(format)
        && !((1..=11).contains(&width) && (1..=11).contains(&height))
    {
        return Err(Error::InvalidGeometry(
            "swizzled surface size outside 2 to 2048 pixels",
        ));
    }
    let aa = (format >> 12) & 0xf;
    if aa != 0 {
        return Err(Error::UnsupportedAntiAliasing { mode: aa });
    }
    if !matches!(format & 0xf, 0 | COLOR_RGB565 | COLOR_ARGB8888)
        || !matches!((format >> 4) & 0xf, 0 | ZETA_Z16 | ZETA_Z24S8)
    {
        return Err(Error::UnsupportedFormat { format });
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Rect {
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
}
impl Rect {
    fn pixels(self) -> u64 {
        u64::from(self.x1 - self.x0) * u64::from(self.y1 - self.y0)
    }
}

#[derive(Clone, Copy)]
struct Target {
    base: u32,
    end: u64,
    pitch: u32,
    /// Masks that place x and y in a swizzled surface's offset; none when pitched.
    swizzle: Option<(u32, u32)>,
    bpp: u32,
    mask: u32,
    value: u32,
}

impl Target {
    /// Visit the parts of each pitched row within a single physical page.
    /// The pitch may leave gaps. Never touch or require RAM in those gaps.
    fn row_spans(self, rect: Rect, mut visit: impl FnMut(u32, usize) -> Result<(), Error>) -> Result<(), Error> {
        let bytes = (rect.x1 - rect.x0) * self.bpp;
        for y in rect.y0..rect.y1 {
            let mut start = self.pixel_address(rect.x0, y);
            let end = start + bytes;
            while start < end {
                let count = (end - start).min(4096 - start % 4096);
                visit(start, count as usize)?;
                start += count;
            }
        }
        Ok(())
    }

    fn pixel_address(self, x: u32, y: u32) -> u32 {
        if let Some((mask_x, mask_y)) = self.swizzle {
            return self.base + (deposit(x, mask_x) | deposit(y, mask_y)) * self.bpp;
        }
        (u64::from(self.base)
            + u64::from(y) * u64::from(self.pitch)
            + u64::from(x) * u64::from(self.bpp)) as u32
    }

    fn read_pixel(self, memory: &Memory, address: u32) -> Result<u32, Error> {
        let value = memory.read_physical32(address & !3)?;
        Ok(if self.bpp == 2 {
            (value >> ((address & 2) * 8)) & 0xffff
        } else {
            value
        })
    }

    fn preflight(self, memory: &Memory, rect: Rect) -> Result<(), Error> {
        if self.swizzle.is_none() {
            // target() checked extent and alignment. The remaining check
            // is page presence, shared by every pixel in the span.
            return self.row_spans(rect, |at, _| self.read_pixel(memory, at).map(|_| ()));
        }
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                self.read_pixel(memory, self.pixel_address(x, y))?;
            }
        }
        Ok(())
    }

    fn apply(self, memory: &mut Memory, rect: Rect) -> Result<(), Error> {
        let full = if self.bpp == 2 { 0xffff } else { u32::MAX };
        if self.swizzle.is_none() && self.mask & full == full {
            let mut fill = [0; 4096];
            let bytes = self.bpp as usize;
            let pixel = self.value.to_le_bytes();
            let length = fill.len().min((rect.x1 - rect.x0) as usize * bytes);
            for dest in fill[..length].chunks_exact_mut(bytes) {
                dest.copy_from_slice(&pixel[..bytes]);
            }
            return self.row_spans(rect, |at, count| Ok(memory.write_physical(at, &fill[..count])?));
        }
        let tables = self
            .swizzle
            .map(|(mask_x, mask_y)| (swizzle::offsets(mask_x), swizzle::offsets(mask_y)));
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                let address = match &tables {
                    Some((columns, rows)) => {
                        self.base + (columns[x as usize] | rows[y as usize]) * self.bpp
                    }
                    None => self.pixel_address(x, y),
                };
                // Every bit written: no need to know what was there.
                let value = if self.mask & full == full {
                    self.value
                } else {
                    let old = self.read_pixel(memory, address)?;
                    (old & !self.mask) | (self.value & self.mask)
                };
                if self.bpp == 2 {
                    memory.write_physical(address, &(value as u16).to_le_bytes())?;
                } else {
                    memory.write_physical(address, &value.to_le_bytes())?;
                }
            }
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn target(
    memory: &Memory,
    instance: u32,
    offset: u32,
    pitch: u32,
    swizzle: Option<(u32, u32)>,
    width: u32,
    height: u32,
    bpp: u32,
    mask: u32,
    value: u32,
) -> Result<Target, Error> {
    check_instance(instance)?;
    let device = memory.nv2a().ok_or(Error::MissingDevice)?;
    let flags = device
        .read32(PRAMIN_BASE + instance)
        .map_err(Error::Device)?;
    let limit = device
        .read32(PRAMIN_BASE + instance + 4)
        .map_err(Error::Device)?;
    let frame = device
        .read32(PRAMIN_BASE + instance + 8)
        .map_err(Error::Device)?;
    if !matches!(flags & 0xfff, 0x03 | 0x3d) || !matches!((flags >> 16) & 3, 0 | 2) {
        return Err(Error::DmaObject {
            instance,
            reason: "surface DMA must permit writes to linear UMA RAM",
        });
    }
    let base = u64::from((frame & 0xffff_f000) | (flags >> 20));
    let row_bytes = u64::from(width) * u64::from(bpp);
    let bytes = if let Some((log2_width, log2_height)) = swizzle {
        // A swizzled surface is the whole power-of-two rectangle; the pitch
        // register means nothing for it.
        if width > 1 << log2_width || height > 1 << log2_height {
            return Err(Error::InvalidGeometry(
                "clip is larger than the swizzled surface",
            ));
        }
        (u64::from(bpp) << log2_width) << log2_height
    } else {
        if u64::from(pitch) < row_bytes || !pitch.is_multiple_of(bpp) {
            return Err(Error::InvalidGeometry(
                "surface pitch is smaller than width or misaligned",
            ));
        }
        u64::from(pitch) * u64::from(height)
    };
    let relative_end = u64::from(offset) + bytes;
    let start = base + u64::from(offset);
    let end = start + bytes;
    if relative_end > u64::from(limit) + 1 || end > RAM_END {
        return Err(Error::OutOfBounds {
            address: start,
            bytes,
        });
    }
    if !start.is_multiple_of(u64::from(bpp)) {
        return Err(Error::InvalidGeometry("unaligned surface base"));
    }
    Ok(Target {
        base: start as u32,
        end,
        pitch,
        swizzle: swizzle.map(|(w, h)| swizzle_masks(w, h)),
        bpp,
        mask,
        value,
    })
}

fn clear(state: &State, memory: &mut Memory, mask: u32) -> Result<Effect, Error> {
    if mask & !0xf3 != 0 {
        return Err(Error::UnsupportedClearMask { mask });
    }
    if mask == 0 {
        return Ok(Effect::Clear {
            color_pixels: 0,
            zeta_pixels: 0,
        });
    }
    let format = state.format.ok_or(Error::MissingState("surface format"))?;
    let (clip_x, width) = state
        .clip_horizontal
        .ok_or(Error::MissingState("horizontal surface clip"))?;
    let (clip_y, height) = state
        .clip_vertical
        .ok_or(Error::MissingState("vertical surface clip"))?;
    if clip_x != 0 || clip_y != 0 {
        return Err(Error::UnsupportedClipOrigin {
            x: clip_x,
            y: clip_y,
        });
    }
    let xmin = state.clear_horizontal & 0xfff;
    let xmax = (state.clear_horizontal >> 16) & 0xfff;
    let ymin = state.clear_vertical & 0xfff;
    let ymax = (state.clear_vertical >> 16) & 0xfff;
    if xmin > xmax || ymin > ymax {
        return Err(Error::InvalidGeometry("reversed inclusive clear rectangle"));
    }
    let rect = Rect {
        x0: xmin.min(width),
        x1: (xmax + 1).min(width),
        y0: ymin.min(height),
        y1: (ymax + 1).min(height),
    };
    let pixels = rect.pixels();
    if pixels > MAX_CLEAR_PIXELS {
        return Err(Error::LimitExceeded);
    }
    if pixels == 0 {
        return Ok(Effect::Clear {
            color_pixels: 0,
            zeta_pixels: 0,
        });
    }
    let swizzle = swizzle_size(format);
    let pitch = if swizzle.is_some() {
        state.pitch.unwrap_or(0)
    } else {
        state.pitch.ok_or(Error::MissingState("surface pitch"))?
    };
    let color = if mask & 0xf0 != 0 {
        let (bpp, bits) = match format & 0xf {
            COLOR_RGB565 => (
                2,
                [(0x10, 0xf800), (0x20, 0x07e0), (0x40, 0x001f), (0x80, 0)],
            ),
            COLOR_ARGB8888 => (
                4,
                [
                    (0x10, 0x00ff0000),
                    (0x20, 0x0000ff00),
                    (0x40, 0x000000ff),
                    (0x80, 0xff000000),
                ],
            ),
            _ => return Err(Error::UnsupportedFormat { format }),
        };
        let bits = bits
            .into_iter()
            .filter(|(flag, _)| mask & flag != 0)
            .fold(0, |acc, (_, bits)| acc | bits);
        if bits == 0 {
            None
        } else {
            Some(target(
                memory,
                state.dma[4].ok_or(Error::MissingState("color DMA context"))?,
                state.color_offset,
                pitch & 0xffff,
                swizzle,
                width,
                height,
                bpp,
                bits,
                state.color_clear,
            )?)
        }
    } else {
        None
    };
    let zeta = if mask & 3 != 0 {
        let (bpp, bits) = match (format >> 4) & 0xf {
            ZETA_Z16 => (2, if mask & 1 != 0 { 0xffff } else { 0 }),
            ZETA_Z24S8 => (
                4,
                (if mask & 1 != 0 { 0xffffff00 } else { 0 })
                    | (if mask & 2 != 0 { 0xff } else { 0 }),
            ),
            _ => return Err(Error::UnsupportedFormat { format }),
        };
        if bits == 0 {
            None
        } else {
            Some(target(
                memory,
                state.dma[5].ok_or(Error::MissingState("zeta DMA context"))?,
                state.zeta_offset,
                pitch >> 16,
                swizzle,
                width,
                height,
                bpp,
                bits,
                state.zstencil_clear,
            )?)
        }
    } else {
        None
    };
    if let (Some(color), Some(zeta)) = (color, zeta)
        && u64::from(color.base) < zeta.end
        && u64::from(zeta.base) < color.end
    {
        return Err(Error::OverlappingSurfaces);
    }
    // Validate both targets before either is touched; no rollback image or
    // second VRAM allocation is needed while Memory is exclusively borrowed.
    for target in [color, zeta].into_iter().flatten() {
        target.preflight(memory, rect)?;
    }
    for target in [color, zeta].into_iter().flatten() {
        target.apply(memory, rect)?;
    }
    Ok(Effect::Clear {
        color_pixels: if color.is_some() { pixels } else { 0 },
        zeta_pixels: if zeta.is_some() { pixels } else { 0 },
    })
}
