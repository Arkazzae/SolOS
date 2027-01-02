//! Single-threaded Horizon userland services. Service handles are local to
//! this virtual process. Guest pointers never escape the emulated address space.

use crate::csnd::Csnd;
use crate::gsp::Gsp;
use crate::hid::Hid;
use crate::loader::ENTRY;
use crate::memory::{HEAP, LINEAR, Memory, STACK, TLS};
use nds::cpu::{Bus, Cpu};
use savestate::state;

const SRV: u32 = 1;
const HID: u32 = 2;
const GSP: u32 = 3;
const CSND: u32 = 4;
const HID_MEM: u32 = 5;
const GSP_MEM: u32 = 6;
const CSND_MEM: u32 = 7;
const CSND_MUTEX: u32 = 8;
const HID_EVENT: u32 = 9;
const FIRST_EVENT: u32 = 16;
const IPC: u32 = TLS + 0x80;
const ERROR: u32 = 0xd8e0_07f7;
const TIMEOUT: u32 = 0x0940_1bfe;
pub const CLOCK: u64 = 268_123_480;

#[derive(Default)]
pub struct Kernel {
    pub hid: Hid,
    pub gsp: Gsp,
    pub csnd: Csnd,
    pub frame: u64,
    pub exited: bool,
    wake: u64,
    wait_end: Option<u64>,
    heap_end: u32,
    linear_end: u32,
    handles: u64,
    signals: u64,
    sticky: u64,
}
state!(Kernel {
    hid,
    gsp,
    csnd,
    frame,
    exited,
    wake,
    wait_end,
    heap_end,
    linear_end,
    handles,
    signals,
    sticky
});

fn shared_address(addr: u32) -> bool {
    (HEAP..=LINEAR - 0x10000).contains(&addr) && addr & 0xfff == 0
}

fn frames(lo: u32, hi: u32) -> u64 {
    let ns = lo as u64 | (hi as u64) << 32;
    if (ns as i64) < 0 {
        return 1;
    }
    (ns / 1_000_000_000) * 60 + (ns % 1_000_000_000 * 60).div_ceil(1_000_000_000)
}

impl Kernel {
    pub fn new() -> Self {
        Self {
            hid: Hid::new(),
            heap_end: HEAP,
            linear_end: LINEAR,
            handles: (1 << FIRST_EVENT) - 1,
            signals: 1 << CSND_MUTEX,
            sticky: 1 << CSND_MUTEX,
            ..Self::default()
        }
    }

    pub fn valid(&self) -> bool {
        [self.hid.shared, self.gsp.shared, self.csnd.shared]
            .into_iter()
            .all(|a| a == 0 || shared_address(a))
            && self.gsp.valid()
            && self.hid.valid()
            && self.csnd.valid()
            && (HEAP..STACK).contains(&self.heap_end)
            && (LINEAR..=LINEAR + 0x400_0000).contains(&self.linear_end)
            && self.heap_end & 4095 == 0
            && self.linear_end & 4095 == 0
    }

    pub fn ticks(&self) -> u64 {
        (self.frame / 60).wrapping_mul(CLOCK) + (self.frame % 60) * CLOCK / 60
    }

    pub fn begin(&mut self, mem: &mut Memory, pad: u32) -> bool {
        self.hid.sample(pad);
        self.hid.publish(mem, self.frame, self.ticks());
        self.signal(HID_EVENT);
        self.signal(HID_EVENT + 1);
        !self.exited && self.frame >= self.wake
    }

    pub fn finish(&mut self, mem: &mut Memory) {
        self.gsp.vblank(mem);
        if self.gsp.shared != 0 {
            self.signal(self.gsp.event);
        }
        self.frame = self.frame.wrapping_add(1);
    }

    fn signal(&mut self, handle: u32) {
        if (1..64).contains(&handle) {
            self.signals |= self.handles & (1 << handle);
        }
    }

    // One thread. Re-enter a blocking SVC on the next slice with the original
    // arguments if no waited object has signalled. Zero-time probes never yield.
    fn wait(&mut self, cpu: &mut Cpu, mem: &Memory, many: bool) -> bool {
        let thumb = cpu.thumb();
        let r = &mut cpu.r;
        let (count, lo, hi) = if many {
            (r[2], r[0], r[4])
        } else {
            (1, r[2], r[3])
        };
        if !(1..=64).contains(&count) {
            r[0] = ERROR;
            return false;
        }
        let mut index = None;
        let mut consume = 0;
        for i in 0..count {
            let h = if many {
                mem.word(r[1].wrapping_add(4 * i))
            } else {
                r[0]
            };
            if h < 64 && self.signals & (1 << h) != 0 {
                consume |= 1 << h;
                index = Some(i);
                if !many || r[3] == 0 {
                    break;
                }
            } else if many && r[3] != 0 {
                index = None;
                break;
            }
        }
        if let Some(i) = index {
            self.signals &= !(consume & !self.sticky);
            r[0] = 0;
            if many {
                r[1] = i;
            }
        } else {
            let until = self.wait_end.get_or_insert_with(|| {
                if hi >> 31 != 0 {
                    u64::MAX
                } else {
                    self.frame.saturating_add(frames(lo, hi))
                }
            });
            if self.frame < *until {
                r[15] -= if thumb { 2 } else { 4 };
                return true;
            }
            r[0] = TIMEOUT;
        }
        self.wait_end = None;
        false
    }

    /// Returns true to end this CPU slice.
    pub fn svc(
        &mut self,
        n: u8,
        cpu: &mut Cpu,
        mem: &mut Memory,
        tick: u64,
        budget: &mut usize,
    ) -> Result<bool, String> {
        if matches!(n, 0x24 | 0x25) {
            return Ok(self.wait(cpu, mem, n == 0x25));
        }
        let r = &mut cpu.r;
        let arg = r[0];
        r[0] = 0;
        match n {
            0x01 => {
                let linear = arg & 0x10000 != 0;
                let end = if linear {
                    &mut self.linear_end
                } else {
                    &mut self.heap_end
                };
                let floor = if linear { LINEAR } else { HEAP };
                let limit = if linear {
                    LINEAR + 0x400_0000
                } else {
                    STACK - 0x10_0000
                };
                let a = if r[1] == 0 { *end } else { r[1] };
                let size = r[3];
                if a < floor || a.saturating_add(size) > limit || (a | size) & 4095 != 0 {
                    r[0] = ERROR;
                } else {
                    match arg & 0xff {
                        1 if size as usize <= *budget => {
                            *budget -= size as usize;
                            mem.release(a, size);
                            if a + size == *end {
                                *end = a;
                            }
                        }
                        3 => *end = (*end).max(a + size),
                        _ => r[0] = ERROR,
                    }
                    r[1] = a;
                }
            }
            0x02 => {
                let p = &mem.program;
                let a = r[2];
                let mut last = 0;
                for (start, end, perm, state) in [
                    (ENTRY, p.code_end, 5, 8),
                    (p.code_end, p.rw_start, 1, 8),
                    (p.rw_start, p.end, 3, 9),
                    (HEAP, self.heap_end, 3, 5),
                    (STACK - 0x10_0000, STACK, 3, 5),
                    (LINEAR, self.linear_end, 3, 10),
                    (0x1f00_0000, 0x1f60_0000, 3, 11),
                    (0x1ff8_0000, 0x1ff8_4000, 1, 11),
                    (0x4000_0000, u32::MAX, 0, 0),
                ] {
                    if a < start {
                        r[1..6].copy_from_slice(&[last, start - last, 0, 0, 0]);
                        break;
                    }
                    if a < end {
                        r[1..6].copy_from_slice(&[start, end - start, perm, state, 0]);
                        break;
                    }
                    last = end;
                }
            }
            0x03 | 0x09 => {
                self.exited = true;
                return Ok(true);
            }
            0x0a => {
                self.wake = self.frame.saturating_add(frames(arg, r[1]).max(1));
                return Ok(true);
            }
            0x0b => r[1] = 0x30,
            0x0c | 0x11 | 0x3d => {}
            0x13 | 0x17 | 0x21 => {
                let h = self.handles.trailing_ones();
                if h == 64 {
                    r[0] = ERROR;
                } else {
                    self.handles |= 1 << h;
                    if n == 0x13 || (n == 0x17 && r[1] == 1) {
                        self.sticky |= 1 << h;
                    }
                    if n == 0x13 {
                        self.signal(h);
                    }
                    r[1] = h;
                }
            }
            0x14 | 0x18 => self.signal(arg),
            0x19 if arg < 64 => self.signals &= !(1 << arg),
            0x1f | 0x20 => {
                let a = if n == 0x20 { 0 } else { r[1] };
                if n == 0x1f && !shared_address(a) {
                    r[0] = ERROR;
                } else {
                    match arg {
                        HID_MEM => {
                            self.hid.shared = a;
                            self.hid.publish(mem, self.frame, self.ticks());
                        }
                        GSP_MEM => self.gsp.shared = a,
                        CSND_MEM => self.csnd.shared = a,
                        _ => r[0] = ERROR,
                    }
                }
            }
            0x23 => {
                if (FIRST_EVENT..64).contains(&arg) {
                    self.handles &= !(1 << arg);
                    self.signals &= !(1 << arg);
                    self.sticky &= !(1 << arg);
                }
            }
            0x27 => r[1] = if r[1] == 0xffff_8000 { 14 } else { r[1] },
            0x28 => {
                r[0] = tick as u32;
                r[1] = (tick >> 32) as u32;
            }
            0x2a | 0x2b => {
                let kind = if n == 0x2a { r[1] } else { r[2] };
                r[1] = match (n, kind) {
                    (0x2b, 2) | (0x2a, 0) => {
                        mem.program.end - ENTRY
                            + (self.heap_end - HEAP)
                            + (self.linear_end - LINEAR)
                    }
                    (0x2b, 20) => 0x0c00_0000,
                    _ => 0,
                };
                r[2] = 0;
            }
            0x2d if &mem.read::<4>(r[1]) == b"srv:" => r[1] = SRV,
            0x2d => r[0] = ERROR,
            0x32 => self.request(arg, mem, budget)?,
            0x35..=0x37 => r[1] = 1,
            0x38 => r[1] = 15,
            0x39 | 0x3a if r[3] <= 10 => {
                for i in 0..r[3] {
                    let v: u64 = if n == 0x39 {
                        64 << 20
                    } else {
                        (mem.program.end - ENTRY) as u64
                    };
                    mem.write(r[1].wrapping_add(8 * i), &v.to_le_bytes());
                }
            }
            0x3c => return Err(format!("homebrew called svcBreak({arg:#x})")),
            _ => return Err(format!("unsupported ARM11 SVC {n:#04x} at {:#010x}", r[15])),
        }
        Ok(false)
    }

    fn request(&mut self, h: u32, mem: &mut Memory, budget: &mut usize) -> Result<(), String> {
        let cmd = mem.word(IPC) >> 16;
        let a = mem.word(IPC + 4);
        let mut reply = [0u32; 9];
        let mut shape = 0x40; // one normal output, the result
        match (h, cmd) {
            (SRV, 1) => {} // RegisterClient
            (SRV, 5) => {
                let name = mem.read::<8>(IPC + 4);
                let len = mem.word(IPC + 12) as usize;
                reply[3] = match name.get(..len) {
                    Some(b"hid:USER" | b"hid:SPVR") => HID,
                    Some(b"gsp::Gpu") => GSP,
                    Some(b"csnd:SND") => CSND,
                    _ => {
                        reply[1] = ERROR;
                        0
                    }
                };
                shape = 0x42;
            }
            (HID, 10) => {
                shape = 0x47;
                reply[2] = 5 << 26;
                reply[3] = HID_MEM;
                for i in 0..5 {
                    reply[4 + i] = HID_EVENT + i as u32;
                }
            }
            (GSP, 5) => {
                if !self.gsp.swap(mem, a, IPC + 8) {
                    reply[1] = ERROR;
                }
            }
            (GSP, 0x0b) => self.gsp.black = a != 0,
            (GSP, 0x0c) => {
                self.gsp.trigger(mem, budget)?;
                self.signal(self.gsp.event);
            }
            (GSP, 0x13) => {
                self.gsp.event = mem.word(IPC + 12);
                shape = 0x82;
                reply[4] = GSP_MEM;
            }
            (GSP, 0x14) => self.gsp.event = 0,
            (GSP, 8 | 9 | 0x15..=0x17 | 0x1f) => {} // cache operations and single-client rights
            (CSND, 1) if (32..=0x10000).contains(&a) && mem.word(IPC + 12) <= a => {
                self.csnd.size = a;
                self.csnd.info = mem.word(IPC + 12);
                shape = 0x43;
                reply[2] = 1 << 26;
                reply[3] = CSND_MUTEX;
                reply[4] = CSND_MEM;
            }
            (CSND, 2 | 12) => self.csnd = Csnd::default(),
            (CSND, 3) => self.csnd.execute(mem, a)?,
            (CSND, 5) => {
                shape = 0x80;
                reply[2] = 0xffff_ff00;
            }
            (CSND, 6 | 9..=11) => {}
            _ => reply[1] = ERROR,
        }
        reply[0] = cmd << 16 | shape;
        mem.write_words(IPC, &reply[..1 + ((shape >> 6) + (shape & 63)) as usize]);
        Ok(())
    }
}
