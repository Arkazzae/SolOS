// The MCPX voice processor through the guest's MMIO interface.
use std::collections::BTreeMap;
use xbox::apu::{self, Apu, Error, MMIO_BASE as BASE, reg};

const VP: u32 = BASE + 0x20000;
const HANDLE: u32 = 64;
const VOICE: u32 = 0x10000 + HANDLE * 128;
const NOTIFY: u32 = 0x20000 + 32 + HANDLE * 64 + 12;
const PCM16: u32 = 0x5000_0000;

#[derive(Default)]
struct Ram(BTreeMap<u32, u32>);

impl apu::Ram for Ram {
    fn read32(&mut self, at: u32) -> Result<u32, Error> {
        assert_eq!(at & 3, 0);
        Ok(self.0.get(&at).copied().unwrap_or_default())
    }
    fn write32(&mut self, at: u32, value: u32) -> Result<(), Error> {
        assert_eq!(at & 3, 0);
        self.0.insert(at, value);
        Ok(())
    }
}

struct Rig {
    apu: Apu,
    ram: Ram,
    frames: u64,
}

impl Rig {
    fn new(fmt: u32) -> Self {
        let mut apu = Apu::new();
        let mut ram = Ram::default();
        for (reg, value) in [
            (reg::VPVADDR, 0x10000),
            (reg::FENADDR, 0x20000),
            (reg::VPSGEADDR, 0x30000),
            (reg::VPSSLADDR, 0x40000),
            (0x2054, 0xffff),
            (reg::IEN, 0x51),
            (reg::SECTL, 8),
        ] {
            apu.write32(BASE + reg, value, &mut ram).unwrap();
        }
        let mut rig = Self {
            apu,
            ram,
            frames: 0,
        };
        // Six unused sends muted. Send 0 to mix bin 0, send 1 to bin 1.
        for (method, value) in [
            (0x2f8, HANDLE),
            (0x300, 1 << 5),
            (0x304, fmt),
            (0x360, 0xf000f),
            (0x364, u32::MAX),
            (0x368, u32::MAX),
            (0x804, 0),
            (0x808, 0x50000),
            (0x120, 0x1ffff),
        ] {
            rig.write(method, value);
        }
        rig
    }
    fn write(&mut self, method: u32, value: u32) {
        self.apu.write32(VP + method, value, &mut self.ram).unwrap();
    }
    fn step(&mut self) {
        self.frames += 1;
        self.apu
            .advance((self.frames * 10000000).div_ceil(1500), &mut self.ram)
            .unwrap();
    }
    fn word(&self, at: u32) -> u32 {
        self.ram.0.get(&at).copied().unwrap_or_default()
    }
    fn cursor(&self) -> u32 {
        self.word(VOICE + 0x58) & 0xffffff
    }
}

#[test]
fn stereo_buffer_includes_last_sample_then_notifies_and_raises_irq() {
    let mut r = Rig::new(0x5801_0000);
    r.ram.0.insert(NOTIFY, 0x8000_1234);
    r.ram.0.insert(0x50000, 0x8000_7fff);
    r.ram.0.insert(0x50004, 0xfffe_0001);
    r.write(0x3dc, 1);
    r.write(0x124, HANDLE);
    assert_eq!(r.apu.next_event(), Some(6667));
    r.step();
    assert_eq!(&r.apu.gp.x[0x1400..0x1403], &[0x7fff00, 0x100, 0]);
    assert_eq!(&r.apu.gp.x[0x1420..0x1423], &[0x800000, 0xfffe00, 0]);
    assert_eq!(r.cursor(), 1);
    assert_eq!(r.word(VOICE + 0x54) & (1 << 21), 0);
    assert!(r.apu.active_voices.is_empty());
    assert_eq!(r.word(NOTIFY), 0x0101_1234);
    assert_eq!(r.apu.read32(BASE + reg::ISTS), Ok(0x61));
    r.apu.write32(BASE + reg::ISTS, 0x40, &mut r.ram).unwrap();
    assert_eq!(r.apu.read32(BASE + reg::ISTS), Ok(0x20));
    assert!(!r.apu.irq());
}

#[test]
fn looping_half_rate_buffer_pauses_locks_wraps_and_releases() {
    let mut r = Rig::new(PCM16 | (1 << 25));
    r.write(0x37c, 0xf0000000);
    r.write(0x3dc, 23);
    r.write(0x3a4, 4);
    r.write(0x124, HANDLE);
    r.step();
    assert_eq!(r.cursor(), 16);
    r.write(0x140, HANDLE | (1 << 18));
    r.step();
    r.write(0x140, HANDLE);
    r.write(0x2fc, 1);
    r.step();
    assert_eq!(r.cursor(), 16);
    r.write(0x2fc, 0);
    r.step();
    assert_eq!(r.cursor(), 12);
    assert!(!r.apu.irq());
    r.write(0x12c, HANDLE);
    r.step();
    assert!(r.apu.irq());
    assert!(r.apu.active_voices.is_empty());
}

#[test]
fn pcm_sample_can_span_discontiguous_pages() {
    let mut r = Rig::new(PCM16);
    r.write(0x804, 1);
    r.write(0x808, 0x90000);
    r.write(0x3a0, 4095);
    r.ram.0.insert(0x50ffc, 0xff00_0000);
    r.ram.0.insert(0x90000, 0x7f);
    r.write(0x124, HANDLE);
    r.step();
    assert_eq!(r.apu.gp.x[0x1400], 0x7fff00);
}

#[test]
fn alternating_ssl_lists_notify_once_and_wait_for_refill() {
    let mut r = Rig::new(PCM16 | (1 << 24) | (1 << 23));
    for (i, len) in [2, 3, 28].into_iter().enumerate() {
        let base = 0x60000 + 100 * i as u32;
        r.write(0x600 + 8 * i as u32, base);
        r.write(0x604 + 8 * i as u32, 0x10000 | len);
        r.ram.0.insert(base, 1 + i as u32);
    }
    r.write(0x320, 2);
    r.write(0x35c, 0x201);
    r.write(0x124, HANDLE);
    r.step();
    assert_eq!(r.cursor(), 27);
    assert_eq!(r.apu.gp.x[0x1400], 0x100);
    assert_eq!(r.apu.gp.x[0x1402], 0x200);
    assert_eq!(r.apu.gp.x[0x1405], 0x300);
    assert_eq!(r.word(NOTIFY), 0x01010000);
    assert_eq!(r.word(NOTIFY + 16), 0);
    r.step();
    assert_eq!(r.word(NOTIFY + 16), 0x01010000);
    assert_eq!(r.cursor(), 0);
    r.apu.write32(BASE + reg::ISTS, 0x60, &mut r.ram).unwrap();
    r.step();
    assert!(!r.apu.irq());
    assert!(r.apu.active_voices.contains(&HANDLE));
    r.write(0x320, 1);
    r.step();
    assert!(r.apu.irq());
    assert_eq!(r.apu.gp.x[0x1400], 0x100);
}

#[test]
fn xbox_adpcm_uses_a_fresh_predictor_every_64_samples() {
    let mut r = Rig::new(0xa000_0000);
    r.ram.0.insert(0x50000, 10);
    // Initial step 7, code 7 adds 7 + 3 + 1 + 0. Next code 15
    // subtracts 16 + 8 + 4 + 2.
    r.ram.0.insert(0x50004, 0xf7);
    r.ram.0.insert(0x50024, 50);
    r.write(0x3dc, 64);
    r.write(0x124, HANDLE);
    r.step();
    assert_eq!(&r.apu.gp.x[0x1400..0x1403], &[0xa00, 0x1500, 0xfff700]);
    r.step();
    assert_eq!(r.cursor(), 64);
    assert!(!r.apu.irq());
    r.step();
    assert_eq!(r.apu.gp.x[0x1400], 50 << 8);
    assert!(r.apu.irq());
}

#[test]
fn encode_fifo_monitor_retains_stereo_and_leaves_dma_bytes_intact() {
    use xbox::apu_dsp::{self, DspIo, Memories, Windows};
    use xbox::dsp56300::Mapping;
    let mut ram = Ram::default();
    ram.0.insert(0x10000, 0x50000);
    let mut fifo = [[0, 0x400, 0x3fc]];
    let mut windows = Windows {
        scratch_table: 0,
        scratch_entries: 0,
        fifo_table: 0x10000,
        fifo_entries: 0,
        output_fifos: &mut fifo,
        wrap_past_end: true,
    };
    let mut x = [0; 0xc00];
    let mut dsp = Memories {
        x: &mut x,
        y: &mut [],
        p: &mut [],
        mapping: Mapping::Linear,
    };
    // Stereo 16-bit, 256 sample frames. First word at the end of the ring.
    dsp.x[..7].copy_from_slice(&[0x4000, 0x403, 0x1001, 0x100, 0, 0, 0]);
    dsp.x[0x100] = 0x127800;
    dsp.x[0x200] = 0xffff00;
    dsp.x[0x201] = 0x800000;
    let mut io = DspIo::new();
    io.write(apu_dsp::DMA_NEXT_BLOCK, 0).unwrap();
    io.write(apu_dsp::DMA_CONTROL, 1).unwrap();
    for _ in 0..=apu_dsp::DMA_START_INSTRUCTIONS {
        apu_dsp::run(&mut io, &mut dsp, &mut windows, &mut ram).unwrap();
    }
    assert_eq!(io.pcm_samples, 512);
    assert_eq!(io.pcm_nonzero_samples, 3);
    assert_eq!(&io.pcm[..4], &[0x1278, -1, 0, -32768]);
    assert_eq!(ram.0[&0x503fc], 0xffff1278);
    assert_eq!(ram.0[&0x50000], 0x80000000);
}

#[test]
fn idle_voice_trap_stops_processing_until_the_guest_unlinks_it() {
    let mut r = Rig::new(PCM16);
    r.apu.write32(BASE + 0x1504, 0x8000, &mut r.ram).unwrap();
    r.write(0x124, HANDLE);
    r.step();
    r.apu.write32(BASE + reg::ISTS, 0x60, &mut r.ram).unwrap();
    r.step();
    assert_eq!(r.apu.read32(BASE + reg::FEDECMETH), Ok(0x8000));
    assert_eq!(r.apu.read32(BASE + reg::FEDECPARAM), Ok(HANDLE));
    assert_eq!(r.apu.read32(BASE + reg::FECTL), Ok(0xfe0));
    assert_eq!(r.apu.read32(BASE + reg::ISTS), Ok(0x11));
    assert_eq!(r.apu.next_event(), None);
    for (reg, value) in [(0x2054, 0xffff), (reg::FECTL, 0), (reg::ISTS, 0x10)] {
        r.apu.write32(BASE + reg, value, &mut r.ram).unwrap();
    }
    r.step();
    assert!(!r.apu.irq());
}

#[test]
fn stream_pitch_carries_across_segments_without_repeating_the_last_list() {
    let mut r = Rig::new(PCM16 | (1 << 24));
    for (i, len) in [1, 1, 1, 5].into_iter().enumerate() {
        let base = 0x60000 + 100 * i as u32;
        r.write(0x600 + 8 * i as u32, base);
        r.write(0x604 + 8 * i as u32, 0x10000 | len);
        r.ram.0.insert(base, 0x0300_0010 + i as u32);
    }
    r.write(0x320, 4);
    r.write(0x37c, 0x20000000);
    r.write(0x124, HANDLE);
    r.step();
    assert_eq!(&r.apu.gp.x[0x1400..0x1403], &[0x1000, 0x30000, 0]);
    assert!(r.apu.active_voices.is_empty());
    assert_eq!(r.word(NOTIFY), 0x01010000);
    assert_eq!(r.word(NOTIFY + 16), 0);
}
