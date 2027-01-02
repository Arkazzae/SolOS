use crate::memory::{LINEAR, Memory};
use nds::cpu::Bus;
use savestate::state;

#[derive(Default)]
pub struct Csnd {
    pub shared: u32,
    pub size: u32,
    pub info: u32,
    channels: [Channel; 32],
}
state!(Csnd {
    shared,
    size,
    info,
    channels
});

#[derive(Default)]
struct Channel {
    active: bool,
    encoding: u8,
    mode: u8,
    timer: u16,
    volume: u32,
    addr: [u32; 2],
    len: [u32; 2],
    block: usize,
    offset: u32,
    phase: u64,
    duty: u8,
}
state!(Channel {
    active,
    encoding,
    mode,
    timer,
    volume,
    addr,
    len,
    block,
    offset,
    phase,
    duty
});

fn virtual_address(addr: u32) -> u32 {
    // CSND works on FCRAM physical addresses.
    addr.wrapping_sub(0x2000_0000).wrapping_add(LINEAR)
}

impl Csnd {
    pub fn valid(&self) -> bool {
        self.size <= 0x10000
            && self.info <= self.size
            && self.channels.iter().all(|c| {
                c.block < 2
                    && c.encoding < 4
                    && c.mode < 4
                    && c.duty < 8
                    && c.phase < 65536 * 48000u64
            })
    }

    pub fn execute(&mut self, mem: &mut Memory, start: u32) -> Result<(), String> {
        let mut offset = start;
        // Bound both the command chain and the shared memory accesses.
        for _ in 0..256 {
            if self.shared == 0 || offset.saturating_add(32) > self.size {
                return Err("invalid CSND command offset".into());
            }
            let p = self.shared + offset;
            let id = mem.read16(p + 2);
            let flags = mem.word(p + 8);
            let arg = mem.word(p + 12);
            let c = &mut self.channels[(flags & 31) as usize];
            match id {
                0 if arg == 0 => *c = Channel::default(),
                0 | 1 => c.active = arg != 0,
                2 => c.encoding = (arg & 3) as u8,
                3 | 10 => {
                    let i = usize::from(id == 3);
                    c.addr[i] = virtual_address(arg);
                    c.len[i] = mem.word(p + 16);
                }
                4 => c.mode = (arg & 3) as u8,
                5 | 6 => {} // interpolation is always nearest-sample
                7 => c.duty = (arg & 7) as u8,
                8 => c.timer = arg as u16,
                9 => c.volume = arg,
                14 | 15 => {
                    *c = Channel {
                        active: flags & 0x4000 != 0,
                        encoding: if id == 15 { 3 } else { (flags >> 12 & 3) as u8 },
                        mode: (flags >> 10 & 3) as u8,
                        timer: (flags >> 16) as u16,
                        volume: arg,
                        addr: [
                            virtual_address(mem.word(p + 20)),
                            virtual_address(mem.word(p + 24)),
                        ],
                        len: [mem.word(p + 28); 2],
                        duty: (mem.word(p + 20) & 7) as u8,
                        ..Channel::default()
                    };
                }
                0x300 if self.info + 24 * 12 <= self.size => {
                    for (i, c) in self.channels[8..].iter().enumerate() {
                        mem.write32(self.shared + self.info + 12 * i as u32, u32::from(c.active));
                    }
                }
                _ => return Err(format!("unsupported CSND command {id:#x}")),
            }
            offset = mem.read16(p) as u32;
            if offset == 0xffff {
                mem.write8(self.shared + start + 4, 1);
                return Ok(());
            }
        }
        Err("CSND command chain did not terminate".into())
    }

    pub fn mix(&mut self, mem: &Memory, out: &mut [i16]) {
        let mut mix = [0i32; 1600];
        for c in &mut self.channels {
            if !c.active || c.encoding == 2 {
                continue;
            }
            let period = u64::from(c.timer.max(0x42)) * 48000;
            for lr in mix.chunks_exact_mut(2) {
                let v = if c.encoding == 3 {
                    if c.offset & 7 < (c.duty as u32 + 1) & 7 {
                        32767
                    } else {
                        -32768
                    }
                } else {
                    if c.offset >= c.len[c.block] {
                        if !matches!(c.mode, 1 | 3) || c.len[1] == 0 {
                            c.active = false;
                            break;
                        }
                        c.offset = (c.offset - c.len[c.block]) % c.len[1];
                        c.block = 1;
                    }
                    let addr = c.addr[c.block].wrapping_add(c.offset);
                    if c.encoding == 0 {
                        (mem.byte(addr) as i8 as i32) << 8
                    } else {
                        i16::from_le_bytes(mem.read(addr)) as i32
                    }
                };
                lr[0] += (v * (c.volume as u16 as i32)) >> 15;
                lr[1] += (v * ((c.volume >> 16) as i32)) >> 15;
                c.phase += 0x03fe_c3fc;
                let step = (c.phase / period) as u32;
                c.phase %= period;
                c.offset = c.offset.wrapping_add(step << u32::from(c.encoding == 1));
            }
        }
        for (sample, v) in out.iter_mut().zip(mix) {
            *sample = v.clamp(-32768, 32767) as i16;
        }
    }
}
