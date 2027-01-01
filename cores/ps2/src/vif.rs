//! Functional VIF0/VIF1 byte-stream decoder, independent of DMA scheduling.
//!
//! References: ps2tek's VIF register/command tables, ps2autotests' captured
//! `dma/vif/{unpack,stcycl,stmod,intstall}.expected`, and PCSX2's VIF unpack
//! implementation as a behavioral cross-check. This is an original Rust
//! implementation; no recompiler or GPL source code is incorporated.
//! <https://github.com/unknownbrackets/ps2autotests/tree/master/tests/dma/vif>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/x86/Vif_UnpackSSE.cpp>
//! <https://psi-rockin.github.io/ps2tek/#vif>
//!
//! Queue capacity is a host-side bound, not the hardware FIFO's cycle model.
//! Unspecified fill input is an explicit error rather than an invented lane
//! value. V3 W follows hardware-tested PCSX2 FIFO alignment observations;
//! it is outside the ISA's guaranteed data fields. DMA/GIF arbitration timing
//! remains the caller's responsibility through `set_gif_busy`.
//! The V3-16 boundary rule follows the hardware observation described in the
//! reference, not a claim of exhaustive FIFO-latch accuracy: that source's
//! long-stream counter expression does not agree with its boundary comment.

use std::collections::VecDeque;

pub const QUEUE_CAPACITY: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Gif(u128),
    /// A byte address in micro memory, or None to resume the current TPC.
    StartMicro {
        address: Option<u32>,
    },
    MaskPath3(bool),
    Irq,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VifError {
    QueueFull {
        queued: usize,
        incoming: usize,
    },
    InvalidRegister(u32),
    InvalidCommand {
        unit: u8,
        code: u32,
        /// The four commands before it, the latest first: what the stream was doing when it went
        /// wrong.
        previous: [u32; 4],
    },
    MemorySize {
        expected: usize,
        data: usize,
        code: usize,
    },
    ReverseFifoUnsupported,
    IndeterminateFillData,
}

impl std::fmt::Display for VifError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VIF error: {self:?}")
    }
}
impl std::error::Error for VifError {}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Unpack {
    format: u8,
    unsigned: bool,
    masked: bool,
    address: u32,
    remaining: u16,
    source_index: u16,
    start_offset: u8,
    cycle: u16,
    cl: u16,
    wl: u16,
    padding: u8,
    source_bytes: u8,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
enum Pending {
    Registers { kind: u8, index: u8 },
    Wait { command: u8, immediate: u16 },
    Mpg { address: u32, remaining: u16 },
    Direct { remaining: u32, high_latency: bool },
    Unpack(Unpack),
    Padding(u8),
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Vif {
    unit: u8,
    queue: VecDeque<u8>,
    pending: Option<Pending>,
    stat: u32,
    err: u32,
    mark: u32,
    cycle: u32,
    mode: u32,
    num: u32,
    mask: u32,
    code: u32,
    itops: u32,
    base: u32,
    ofst: u32,
    tops: u32,
    itop: u32,
    top: u32,
    row: [u32; 4],
    col: [u32; 4],
    previous: [u32; 4],
    command_irq: bool,
    command_kind: u8,
    irq_due: bool,
    stop_after_command: bool,
    stream_offset: u8,
    gif_busy: [bool; 4],
}

impl Vif {
    /// Unit must be 0 or 1, a machine-construction invariant.
    pub fn new(unit: u8) -> Self {
        assert!(unit < 2, "VIF unit must be 0 or 1");
        Self {
            unit,
            queue: VecDeque::new(),
            pending: None,
            stat: 0,
            err: 0,
            mark: 0,
            cycle: 0,
            mode: 0,
            num: 0,
            mask: 0,
            code: 0,
            itops: 0,
            base: 0,
            ofst: 0,
            tops: 0,
            itop: 0,
            top: 0,
            row: [0; 4],
            col: [0; 4],
            previous: [0; 4],
            command_irq: false,
            command_kind: 0,
            irq_due: false,
            stop_after_command: false,
            stream_offset: 0,
            gif_busy: [false; 4],
        }
    }

    pub fn queued_bytes(&self) -> usize {
        self.queue.len()
    }
    pub(crate) fn idle(&self) -> bool {
        self.queue.is_empty() && self.pending.is_none() && !self.irq_due && self.stat & 3 == 0
    }
    /// After a synchronized bus tick, a pending wait cannot be released
    /// until VU completion. GIF status may change on the next XGKICK.
    pub(crate) fn waiting_for_vu(&self) -> bool {
        matches!(
            self.pending,
            Some(Pending::Wait { .. } | Pending::Mpg { .. })
        ) && self.stat & 0x0080_0307 == 6
            && !self.irq_due
    }
    pub fn unit(&self) -> u8 {
        self.unit
    }
    pub fn interrupt_pending(&self) -> bool {
        self.stat & (1 << 11) != 0
    }

    pub fn set_gif_busy(&mut self, path1: bool, path2: bool, path3: bool, path3_image: bool) {
        self.gif_busy = [path1, path2, path3, path3_image];
    }

    pub fn push_word(&mut self, value: u32) -> Result<(), VifError> {
        self.push(&value.to_le_bytes())
    }
    pub fn push_quad(&mut self, value: u128) -> Result<(), VifError> {
        self.push(&value.to_le_bytes())
    }
    fn push(&mut self, bytes: &[u8]) -> Result<(), VifError> {
        if self.queue.len() + bytes.len() > QUEUE_CAPACITY {
            return Err(VifError::QueueFull {
                queued: self.queue.len(),
                incoming: bytes.len(),
            });
        }
        self.queue.extend(bytes);
        Ok(())
    }

    /// Offsets are relative to VIF0 10003800h or VIF1 10003c00h.
    pub fn read_register(&self, offset: u32) -> Result<u32, VifError> {
        Ok(match offset {
            0x00 => {
                self.stat
                    | ((self
                        .queue
                        .len()
                        .div_ceil(16)
                        .min(if self.unit == 0 { 8 } else { 16 }) as u32)
                        << 24)
            }
            0x10 => 0,
            0x20 => self.err,
            0x30 => self.mark,
            0x40 => self.cycle,
            0x50 => self.mode,
            0x60 => self.num & 0xff,
            0x70 => self.mask,
            0x80 => self.code,
            0x90 => self.itops,
            0xa0 => {
                if self.unit == 1 {
                    self.base
                } else {
                    0
                }
            }
            0xb0 => {
                if self.unit == 1 {
                    self.ofst
                } else {
                    0
                }
            }
            0xc0 => {
                if self.unit == 1 {
                    self.tops
                } else {
                    0
                }
            }
            0xd0 => self.itop,
            0xe0 => {
                if self.unit == 1 {
                    self.top
                } else {
                    0
                }
            }
            0x100 | 0x110 | 0x120 | 0x130 => self.row[((offset - 0x100) / 16) as usize],
            0x140 | 0x150 | 0x160 | 0x170 => self.col[((offset - 0x140) / 16) as usize],
            _ => return Err(VifError::InvalidRegister(offset)),
        })
    }

    /// Command/result registers are read-only. MARK writes clear MRK; STAT's
    /// only writable field is VIF1's FIFO direction.
    pub fn write_register(&mut self, offset: u32, value: u32) -> Result<(), VifError> {
        match offset {
            0x00 => {
                if self.unit == 1 {
                    self.stat = self.stat & !(1 << 23) | value & (1 << 23);
                }
            }
            0x10 => {
                if value & 1 != 0 {
                    // A transfer reset preserves command registers and
                    // ROW/COL; Downhill Domination exercises this in PCSX2.
                    self.queue.clear();
                    self.pending = None;
                    self.stat = 0;
                    self.err = 0;
                    self.command_irq = false;
                    self.irq_due = false;
                    self.stop_after_command = false;
                    self.stream_offset = 0;
                }
                if value & 2 != 0 {
                    self.stat |= 1 << 9;
                }
                if value & 4 != 0 {
                    self.stop_after_command = true;
                    if self.pending.is_none() {
                        self.stat |= 1 << 8;
                    }
                }
                if value & 8 != 0 {
                    self.stat &= !0x3f00;
                    self.stop_after_command = false;
                    self.irq_due = false;
                }
            }
            0x20 => self.err = value & 7,
            0x30 => {
                self.mark = value & 0xffff;
                self.stat &= !(1 << 6);
            }
            0x40..=0xe0 if offset & 15 == 0 => {}
            0x100..=0x170 if offset & 15 == 0 => {}
            _ => return Err(VifError::InvalidRegister(offset)),
        }
        Ok(())
    }

    /// Drain until an externally visible effect, an input shortage, or a
    /// real wait/stall. The caller must apply each effect before calling again.
    /// In particular, StartMicro yields before subsequent packet data is read.
    pub fn next(
        &mut self,
        data: &mut [u8],
        micro: &mut [u8],
        vu_running: bool,
    ) -> Result<Option<Effect>, VifError> {
        let size = if self.unit == 0 { 0x1000 } else { 0x4000 };
        if data.len() < size || micro.len() < size {
            return Err(VifError::MemorySize {
                expected: size,
                data: data.len(),
                code: micro.len(),
            });
        }
        if self.irq_due {
            self.irq_due = false;
            return Ok(Some(Effect::Irq));
        }
        if self.stat & (1 << 23) != 0 {
            return Err(VifError::ReverseFifoUnsupported);
        }
        if self.stat & 0x300 != 0 {
            return Ok(None);
        }
        loop {
            if self.stat & (1 << 10) != 0 && self.pending.is_none() {
                // MARK remains executable during an interrupt stall.
                if self.peek_word().map(|word| word >> 24 & 0x7f) != Some(7) {
                    return Ok(None);
                }
            }
            match self.pending {
                Some(Pending::Registers { kind, index }) => {
                    let Some(word) = self.peek_word() else {
                        self.wait_data();
                        return Ok(None);
                    };
                    self.consume(4);
                    match kind {
                        0x20 => self.mask = word,
                        0x30 => self.row[index as usize] = word,
                        0x31 => self.col[index as usize] = word,
                        _ => unreachable!(),
                    }
                    if kind == 0x20 || index == 3 {
                        self.complete();
                    } else {
                        self.pending = Some(Pending::Registers {
                            kind,
                            index: index + 1,
                        });
                    }
                }
                Some(Pending::Wait { command, immediate }) => {
                    let wait_gif = match command {
                        0x11 | 0x15 => self.gif_busy[0] || self.gif_busy[1],
                        0x13 => self.gif_busy[0] || self.gif_busy[1] || self.gif_busy[2],
                        _ => false,
                    };
                    self.stat = self.stat & !0x0f
                        | 2
                        | u32::from(vu_running) << 2
                        | u32::from(wait_gif) << 3;
                    if vu_running || wait_gif {
                        return Ok(None);
                    }
                    if matches!(command, 0x14 | 0x15 | 0x17) {
                        self.itop = self.itops & if self.unit == 0 { 0xff } else { 0x3ff };
                        if self.unit == 1 {
                            self.top = self.tops & 0x3ff;
                            if self.stat & (1 << 7) != 0 {
                                self.tops = self.base;
                                self.stat &= !(1 << 7);
                            } else {
                                self.tops = (self.base + self.ofst) & 0x3ff;
                                self.stat |= 1 << 7;
                            }
                        }
                        let address = if command == 0x17 {
                            None
                        } else {
                            Some((u32::from(immediate) * 8) & (size as u32 - 1))
                        };
                        self.complete();
                        return Ok(Some(Effect::StartMicro { address }));
                    }
                    self.complete();
                }
                Some(Pending::Mpg { address, remaining }) => {
                    if vu_running {
                        self.stat = self.stat & !3 | 2 | 4;
                        return Ok(None);
                    }
                    self.stat &= !4;
                    if self.queue.len() < 8 {
                        self.wait_data();
                        return Ok(None);
                    }
                    for offset in 0..8 {
                        micro[(address as usize + offset) & (size - 1)] = self.queue[offset];
                    }
                    self.consume(8);
                    self.num = u32::from(remaining - 1) & 0xff;
                    if remaining == 1 {
                        self.complete();
                    } else {
                        self.pending = Some(Pending::Mpg {
                            address: (address + 8) & (size as u32 - 1),
                            remaining: remaining - 1,
                        });
                    }
                }
                Some(Pending::Direct {
                    remaining,
                    high_latency,
                }) => {
                    if self.gif_busy[0] || high_latency && self.gif_busy[3] {
                        self.stat = self.stat & !3 | 2 | 8;
                        return Ok(None);
                    }
                    self.stat &= !8;
                    if self.queue.len() < 16 {
                        self.wait_data();
                        return Ok(None);
                    }
                    let bytes = std::array::from_fn(|index| self.queue[index]);
                    self.consume(16);
                    if remaining == 1 {
                        self.complete();
                    } else {
                        self.pending = Some(Pending::Direct {
                            remaining: remaining - 1,
                            high_latency,
                        });
                        self.stat = self.stat & !3 | 3;
                    }
                    return Ok(Some(Effect::Gif(u128::from_le_bytes(bytes))));
                }
                Some(Pending::Unpack(mut unpack)) => {
                    if !self.unpack_one(&mut unpack, data)? {
                        self.wait_data();
                        return Ok(None);
                    }
                    self.num = u32::from(unpack.remaining) & 0xff;
                    if unpack.remaining == 0 {
                        self.pending = Some(Pending::Padding(unpack.padding));
                    } else {
                        self.pending = Some(Pending::Unpack(unpack));
                    }
                }
                Some(Pending::Padding(padding)) => {
                    if self.queue.len() < padding as usize {
                        self.wait_data();
                        return Ok(None);
                    }
                    self.consume(padding as usize);
                    self.complete();
                }
                None => {
                    let Some(word) = self.peek_word() else {
                        self.stat &= !3;
                        return Ok(None);
                    };
                    self.consume(4);
                    self.previous = [
                        self.code,
                        self.previous[0],
                        self.previous[1],
                        self.previous[2],
                    ];
                    self.code = word;
                    self.command_kind = ((word >> 24) & 0x7f) as u8;
                    self.command_irq = word & 0x8000_0000 != 0;
                    self.stat = self.stat & !0x0f | 2;
                    if let Some(effect) = self.decode(word)? {
                        return Ok(Some(effect));
                    }
                }
            }
            if self.irq_due {
                self.irq_due = false;
                return Ok(Some(Effect::Irq));
            }
            if self.stat & 0x300 != 0 {
                return Ok(None);
            }
        }
    }

    fn decode(&mut self, word: u32) -> Result<Option<Effect>, VifError> {
        let command = self.command_kind;
        let immediate = word as u16;
        let count = (word >> 16) as u8;
        let count = if count == 0 { 256 } else { u16::from(count) };
        if self.unit == 0 && matches!(command, 2 | 3 | 6 | 0x11 | 0x13 | 0x15 | 0x50 | 0x51) {
            return self.invalid();
        }
        match command {
            0 => self.complete(),
            1 => {
                self.cycle = u32::from(immediate);
                self.complete();
            }
            2 => {
                self.ofst = u32::from(immediate) & 0x3ff;
                self.tops = self.base;
                self.stat &= !(1 << 7);
                self.complete();
            }
            3 => {
                self.base = u32::from(immediate) & 0x3ff;
                self.complete();
            }
            4 => {
                self.itops = u32::from(immediate) & 0x3ff;
                self.complete();
            }
            5 => {
                self.mode = u32::from(immediate) & 3;
                self.complete();
            }
            6 => {
                self.complete();
                return Ok(Some(Effect::MaskPath3(immediate & 0x8000 != 0)));
            }
            7 => {
                self.mark = u32::from(immediate);
                self.stat |= 1 << 6;
                self.complete();
            }
            0x10 | 0x11 | 0x13 | 0x14 | 0x15 | 0x17 => {
                self.pending = Some(Pending::Wait { command, immediate })
            }
            0x20 | 0x30 | 0x31 => {
                self.pending = Some(Pending::Registers {
                    kind: command,
                    index: 0,
                })
            }
            0x4a => {
                self.num = u32::from(count) & 0xff;
                self.pending = Some(Pending::Mpg {
                    address: (u32::from(immediate) * 8)
                        & if self.unit == 0 { 0xfff } else { 0x3fff },
                    remaining: count,
                });
            }
            0x50 | 0x51 => {
                self.pending = Some(Pending::Direct {
                    remaining: if immediate == 0 {
                        65536
                    } else {
                        u32::from(immediate)
                    },
                    high_latency: command == 0x51,
                })
            }
            0x60..=0x7f => {
                let format = command & 15;
                let source_bytes = match format {
                    0 => 4,
                    1 => 2,
                    2 => 1,
                    4 => 8,
                    5 => 4,
                    6 => 2,
                    8 => 12,
                    9 => 6,
                    10 => 3,
                    12 => 16,
                    13 => 8,
                    14 => 4,
                    15 => 2,
                    _ => return self.invalid(),
                };
                let cl = (self.cycle & 0xff) as u16;
                let wl = ((self.cycle >> 8) & 0xff) as u16;
                let wl = if wl == 0 { 256 } else { wl };
                let source_vectors = if cl < wl {
                    cl * (count / wl) + (count % wl).min(cl)
                } else {
                    count
                };
                let bytes = u32::from(source_vectors) * u32::from(source_bytes);
                let address = (u32::from(immediate & 0x3ff)
                    + if self.unit == 1 && immediate & 0x8000 != 0 {
                        self.tops
                    } else {
                        0
                    })
                    & if self.unit == 0 { 0xff } else { 0x3ff };
                self.num = u32::from(count) & 0xff;
                self.pending = Some(Pending::Unpack(Unpack {
                    format,
                    unsigned: immediate & 0x4000 != 0,
                    masked: command & 0x10 != 0,
                    address,
                    remaining: count,
                    source_index: 0,
                    start_offset: self.stream_offset,
                    cycle: 0,
                    cl,
                    wl,
                    padding: ((4 - (bytes & 3)) & 3) as u8,
                    source_bytes,
                }));
            }
            _ => return self.invalid(),
        }
        Ok(None)
    }

    fn unpack_one(&mut self, unpack: &mut Unpack, data: &mut [u8]) -> Result<bool, VifError> {
        let actions: [u32; 4] = std::array::from_fn(|lane| {
            if unpack.masked {
                self.mask >> (unpack.cycle.min(3) * 8 + lane as u16 * 2) & 3
            } else {
                0
            }
        });
        let fill = unpack.cl < unpack.wl && unpack.cycle >= unpack.cl;
        if fill && unpack.cl == 0 && actions.contains(&0) {
            return Err(VifError::IndeterminateFillData);
        }
        // DATA lanes in a fill cycle sample the next vector at the FIFO
        // head. Leave it there for the next input cycle or VIF command.
        // As with V3 W, wait for the lookahead across DMA boundaries.
        let bytes = if fill && !actions.contains(&0) {
            0
        } else {
            usize::from(unpack.source_bytes)
        };
        if self.queue.len() < bytes {
            return Ok(false);
        }
        let mut values = [0; 4];
        if bytes != 0 {
            if unpack.format == 15 {
                let color = u16::from_le_bytes([self.queue[0], self.queue[1]]);
                values = [
                    u32::from(color & 31) << 3,
                    u32::from(color >> 5 & 31) << 3,
                    u32::from(color >> 10 & 31) << 3,
                    u32::from(color >> 15) << 7,
                ];
            } else {
                let lanes = (unpack.format / 4 + 1) as usize;
                let component_bytes = 4 >> (unpack.format & 3);
                for (lane, value) in values.iter_mut().enumerate().take(lanes) {
                    *value = self.component(
                        lane * component_bytes as usize,
                        component_bytes,
                        unpack.unsigned,
                    );
                }
                match lanes {
                    1 => values = [values[0]; 4],
                    2 => {
                        values[2] = values[0];
                        values[3] = values[1];
                        // Narrow V2 formats repeat XYXY. V2-32 clears the
                        // repeated W for an odd starting input word.
                        if unpack.format == 4 && unpack.start_offset & 4 != 0 {
                            values[3] = 0;
                        }
                    }
                    3 if actions[3] == 0 => {
                        // Hardware-tested observations in PCSX2's
                        // x86/Vif_UnpackSSE.cpp and arm64/Vif_UnpackNEON.cpp.
                        // W taps the next component without consuming it,
                        // except for format-specific FIFO alignment clearing.
                        let read_next = match unpack.format {
                            8 => self.stream_offset & 7 == 0,
                            9 => (self.stream_offset + 6) & 15 != 0,
                            10 => unpack.source_index == 0 && unpack.start_offset & 4 != 0,
                            _ => unreachable!(),
                        };
                        if read_next {
                            if self.queue.len() < bytes + component_bytes as usize {
                                return Ok(false);
                            }
                            values[3] = self.component(bytes, component_bytes, unpack.unsigned);
                        }
                    }
                    _ => {}
                }
            }
        }
        let address = unpack.address as usize * 16;
        let mode = if unpack.format == 15 { 0 } else { self.mode };
        for lane in 0..4 {
            let value = match actions[lane] {
                0 => match mode {
                    1 => values[lane].wrapping_add(self.row[lane]),
                    2 => {
                        self.row[lane] = self.row[lane].wrapping_add(values[lane]);
                        self.row[lane]
                    }
                    3 => {
                        self.row[lane] = values[lane];
                        values[lane]
                    }
                    _ => values[lane],
                },
                1 => self.row[lane],
                2 => self.col[unpack.cycle.min(3) as usize],
                3 => continue,
                _ => unreachable!(),
            };
            data[address + lane * 4..address + lane * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        if !fill {
            self.consume(bytes);
            unpack.source_index += 1;
        }
        unpack.remaining -= 1;
        unpack.address += 1;
        unpack.cycle += 1;
        if unpack.cl >= unpack.wl && unpack.cycle == unpack.wl {
            unpack.address += u32::from(unpack.cl - unpack.wl);
            unpack.cycle = 0;
        } else if unpack.cl < unpack.wl && unpack.cycle == unpack.wl {
            unpack.cycle = 0;
        }
        unpack.address &= if self.unit == 0 { 0xff } else { 0x3ff };
        self.stat = self.stat & !3 | 3;
        Ok(true)
    }

    fn component(&self, offset: usize, bytes: u8, unsigned: bool) -> u32 {
        match bytes {
            1 => {
                if unsigned {
                    u32::from(self.queue[offset])
                } else {
                    self.queue[offset] as i8 as i32 as u32
                }
            }
            2 => {
                let value = u16::from_le_bytes([self.queue[offset], self.queue[offset + 1]]);
                if unsigned {
                    u32::from(value)
                } else {
                    value as i16 as i32 as u32
                }
            }
            _ => u32::from_le_bytes(std::array::from_fn(|index| self.queue[offset + index])),
        }
    }

    fn invalid(&mut self) -> Result<Option<Effect>, VifError> {
        self.pending = None;
        if self.err & 4 != 0 {
            self.complete();
            return Ok(None);
        }
        self.stat |= 1 << 13;
        self.stat |= 1 << 10;
        Err(VifError::InvalidCommand {
            unit: self.unit,
            code: self.code,
            previous: self.previous,
        })
    }
    fn wait_data(&mut self) {
        self.stat = self.stat & !3 | 1;
    }
    fn complete(&mut self) {
        self.pending = None;
        self.num = 0;
        self.stat &= !0x0f;
        if self.command_irq && self.err & 1 == 0 {
            self.stat |= 1 << 11;
            if self.command_kind != 7 {
                self.stat = self.stat & !3 | (1 << 10) | 2;
            }
            self.irq_due = true;
        }
        if self.stop_after_command {
            self.stat |= 1 << 8;
        }
    }
    fn peek_word(&self) -> Option<u32> {
        if self.queue.len() < 4 {
            None
        } else {
            Some(u32::from_le_bytes(std::array::from_fn(|index| {
                self.queue[index]
            })))
        }
    }
    fn consume(&mut self, count: usize) {
        self.queue.drain(..count);
        self.stream_offset = (self.stream_offset + (count & 15) as u8) & 15;
    }
}
