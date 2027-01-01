//! Stateful MPEG transport/ABI foundation, without filesystem or codec I/O.
//!
//! ABI: PSPSDK src/mpeg/{pspmpeg.h,sceMpeg.S}. Descriptor/GP/alignment
//! observations: pspautotests video/mpeg and video/pmf_simple at f573fe8.
//! MPEG-PS and Annex B parsing, decoded-frame ownership and RGB CSC are
//! independent Rust. The host supplies a decoder through the bytes-only trait.
//! Private ATRAC framing is parsed independently. The YCbCr descriptor follows original
//! firmware observations; its RAM sample packing and CSC are explicit functional
//! models awaiting a PSP gradient dump, not hardware-exact tiling/coefficient claims.
//! Neither a PES packet nor an absent backend becomes a successful picture.

#[path = "mpeg/atrac.rs"]
pub mod atrac;
#[path = "mpeg/audio.rs"]
mod audio;
#[path = "mpeg/avc.rs"]
pub mod avc;
#[path = "mpeg/blank.rs"]
pub mod blank;
#[path = "mpeg/csc.rs"]
pub mod csc;
#[path = "mpeg/decoder.rs"]
pub mod decoder;
#[path = "mpeg/demux.rs"]
pub mod demux;
#[path = "mpeg/video.rs"]
mod video;
#[path = "mpeg/ycbcr.rs"]
mod ycbcr;

use crate::{Cpu, Import, Memory};
use decoder::{Codec, DecoderError, DecoderFactory};
use demux::{Demux, DemuxError, PesPacket};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

pub const RING_SIZE: usize = 48;
pub const AU_SIZE: usize = 24;
pub const CONTEXT_SIZE: u32 = 0x10000;
pub const PACKET_SIZE: u32 = 2048;
/// When a game never said how long its stream is (QueryStreamOffset), its input is taken to have ended after
/// this many access-unit requests found nothing and a second of PSP time passed with no new data: a player
/// that has put its whole file keeps asking, while one short of data puts more well within the second (Silent
/// Hill: Shattered Memories asks thousands of times between its puts). The last unit of each stream then
/// comes out, as a decoder's end of file gives its last frame.
const STARVED_END: u32 = 60;
const STARVED_US: u64 = 1_000_000;
const INVALID: u32 = 0x806101fe;
const POINTER: u32 = 0x80610103;
const NO_MEMORY: u32 = 0x80610022;
const NOT_INITIALIZED: u32 = 0x80618009;
const ALREADY_USED: u32 = 0x80618005;
const ILLEGAL_STREAM: u32 = 0x80618007;
const MAX_RINGS: usize = 16;
const MAX_CONTEXTS: usize = 8;
const MAX_ACTIVE_PACKETS: u32 = demux::MAX_RING_PACKETS;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MpegError {
    UnsupportedImport { library: String, nid: u32 },
    Unsupported(&'static str),
    Demux(DemuxError),
    Decoder(DecoderError),
    Callback(&'static str),
    Avc(avc::AvcError),
    Atrac(atrac::AtracError),
}
impl fmt::Display for MpegError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedImport { library, nid } => {
                write!(f, "unsupported MPEG import {library} {nid:#010x}")
            }
            Self::Unsupported(message) => write!(f, "unsupported MPEG operation: {message}"),
            Self::Demux(error) => error.fmt(f),
            Self::Decoder(error) => error.fmt(f),
            Self::Callback(message) => write!(f, "invalid MPEG callback continuation: {message}"),
            Self::Atrac(error) => write!(f, "invalid/unsupported ATRAC framing: {error:?}"),
            Self::Avc(error) => write!(f, "invalid/unsupported AVC access unit: {error:?}"),
        }
    }
}
impl std::error::Error for MpegError {}
impl From<DemuxError> for MpegError {
    fn from(error: DemuxError) -> Self {
        Self::Demux(error)
    }
}

impl From<avc::AvcError> for MpegError {
    fn from(error: avc::AvcError) -> Self {
        Self::Avc(error)
    }
}
impl From<atrac::AtracError> for MpegError {
    fn from(e: atrac::AtracError) -> Self {
        Self::Atrac(e)
    }
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct BoundAudioAu {
    id: u64,
    channel: u8,
    unit: atrac::AccessUnit,
    submitted: bool,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct BoundAu {
    id: u64,
    channel: u8,
    unit: avc::AccessUnit,
    submitted: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GuestCallback {
    pub token: u64,
    pub thread: u32,
    pub ring: u32,
    pub entry: u32,
    pub gp: u32,
    pub args: [u32; 3],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MpegCall {
    Return { value: u32 },
    GuestCallback(GuestCallback),
}
impl MpegCall {
    fn value(value: u32) -> Self {
        Self::Return { value }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Au {
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub es_buffer: u32,
    pub size: u32,
}
impl Au {
    pub fn read(memory: &Memory, address: u32) -> Result<Self, u32> {
        if !pointer(memory, address, AU_SIZE) {
            return Err(POINTER);
        }
        let bytes = memory.read_copy(address, AU_SIZE).map_err(|_| POINTER)?;
        let word = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let time = |at| {
            let bits = (u64::from(word(at)) << 32) | u64::from(word(at + 4));
            if bits == u64::MAX {
                None
            } else {
                Some(bits as i64)
            }
        };
        Ok(Self {
            pts: time(0),
            dts: time(8),
            es_buffer: word(16),
            size: word(20),
        })
    }
    pub fn write(self, memory: &mut Memory, address: u32) -> Result<(), u32> {
        if !pointer(memory, address, AU_SIZE) {
            return Err(POINTER);
        }
        let pts = self.pts.map_or(u64::MAX, |value| value as u64);
        let dts = self.dts.map_or(u64::MAX, |value| value as u64);
        let words = [
            (pts >> 32) as u32,
            pts as u32,
            (dts >> 32) as u32,
            dts as u32,
            self.es_buffer,
            self.size,
        ];
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        memory.load(address, &bytes).map_err(|_| POINTER)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Ring {
    address: u32,
    capacity: u32,
    data: u32,
    callback: u32,
    argument: u32,
    gp: u32,
    context: Option<u32>,
    written: u64,
    released: u64,
}
impl Ring {
    fn free(&self) -> u32 {
        self.capacity
            .saturating_sub((self.written - self.released).min(u64::from(u32::MAX)) as u32)
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Stream {
    kind: u32,
    channel: u32,
    skip_copy: bool,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Context {
    /// The bytes from the context's (64-byte aligned) start to the end of the area the game gave
    /// sceMpegCreate: what the library may use, and what the game's other buffers must stay out of.
    size: u32,
    ring: u32,
    streams: BTreeMap<u32, Stream>,
    es: BTreeSet<u32>,
    demux: Demux,
    pixel_format: u32,
    avc_discontinuity: u16,
    frame_width: u32,
    avc: BTreeMap<u8, avc::Assembler>,
    aus: BTreeMap<u32, BoundAu>,
    stream_end: Option<u64>,
    /// Requests for an access unit that found none, and the PSP time, since data last came into the ring.
    starved: u32,
    input_us: u64,
    atrac: BTreeMap<u8, atrac::Assembler>,
    audio_aus: BTreeMap<u32, BoundAudioAu>,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Pending {
    action: GuestCallback,
    remaining: u32,
    accepted: u32,
}
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct State {
    now_us: u64,
    initialized: u32,
    rings: BTreeMap<u32, Ring>,
    contexts: BTreeMap<u32, Context>,
    pending: BTreeMap<u64, Pending>,
    next_token: u64,
    packets_committed: u64,
    callbacks_requested: u64,
    pes_parsed: u64,
    next_au: u64,
    aus_extracted: u64,
    aus_submitted: u64,
    frames_written: u64,
    ycbcr_frames_written: u64,
    csc_calls: u64,
    audio_aus_extracted: u64,
    audio_aus_submitted: u64,
    audio_frames_written: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MpegStats {
    pub contexts: usize,
    pub rings: usize,
    pub pending_callbacks: usize,
    pub packets_committed: u64,
    pub callbacks_requested: u64,
    pub pes_parsed: u64,
    pub buffered_bytes: usize,
    pub aus_extracted: u64,
    pub aus_submitted: u64,
    pub frames_written: u64,
    pub ycbcr_frames_written: u64,
    pub csc_calls: u64,
    pub audio_aus_extracted: u64,
    pub audio_aus_submitted: u64,
    pub audio_frames_written: u64,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Mpeg {
    state: State,
    #[serde(skip)]
    pub(crate) factory: Option<Box<dyn DecoderFactory>>,
    sessions: BTreeMap<(u32, u8), video::Session>,
    audio_sessions: BTreeMap<(u32, u8), audio::Session>,
}
impl Mpeg {
    pub fn new() -> Self {
        Self::default()
    }
    /// The PSP time now, which the kernel gives before each call.
    pub fn set_clock(&mut self, now_us: u64) {
        self.state.now_us = now_us;
    }
    pub fn attach_decoder(&mut self, factory: Box<dyn DecoderFactory>) {
        self.factory = Some(factory);
    }
    pub fn stats(&self) -> MpegStats {
        MpegStats {
            contexts: self.state.contexts.len(),
            rings: self.state.rings.len(),
            pending_callbacks: self.state.pending.len(),
            packets_committed: self.state.packets_committed,
            callbacks_requested: self.state.callbacks_requested,
            pes_parsed: self.state.pes_parsed,
            aus_extracted: self.state.aus_extracted,
            aus_submitted: self.state.aus_submitted,
            frames_written: self.state.frames_written,
            ycbcr_frames_written: self.state.ycbcr_frames_written,
            csc_calls: self.state.csc_calls,
            audio_aus_extracted: self.state.audio_aus_extracted,
            audio_aus_submitted: self.state.audio_aus_submitted,
            audio_frames_written: self.state.audio_frames_written,
            buffered_bytes: self
                .state
                .contexts
                .values()
                .map(|context| {
                    context.demux.buffered_bytes()
                        + context
                            .atrac
                            .values()
                            .map(|a| a.buffered_bytes())
                            .sum::<usize>()
                        + context
                            .audio_aus
                            .values()
                            .map(|a| a.unit.framed.len())
                            .sum::<usize>()
                        + context
                            .avc
                            .values()
                            .map(|assembler| assembler.buffered_bytes())
                            .sum::<usize>()
                        + context
                            .aus
                            .values()
                            .map(|au| au.unit.bytes.len())
                            .sum::<usize>()
                })
                .sum(),
        }
    }
    pub fn supports(import: &Import) -> bool {
        import.library == "sceMpeg"
            && matches!(
                import.nid,
                0x682a619b
                    | 0x874624d6
                    | 0xc132e22f
                    | 0xd8c5f121
                    | 0x606a4649
                    | 0xd7a29f46
                    | 0x769bebb6
                    | 0x37295ed8
                    | 0x13407f13
                    | 0xb5f6dc87
                    | 0xb240a59e
                    | 0x42560f23
                    | 0x591a4aa2
                    | 0x500f0429
                    | 0x707b7629
                    | 0xa780cf7e
                    | 0xceb870b1
                    | 0x167afd9e
                    | 0xf8dcb679
                    | 0xc02cf6b5
                    | 0xa11c7026
                    | 0x21ff80e4
                    | 0x611e9e11
                    | 0xe1ce83a7
                    | 0xfe246728
                    | 0x4571cc64
                    | 0x0e3c2e9d
                    | 0x740fccd1
                    | 0xf0eb1125
                    | 0xf2930c9c
                    | 0x211a057c
                    | 0x67179b1b
                    | 0x31bd0272
                    | 0x800c44df
                    | 0x9dcfb7ea
                    | 0x0558b075
            )
    }
    pub fn invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
        thread: u32,
    ) -> Result<MpegCall, MpegError> {
        if !Self::supports(import) {
            return Err(MpegError::UnsupportedImport {
                library: import.library.clone(),
                nid: import.nid,
            });
        }
        let args: [u32; 8] = cpu.r[4..12].try_into().unwrap();
        if import.nid == 0x800c44df {
            return self.audio_call(args, memory);
        }
        if matches!(
            import.nid,
            0x0e3c2e9d | 0x740fccd1 | 0x4571cc64 | 0xf0eb1125 | 0xf2930c9c
        ) {
            return self.video_call(import.nid, args, memory);
        }
        if matches!(import.nid, 0x211a057c | 0x67179b1b) {
            return self.ycbcr_descriptor_call(import.nid, args, memory);
        }
        if import.nid == 0x31bd0272 {
            return self.ycbcr_csc(args, memory);
        }
        if import.nid == 0x0558b075 {
            return self.ycbcr_copy(args, memory);
        }
        // An error stops the machine, so a call need not be undone when it fails.
        let result = self.state.invoke(import.nid, args, cpu.r[28], memory, thread)?;
        self.sessions.retain(|(context, channel), _| {
            self.state.contexts.get(context).is_some_and(|ctx| {
                ctx.streams
                    .values()
                    .any(|stream| stream.kind == 0 && stream.channel == u32::from(*channel))
            })
        });
        self.audio_sessions.retain(|(context, channel), _| {
            self.state.contexts.get(context).is_some_and(|ctx| {
                ctx.streams
                    .values()
                    .any(|s| s.kind == 1 && s.channel == u32::from(*channel))
            })
        });
        if matches!(import.nid, 0x500f0429 | 0x707b7629)
            && matches!(result, MpegCall::Return { value: 0 })
        {
            let context = self.state.context_address(args[0], memory).unwrap();
            if import.nid == 0x707b7629 {
                self.reset_audio(context, None)?;
            } else if let Some(stream) = self.state.contexts[&context]
                .streams
                .get(&(args[1] & 0x3fffffff))
                .filter(|s| s.kind == 1)
            {
                self.reset_audio(context, Some(stream.channel as u8))?;
            }
        }
        if matches!(import.nid, 0x500f0429 | 0x707b7629)
            && matches!(result, MpegCall::Return { value: 0 })
        {
            let context = self.state.context_address(args[0], memory).unwrap();
            let channel = if import.nid == 0x500f0429 {
                self.state.contexts[&context]
                    .streams
                    .get(&(args[1] & 0x3fffffff))
                    .filter(|s| s.kind == 0)
                    .map(|s| s.channel as u8)
            } else {
                None
            };
            if import.nid == 0x707b7629 || channel.is_some() {
                self.reset_video(context, channel, true)?;
            }
        }
        Ok(result)
    }
    pub fn complete_callback(
        &mut self,
        token: u64,
        thread: u32,
        result: i32,
        memory: &mut Memory,
    ) -> Result<MpegCall, MpegError> {
        self.state.complete(token, thread, result, memory)
    }
    /// Whether a continuation still belongs to this exact guest call.
    pub fn callback_pending(&self, token: u64, thread: u32) -> bool {
        self.state
            .pending
            .get(&token)
            .is_some_and(|p| p.action.thread == thread)
    }
    pub fn cancel_thread(&mut self, thread: u32) {
        self.state
            .pending
            .retain(|_, pending| pending.action.thread != thread);
    }
    /// Raw PES inspection/consumption for the next AU-assembly stage. This is
    /// not sceMpegGetAvcAu: PES boundaries need not be picture boundaries.
    pub fn take_pes(
        &mut self,
        mpeg: u32,
        stream_id: u8,
        memory: &Memory,
    ) -> Result<Option<PesPacket>, u32> {
        let address = self.state.context_address(mpeg, memory)?;
        let packet = self
            .state
            .contexts
            .get_mut(&address)
            .unwrap()
            .demux
            .take(stream_id);
        self.state.release(address);
        Ok(packet)
    }
}

impl State {
    /// The extent of the context at `address` (see `Context::size`).
    fn context_size(&self, address: u32) -> u32 {
        self.contexts.get(&address).map_or(CONTEXT_SIZE, |context| context.size)
    }
    fn context_address(&self, handle: u32, memory: &Memory) -> Result<u32, u32> {
        if !pointer(memory, handle, 4) {
            return Err(POINTER);
        }
        let address = memory.read_u32(handle).map_err(|_| POINTER)? & 0x3fffffff;
        self.contexts
            .contains_key(&address)
            .then_some(address)
            .ok_or(NOT_INITIALIZED)
    }
    fn invoke(
        &mut self,
        nid: u32,
        a: [u32; 8],
        gp: u32,
        memory: &mut Memory,
        thread: u32,
    ) -> Result<MpegCall, MpegError> {
        let value = match nid {
            0x682a619b => {
                self.initialized = self.initialized.saturating_add(1);
                0
            }
            0x874624d6 => {
                self.initialized = self.initialized.saturating_sub(1);
                if self.initialized == 0 {
                    self.rings.clear();
                    self.contexts.clear();
                    self.pending.clear();
                }
                0
            }
            0xc132e22f => {
                if a[0] == 0 {
                    CONTEXT_SIZE
                } else {
                    INVALID
                }
            }
            0xd7a29f46 => a[0].wrapping_mul(0x868),
            0x769bebb6 => a[0] / 0x868,
            // The hardware test observes this exact no-write cleanup behavior,
            // including repeated, invalid and NULL descriptors.
            0x13407f13 => 0,
            _ if self.initialized == 0 => NOT_INITIALIZED,
            0x37295ed8 => self.construct(a, gp, memory),
            0xd8c5f121 => self.create(a, memory),
            0x606a4649 => self.delete(a[0], memory),
            0xb5f6dc87 => self.available(a[0], memory),
            0xb240a59e => return self.put(a, thread, memory),
            0x21ff80e4 | 0x611e9e11 => self.query_header(nid, a, memory),
            _ => {
                let context = match self.context_address(a[0], memory) {
                    Ok(context) => context,
                    Err(error) => return Ok(MpegCall::value(error)),
                };
                match nid {
                    0xe1ce83a7 => self.get_atrac_au(context, a, memory)?,
                    0xfe246728 => self.get_avc_au(context, a, memory)?,
                    0x42560f23 => self.register(context, a[1], a[2]),
                    0x9dcfb7ea => {
                        if let Some(stream) = self
                            .contexts
                            .get_mut(&context)
                            .unwrap()
                            .streams
                            .get_mut(&(a[1] & 0x3fff_ffff))
                        {
                            if a[2] > 1 {
                                INVALID
                            } else {
                                stream.skip_copy = a[2] == 1;
                                0
                            }
                        } else {
                            INVALID
                        }
                    }
                    0x591a4aa2 => {
                        if let Some(stream) = self
                            .contexts
                            .get_mut(&context)
                            .unwrap()
                            .streams
                            .remove(&(a[1] & 0x3fffffff))
                        {
                            let stream_id = if stream.kind == 0 {
                                0xe0 + stream.channel as u8
                            } else {
                                0xbd
                            };
                            let ctx = self.contexts.get_mut(&context).unwrap();
                            if stream.kind == 1 {
                                ctx.demux.flush_private(stream.channel as u8);
                            } else {
                                ctx.demux.flush_stream(stream_id);
                            }
                            if stream.kind == 0 {
                                ctx.avc_discontinuity &= !(1u16 << stream.channel);
                                ctx.avc.remove(&(stream.channel as u8));
                                ctx.aus.retain(|_, au| au.channel != stream.channel as u8);
                            } else if stream.kind == 1 {
                                ctx.atrac.remove(&(stream.channel as u8));
                                ctx.audio_aus
                                    .retain(|_, u| u.channel != stream.channel as u8);
                            }
                            self.release(context);
                            0
                        } else {
                            ILLEGAL_STREAM
                        }
                    }
                    0xa780cf7e => {
                        let ctx = self.contexts.get_mut(&context).unwrap();
                        if let Some(id) = (1..=2).find(|id| !ctx.es.contains(id)) {
                            ctx.es.insert(id);
                            id
                        } else {
                            0
                        }
                    }
                    0xceb870b1 => {
                        if self.contexts.get_mut(&context).unwrap().es.remove(&a[1]) {
                            self.contexts.get_mut(&context).unwrap().aus.remove(&a[1]);
                            self.release(context);
                            0
                        } else {
                            INVALID
                        }
                    }
                    0x167afd9e => {
                        if !self.contexts[&context].es.contains(&a[1]) && !pointer(memory, a[1], 1)
                        {
                            POINTER
                        } else {
                            Au {
                                pts: Some(0),
                                dts: Some(0),
                                es_buffer: a[1],
                                size: 0,
                            }
                            .write(memory, a[2])
                            .err()
                            .unwrap_or(0)
                        }
                    }
                    0xf8dcb679 | 0xc02cf6b5 => {
                        if !pointer(memory, a[1], 4) || !pointer(memory, a[2], 4) {
                            POINTER
                        } else {
                            // PCM buffer requirements are an explicit functional
                            // model from PPSSPP's MPEG_PCM_ES_{,OUTPUT_}SIZE,
                            // not a new hardware measurement. This query neither
                            // registers a PCM stream nor advertises GetPcmAu.
                            // NID/three-pointer ABI: PSPSDK src/mpeg/sceMpeg.S.
                            // https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceMpeg.cpp
                            let (es, pcm) = if nid == 0xc02cf6b5 {
                                (320, 320)
                            } else {
                                (0x840, 0x2000)
                            };
                            memory.write_u32(a[1], es).unwrap();
                            memory.write_u32(a[2], pcm).unwrap();
                            0
                        }
                    }
                    0xa11c7026 => {
                        if !pointer(memory, a[1], 8) {
                            POINTER
                        } else {
                            let mode = memory.read_u32(a[1] + 4).unwrap();
                            if mode > 3 && mode != u32::MAX {
                                INVALID
                            } else {
                                self.contexts.get_mut(&context).unwrap().pixel_format =
                                    if mode == u32::MAX { 3 } else { mode };
                                0
                            }
                        }
                    }
                    0x500f0429 => {
                        let stream = self.contexts[&context]
                            .streams
                            .get(&(a[1] & 0x3fffffff))
                            .copied();
                        if let Some(stream) = stream {
                            let stream_id = if stream.kind == 0 {
                                0xe0 + stream.channel as u8
                            } else {
                                0xbd
                            };
                            let ctx = self.contexts.get_mut(&context).unwrap();
                            if stream.kind == 1 {
                                ctx.demux.flush_private(stream.channel as u8);
                            } else {
                                ctx.demux.flush_stream(stream_id);
                            }
                            self.release(context);
                            0
                        } else {
                            ILLEGAL_STREAM
                        }
                    }
                    0x707b7629 => {
                        let ring_id = self.contexts[&context].ring;
                        let ring = &self.rings[&ring_id];
                        self.contexts
                            .get_mut(&context)
                            .unwrap()
                            .demux
                            .reset_at(ring.written * u64::from(PACKET_SIZE));
                        self.release(context);
                        0
                    }
                    _ => return Err(MpegError::Unsupported("MPEG dispatch")),
                }
            }
        };
        Ok(MpegCall::value(value))
    }
    fn construct(&mut self, a: [u32; 8], gp: u32, memory: &mut Memory) -> u32 {
        if !pointer(memory, a[0], RING_SIZE) {
            return POINTER;
        }
        if (a[3] as i32) < (a[1].wrapping_mul(0x868) as i32) {
            return NO_MEMORY;
        }
        let key = a[0] & 0x3fffffff;
        if self
            .rings
            .get(&key)
            .is_some_and(|ring| ring.context.is_some())
            || self
                .pending
                .values()
                .any(|pending| pending.action.ring & 0x3fffffff == key)
        {
            return ALREADY_USED;
        }
        if self.rings.len() == MAX_RINGS && !self.rings.contains_key(&key) {
            return NO_MEMORY;
        }
        let words = [
            a[1],
            0,
            0,
            0,
            PACKET_SIZE,
            a[2],
            a[4],
            a[5],
            a[2].wrapping_add(a[1].wrapping_mul(PACKET_SIZE)),
            0,
            0,
            gp,
        ];
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        memory.load(a[0], &bytes).unwrap();
        self.rings.insert(
            key,
            Ring {
                address: a[0],
                capacity: a[1],
                data: a[2],
                callback: a[4],
                argument: a[5],
                gp,
                context: None,
                written: 0,
                released: 0,
            },
        );
        0
    }
    fn create(&mut self, a: [u32; 8], memory: &mut Memory) -> u32 {
        if !pointer(memory, a[0], 4)
            || !pointer(memory, a[1], a[2] as usize)
            || !pointer(memory, a[3], RING_SIZE)
        {
            return POINTER;
        }
        if a[2] < CONTEXT_SIZE {
            return NO_MEMORY;
        }
        if a[4] == 0 || a[4] > 2048 || a[5] != 0 || a[6] != 0 {
            return INVALID;
        }
        let ring_id = a[3] & 0x3fffffff;
        let Some(ring) = self.rings.get(&ring_id) else {
            return NOT_INITIALIZED;
        };
        if ring.context.is_some() {
            return ALREADY_USED;
        }
        if ring.capacity == 0 || ring.capacity > MAX_ACTIVE_PACKETS {
            return INVALID;
        }
        // Capacity was checked against the constructor's shared ceiling.
        let mut demux = Demux::for_ring(ring.capacity).unwrap();
        let Some(aligned) = a[1].checked_add(63).map(|address| address & !63) else {
            return POINTER;
        };
        let context = aligned & 0x3fffffff;
        if self.contexts.len() == MAX_CONTEXTS {
            return NO_MEMORY;
        }
        if self.contexts.contains_key(&context)
            || ranges_overlap(a[1], a[2], a[0], 4)
            || ranges_overlap(a[1], a[2], a[3], RING_SIZE as u32)
            || ranges_overlap(a[0], 4, a[3], RING_SIZE as u32)
            || (ring.data != 0
                && ranges_overlap(a[1], a[2], ring.data, ring.capacity * PACKET_SIZE))
        {
            return INVALID;
        }
        let size = a[1].wrapping_add(a[2]).wrapping_sub(aligned);
        if self.contexts.iter().any(|(&other, c)| ranges_overlap(context, size, other, c.size)) {
            return ALREADY_USED;
        }
        let mut header = [0u8; 44];
        header[..8].copy_from_slice(b"LIBMPEG\0");
        header[8..12].copy_from_slice(b"001\0");
        for (offset, value) in [
            (12, u32::MAX),
            (16, a[3]),
            (20, ring.data.wrapping_add(ring.capacity * PACKET_SIZE)),
            (24, aligned + 0x740),
            (28, aligned + 0xe80),
            (32, aligned + 0x2c80),
            (40, 99),
        ] {
            header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        memory.load(aligned, &header).unwrap();
        memory.write_u32(a[0], aligned).unwrap();
        memory.write_u32(a[3] + 40, a[0]).unwrap();
        self.rings.get_mut(&ring_id).unwrap().context = Some(context);
        demux.reset_at(self.rings[&ring_id].written * u64::from(PACKET_SIZE));
        self.contexts.insert(
            context,
            Context {
                size: a[1].wrapping_add(a[2]).wrapping_sub(aligned),
                ring: ring_id,
                streams: BTreeMap::new(),
                es: BTreeSet::new(),
                demux,
                pixel_format: 3,
                avc_discontinuity: 0,
                frame_width: a[4],
                avc: BTreeMap::new(),
                aus: BTreeMap::new(),
                stream_end: None,
                starved: 0,
                input_us: self.now_us,
                atrac: BTreeMap::new(),
                audio_aus: BTreeMap::new(),
            },
        );
        0
    }
    fn delete(&mut self, handle: u32, memory: &Memory) -> u32 {
        let context = match self.context_address(handle, memory) {
            Ok(context) => context,
            Err(error) => return error,
        };
        let ctx = self.contexts.remove(&context).unwrap();
        let ring = self.rings.get_mut(&ctx.ring).unwrap();
        ring.context = None;
        ring.released = ring.written;
        self.pending
            .retain(|_, pending| pending.action.ring & 0x3fffffff != ctx.ring);
        0
    }
    /// Whether a context's input has ended: at its stream's length, or, with no length given, starved.
    fn input_ended(&self, address: u32) -> bool {
        let context = &self.contexts[&address];
        // A stream with no length given, or whose file ends short of the length its header gives (Patapon 2's
        // movies are a packet short), ends after STARVED_END requests and STARVED_US without new data.
        let starved = context.starved >= STARVED_END && self.now_us.saturating_sub(context.input_us) >= STARVED_US;
        match context.stream_end {
            Some(end) => self.rings[&context.ring].written * u64::from(PACKET_SIZE) >= end || starved,
            None => starved,
        }
    }
    fn available(&self, address: u32, memory: &Memory) -> u32 {
        let Some(ring) = self.rings.get(&(address & 0x3fffffff)) else {
            return NOT_INITIALIZED;
        };
        if ring.context.is_none() {
            return NOT_INITIALIZED;
        }
        if !pointer(memory, address, RING_SIZE) {
            return POINTER;
        }
        let occupied = memory.read_u32(address + 12).unwrap();
        ring.free().min(ring.capacity.saturating_sub(occupied))
    }
    fn register(&mut self, address: u32, kind: u32, channel: u32) -> u32 {
        if kind > 1 || channel > 15 {
            return ILLEGAL_STREAM;
        }
        let context = self.contexts.get_mut(&address).unwrap();
        let handle = address + if kind == 0 { 0x12c0 } else { 0x1700 } + channel * 0x40;
        if context.streams.contains_key(&handle) {
            return ALREADY_USED;
        }
        // This is a new logical registration, even when the native channel
        // handle address is reused. Only its own future flush may seek.
        if kind == 0 {
            context.avc_discontinuity &= !(1u16 << channel);
        }
        context.streams.insert(
            handle,
            Stream {
                kind,
                channel,
                skip_copy: false,
            },
        );
        handle
    }
    fn query_header(&mut self, nid: u32, a: [u32; 8], memory: &mut Memory) -> u32 {
        let (header, output, field) = if nid == 0x21ff80e4 {
            if let Err(error) = self.context_address(a[0], memory) {
                return error;
            }
            (a[1], a[2], 8)
        } else {
            (a[0], a[1], 12)
        };
        if !pointer(memory, header, 16) || !pointer(memory, output, 4) {
            return POINTER;
        }
        let bytes = memory.read_copy(header, 16).unwrap();
        if &bytes[..4] != b"PSMF" {
            return INVALID;
        }
        if !matches!(&bytes[4..8], b"0012" | b"0013" | b"0014" | b"0015") {
            return 0x80610002;
        }
        let offset = u32::from_be_bytes(bytes[8..12].try_into().unwrap());
        let size = u32::from_be_bytes(bytes[12..16].try_into().unwrap());
        if offset < PACKET_SIZE
            || offset % PACKET_SIZE != 0
            || size % PACKET_SIZE != 0
            || offset.checked_add(size).is_none()
        {
            return INVALID;
        }
        if field == 8 {
            let context = self.context_address(a[0], memory).unwrap();
            let ring = self.contexts[&context].ring;
            self.contexts.get_mut(&context).unwrap().stream_end =
                Some(self.rings[&ring].written * u64::from(PACKET_SIZE) + u64::from(size));
        }
        memory
            .write_u32(output, if field == 8 { offset } else { size })
            .unwrap();
        0
    }
    fn put(&mut self, a: [u32; 8], thread: u32, memory: &Memory) -> Result<MpegCall, MpegError> {
        let free = self.available(a[0], memory);
        if free & 0x80000000 != 0 {
            return Ok(MpegCall::value(free));
        }
        if self.pending.values().any(|pending| {
            pending.action.thread == thread || pending.action.ring & 0x3fffffff == a[0] & 0x3fffffff
        }) {
            return Ok(MpegCall::value(ALREADY_USED));
        }
        if (a[1] as i32) < 0 || (a[2] as i32) < 0 {
            return Ok(MpegCall::value(INVALID));
        }
        let wanted = a[1].min(a[2]).min(free);
        if wanted == 0 {
            return Ok(MpegCall::value(0));
        }
        let ring_id = a[0] & 0x3fffffff;
        let action = self.action(ring_id, thread, wanted, memory)?;
        self.pending.insert(
            action.token,
            Pending {
                action,
                remaining: wanted,
                accepted: 0,
            },
        );
        Ok(MpegCall::GuestCallback(action))
    }
    fn action(
        &mut self,
        ring_id: u32,
        thread: u32,
        remaining: u32,
        memory: &Memory,
    ) -> Result<GuestCallback, MpegError> {
        let ring = &self.rings[&ring_id];
        let position = (ring.written % u64::from(ring.capacity)) as u32;
        let count = remaining.min(ring.capacity - position).min(ring.free());
        let data = ring
            .data
            .checked_add(position * PACKET_SIZE)
            .ok_or(MpegError::Callback("ring address overflow"))?;
        if count == 0
            || !pointer(memory, ring.callback, 4)
            || ring.data == 0
            || memory
                .check_range(data, (count * PACKET_SIZE) as usize)
                .is_err()
        {
            return Err(MpegError::Callback("unmapped callback or packet span"));
        }
        self.next_token = self
            .next_token
            .checked_add(1)
            .ok_or(MpegError::Callback("token exhaustion"))?;
        self.callbacks_requested = self.callbacks_requested.wrapping_add(1);
        Ok(GuestCallback {
            token: self.next_token,
            thread,
            ring: ring.address,
            entry: ring.callback,
            gp: ring.gp,
            args: [data, count, ring.argument],
        })
    }
    fn complete(
        &mut self,
        token: u64,
        thread: u32,
        result: i32,
        memory: &mut Memory,
    ) -> Result<MpegCall, MpegError> {
        let pending = self
            .pending
            .get(&token)
            .cloned()
            .ok_or(MpegError::Callback("stale token"))?;
        if pending.action.thread != thread {
            return Err(MpegError::Callback("wrong caller thread"));
        }
        if result < 0 {
            if pending.accepted != 0 {
                return Err(MpegError::Unsupported(
                    "negative callback result after partial submission",
                ));
            }
            self.pending.remove(&token);
            return Ok(MpegCall::value(result as u32));
        }
        let count = result as u32;
        if count > pending.action.args[1] {
            return Err(MpegError::Callback("returned more packets than requested"));
        }
        if count == 0 {
            self.pending.remove(&token);
            return Ok(MpegCall::value(pending.accepted));
        }
        let ring_id = pending.action.ring & 0x3fffffff;
        let ring = &self.rings[&ring_id];
        let context_id = ring.context.ok_or(MpegError::Callback("context deleted"))?;
        if !pointer(memory, ring.address, RING_SIZE) {
            return Err(MpegError::Callback("ring descriptor unmapped"));
        }
        let bytes = memory
            .read_copy(pending.action.args[0], (count * PACKET_SIZE) as usize)
            .map_err(|_| MpegError::Callback("packet data unmapped"))?;
        let demux = &mut self.contexts.get_mut(&context_id).unwrap().demux;
        let before = demux.parsed_packets();
        demux.push(&bytes)?;
        self.pes_parsed = self
            .pes_parsed
            .wrapping_add(demux.parsed_packets().wrapping_sub(before));
        let ring = self.rings.get_mut(&ring_id).unwrap();
        ring.written += u64::from(count);
        let read = memory
            .read_u32(ring.address + 4)
            .unwrap()
            .wrapping_add(count);
        let written = memory
            .read_u32(ring.address + 8)
            .unwrap()
            .wrapping_add(count);
        let descriptor = ring.address;
        self.packets_committed = self.packets_committed.wrapping_add(u64::from(count));
        let context = self.contexts.get_mut(&context_id).unwrap();
        (context.starved, context.input_us) = (0, self.now_us);
        self.pending.remove(&token);
        self.release(context_id);
        let accepted = pending.accepted + count;
        let remaining = pending.remaining - count;
        let call = if remaining == 0 || self.rings[&ring_id].free() == 0 {
            MpegCall::value(accepted)
        } else {
            let action = self.action(ring_id, thread, remaining, memory)?;
            self.pending.insert(
                action.token,
                Pending {
                    action,
                    accepted,
                    remaining,
                },
            );
            MpegCall::GuestCallback(action)
        };
        memory.write_u32(descriptor + 4, read).unwrap();
        memory.write_u32(descriptor + 8, written).unwrap();
        Ok(call)
    }
    fn release(&mut self, context: u32) {
        let ctx = &self.contexts[&context];
        let ring = self.rings.get_mut(&ctx.ring).unwrap();
        let before = ctx
            .avc
            .values()
            .filter_map(|assembler| assembler.release_before())
            .chain(ctx.aus.values().map(|au| au.unit.source_start))
            .chain(ctx.atrac.values().filter_map(|a| a.release_before()))
            .chain(ctx.audio_aus.values().map(|au| au.unit.source_start))
            .chain(std::iter::once(ctx.demux.release_before()))
            .min()
            .unwrap();
        ring.released = ring
            .released
            .max((before / u64::from(PACKET_SIZE)).min(ring.written));
    }
}

fn pointer(memory: &Memory, address: u32, bytes: usize) -> bool {
    address != 0 && address & 3 == 0 && memory.check_range(address, bytes).is_ok()
}
fn ranges_overlap(first: u32, first_len: u32, second: u32, second_len: u32) -> bool {
    let first = u64::from(first & 0x3fffffff);
    let second = u64::from(second & 0x3fffffff);
    first < second + u64::from(second_len) && second < first + u64::from(first_len)
}
