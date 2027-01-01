// The MCPX audio path's registers: the APU's front end, setup engine and
// sample counter, the voice processor's PIO methods writing voice
// structures, the DSP memories, and the AC'97 controller's codec, status and
// DMA boxes running in virtual time.
use std::collections::BTreeMap;
use xbox::aci::{self, Aci, PCM_OUT, SPDIF_OUT};
use xbox::apu::{self, Apu, reg};

#[derive(Default)]
struct Ram(BTreeMap<u32, u32>);

impl Ram {
    fn word(&self, address: u32) -> u32 {
        self.0.get(&address).copied().unwrap_or(0)
    }
}

impl apu::Ram for Ram {
    fn read32(&mut self, address: u32) -> Result<u32, apu::Error> {
        Ok(self.word(address))
    }
    fn write32(&mut self, address: u32, value: u32) -> Result<(), apu::Error> {
        self.0.insert(address, value);
        Ok(())
    }
}

impl aci::Ram for Ram {
    fn read32(&mut self, address: u32) -> Result<u32, aci::Error> {
        Ok(self.word(address))
    }
    fn read16(&mut self, address: u32) -> Result<u16, aci::Error> {
        Ok((self.word(address & !3) >> ((address & 2) * 8)) as u16)
    }
}

const APU: u32 = apu::MMIO_BASE;
const VP: u32 = APU + 0x2_0000;

#[test]
fn apu_registers_store_ists_clears_by_writing_ones_and_unknown_ones_stop() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    assert_eq!(apu.read32(APU + reg::FECTL), Ok(0));
    apu.write32(APU + reg::FECTL, 0x80, &mut ram).unwrap();
    assert_eq!(apu.read32(APU + reg::FECTL), Ok(0x80));
    assert!(!apu.irq());
    assert!(apu.read32(APU + 0x1200).is_err());
    assert!(apu.write32(APU + 0x4_0000, 0, &mut ram).is_err());
    assert!(apu.read32(APU + 0x1102).is_err());
    // FEMEMDATA writes RAM at FEMEMADDR.
    apu.write32(APU + reg::FEMEMADDR, 0x8000, &mut ram).unwrap();
    apu.write32(APU + reg::FEMEMDATA, 0x1234, &mut ram).unwrap();
    assert_eq!(ram.word(0x8000), 0x1234);
}

#[test]
fn the_global_sample_counter_runs_at_48_khz_while_enabled() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    apu.set_time(1_000);
    apu.write32(APU + reg::XGSCNT, 100, &mut ram).unwrap();
    apu.set_time(20_000);
    assert_eq!(apu.read32(APU + reg::XGSCNT), Ok(100));
    // XCNTMODE on: one millisecond is 48 samples.
    apu.write32(APU + reg::SECTL, 0x18, &mut ram).unwrap();
    apu.set_time(30_000);
    assert_eq!(apu.read32(APU + reg::XGSCNT), Ok(148));
    apu.write32(APU + reg::SECTL, 0, &mut ram).unwrap();
    apu.set_time(90_000);
    assert_eq!(apu.read32(APU + reg::XGSCNT), Ok(148));
}

#[test]
fn voice_methods_write_the_current_voice_structure() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    let voices = 0x10_0000;
    apu.write32(APU + reg::VPVADDR, voices, &mut ram).unwrap();
    assert_eq!(apu.read32(VP + 0x10), Ok(0x80));
    // SET_CURRENT_VOICE 2; CFG_FMT; 0x350; TAR_PITCH; BUF_BASE; TAR_HRTF.
    for (method, value) in [
        (0x2f8, 2),
        (0x304, 0x1234_5678),
        (0x350, 7),
        (0x37c, 0xabcd_1111),
        (0x3a0, 0xff12_3456),
        (0x31c, 0xffff),
    ] {
        apu.write32(VP + method, value, &mut ram).unwrap();
    }
    let voice = voices + 2 * 0x80;
    assert_eq!(ram.word(voice + 0x04), 0x1234_5678);
    assert_eq!(ram.word(voice + 0x50), 7);
    assert_eq!(ram.word(voice + 0x7c), 0xabcd_0000);
    assert_eq!(ram.word(voice + 0x20), 0x0012_3456);
    assert_eq!(ram.word(voice + 0x1c), 0xffff);
    assert_eq!(apu.read32(APU + reg::FEDECMETH), Ok(0x31c));
    // An undocumented method stops.
    assert!(apu.write32(VP + 0x10c, 1, &mut ram).is_err());
}

#[test]
fn voice_on_links_the_voice_and_starts_its_envelopes() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    let voices = 0x10_0000;
    apu.write32(APU + reg::VPVADDR, voices, &mut ram).unwrap();
    // The 2D list starts empty (0xffff); voice 0x40 with a 3-unit attack
    // delay on its amplitude envelope.
    apu.write32(APU + 0x2054, 0xffff, &mut ram).unwrap();
    let voice = |v: u32, offset: u32| voices + v * 0x80 + offset;
    ram.0.insert(voice(0x40, 0x08), 3 << 12);
    apu.write32(VP + 0x120, 0x1_ffff, &mut ram).unwrap();
    // VOICE_ON(0x40): EA in delay (1), EF in attack (2).
    apu.write32(VP + 0x124, 0x1200_0040, &mut ram).unwrap();
    assert_eq!(apu.read32(APU + 0x2054), Ok(0x40));
    assert_eq!(ram.word(voice(0x40, 0x7c)) & 0xffff, 0xffff);
    assert_eq!(ram.word(voice(0x40, 0x34)), 48);
    let state = ram.word(voice(0x40, 0x54));
    assert_eq!(state >> 28, 1);
    assert_eq!(state >> 24 & 0xf, 2);
    assert_ne!(state & 1 << 21, 0);
    // Voice 0x41 after its antecedent 0x40.
    apu.write32(VP + 0x120, 0x40, &mut ram).unwrap();
    apu.write32(VP + 0x124, 0x41, &mut ram).unwrap();
    assert_eq!(ram.word(voice(0x40, 0x7c)) & 0xffff, 0x41);
    assert_eq!(ram.word(voice(0x41, 0x7c)) & 0xffff, 0xffff);
    // VOICE_PAUSE with and without the action bit.
    apu.write32(VP + 0x140, 1 << 18 | 0x41, &mut ram).unwrap();
    assert_ne!(ram.word(voice(0x41, 0x54)) & 1 << 18, 0);
    apu.write32(VP + 0x140, 0x41, &mut ram).unwrap();
    assert_eq!(ram.word(voice(0x41, 0x54)) & 1 << 18, 0);
    assert_eq!(apu.active_voices.len(), 2);
}

#[test]
fn dsp_memories_hold_24_bit_words_and_the_reset_register_starts_a_dsp() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    let gp = APU + 0x3_0000;
    apu.write32(gp + 0x10, 0xff12_3456, &mut ram).unwrap();
    assert_eq!(apu.read32(gp + 0x10), Ok(0x12_3456));
    // The mix buffers are X memory from 0x1400; Y at 0x6000, P at 0xa000.
    apu.write32(gp + 0x5004, 9, &mut ram).unwrap();
    assert_eq!(apu.gp.x[0x1401], 9);
    apu.write32(gp + 0x6008, 5, &mut ram).unwrap();
    apu.write32(gp + 0xa00c, 6, &mut ram).unwrap();
    assert_eq!((apu.gp.y[2], apu.gp.p[3]), (5, 6));
    assert!(apu.write32(gp + 0x4000, 0, &mut ram).is_err());
    assert!(!apu.gp.started);
    // Leaving reset boots from a two-page scratch table (of zeros here).
    apu.write32(APU + 0x20d4, 1, &mut ram).unwrap();
    apu.write32(gp + 0xfffc, 3, &mut ram).unwrap();
    assert!(apu.gp.started);
    assert_eq!(apu.gp.reset_register(), 3);
    // The EP has less X and Y memory.
    let ep = APU + 0x5_0000;
    assert!(apu.write32(ep + 0x3000, 0, &mut ram).is_err());
    assert!(apu.write32(ep + 0x6400, 0, &mut ram).is_err());
}

const ACI: u32 = aci::MMIO_BASE;
const NABM: u32 = ACI + 0x100;

#[test]
fn the_codec_is_ready_once_cold_reset_is_released() {
    let mut aci = Aci::new();
    let mut ram = Ram::default();
    assert_eq!(aci.read(NABM + 0x30, 4), Ok(0));
    assert_eq!(aci.read(ACI + 0x26, 2), Ok(0));
    aci.write(NABM + 0x2c, 4, 2, &mut ram).unwrap();
    assert_eq!(aci.read(NABM + 0x30, 4), Ok(0x100));
    assert_eq!(aci.read(ACI + 0x26, 2), Ok(0x000f));
    // Mixer registers read their AC'97 reset values or what was written.
    assert_eq!(aci.read(ACI + 0x02, 2), Ok(0x8000));
    assert_eq!(aci.read(ACI + 0x2c, 2), Ok(0xbb80));
    aci.write(ACI + 0x02, 2, 0x0808, &mut ram).unwrap();
    assert_eq!(aci.read(ACI + 0x02, 2), Ok(0x0808));
    assert!(aci.read(ACI + 0x7c, 2).is_err());
    assert!(aci.read(ACI + 0x02, 4).is_err());
    // The reset register returns the mixer to its reset values.
    aci.write(ACI, 2, 0, &mut ram).unwrap();
    assert_eq!(aci.read(ACI + 0x02, 2), Ok(0x8000));
    assert_eq!(aci.read(NABM + 0x34, 1), Ok(0));
}

#[test]
fn a_running_box_plays_its_descriptors_in_virtual_time() {
    let mut aci = Aci::new();
    let mut ram = Ram::default();
    let list = 0x2000;
    // Two descriptors of 96 samples (48 frames, 1 ms each): the first asks
    // for an interrupt on completion.
    for (index, (buffer, control)) in [(0x3000, 96 | 1 << 31), (0x4000, 96)]
        .into_iter()
        .enumerate()
    {
        ram.0.insert(list + index as u32 * 8, buffer);
        ram.0.insert(list + index as u32 * 8 + 4, control);
    }
    ram.0.insert(0x3000, 0x0002_0001);
    let out = NABM + PCM_OUT;
    aci.write(out, 4, list, &mut ram).unwrap();
    aci.write(out + 0x5, 1, 1, &mut ram).unwrap();
    // CIV is read-only.
    aci.write(out + 0x4, 1, 7, &mut ram).unwrap();
    aci.write(out + 0xb, 1, 0x11, &mut ram).unwrap();
    assert_eq!(aci.read(out + 0x6, 2), Ok(0));
    aci.advance(5_000, &mut ram).unwrap();
    assert_eq!(aci.read(out + 0x4, 1), Ok(0));
    assert_eq!(aci.read(out + 0x8, 2), Ok(48));
    assert!(!aci.irq());
    aci.advance(10_000, &mut ram).unwrap();
    assert_eq!(aci.read(out + 0x4, 1), Ok(1));
    assert_eq!(aci.read(out + 0x6, 1), Ok(0x08));
    assert!(aci.irq());
    assert_eq!(aci.read(NABM + 0x30, 4).unwrap() & 0x40, 0x40);
    // Clearing BCIS drops the line; the last valid descriptor halts the box.
    aci.write(out + 0x6, 2, 0x08, &mut ram).unwrap();
    assert!(!aci.irq());
    aci.advance(30_000, &mut ram).unwrap();
    assert_eq!(aci.read(out + 0x6, 2), Ok(0x07));
    assert_eq!(aci.read(out + 0x8, 2), Ok(0));
    let played = &aci.played[&PCM_OUT];
    assert_eq!(played.len(), 192);
    assert_eq!(&played[..2], &[1, 2]);
    assert!(aci.write(NABM + 0xb, 1, 1, &mut ram).is_err());
}

#[test]
fn the_spdif_box_interrupts_in_bit_4() {
    let mut aci = Aci::new();
    let mut ram = Ram::default();
    ram.0.insert(0x2004, 2 | 1 << 31);
    let spdif = NABM + SPDIF_OUT;
    aci.write(spdif, 4, 0x2000, &mut ram).unwrap();
    aci.write(spdif + 0xb, 1, 0x11, &mut ram).unwrap();
    aci.advance(1_000, &mut ram).unwrap();
    assert!(aci.irq());
    assert_eq!(aci.read(NABM + 0x30, 4).unwrap() & 0x50, 0x10);
    aci.write(NABM + 0x7c, 4, 0x0200_0000, &mut ram).unwrap();
    assert_eq!(aci.read(NABM + 0x7c, 4), Ok(0x0200_0000));
    // RR resets the box.
    aci.write(spdif + 0xb, 1, 2, &mut ram).unwrap();
    assert_eq!(aci.read(spdif + 0x6, 2), Ok(1));
    assert!(!aci.irq());
}

#[test]
fn leaving_reset_loads_the_program_from_scratch_memory() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    // GPSADDR: a scatter-gather table of two pages; GPSMAXSGE 1.
    apu.write32(APU + 0x2040, 0x9000, &mut ram).unwrap();
    apu.write32(APU + 0x20d4, 1, &mut ram).unwrap();
    ram.0.insert(0x9000, 0x20000);
    ram.0.insert(0x9008, 0x30000);
    ram.0.insert(0x20000, 0xff00_0001);
    ram.0.insert(0x20ffc, 0x0012_3456);
    ram.0.insert(0x30000, 0x0000_0042);
    let gp = APU + 0x3_0000;
    apu.write32(gp + 0xfffc, 1, &mut ram).unwrap();
    assert!(!apu.gp.booted);
    apu.write32(gp + 0xfffc, 3, &mut ram).unwrap();
    assert!(apu.gp.booted);
    assert_eq!(apu.gp.p[0], 1);
    assert_eq!(apu.gp.p[0x3ff], 0x12_3456);
    assert_eq!(apu.gp.p[0x400], 0x42);
    // A table too short for 0x800 words stops (EPSMAXSGE 0: one page).
    apu.write32(APU + 0x2048, 0x9000, &mut ram).unwrap();
    assert!(apu.write32(APU + 0x5_fffc, 3, &mut ram).is_err());
}

#[test]
fn the_next_descriptor_end_is_an_event_in_virtual_time() {
    let mut aci = Aci::new();
    let mut ram = Ram::default();
    assert_eq!(aci.next_event(), None);
    ram.0.insert(0x2004, 96 | 1 << 31);
    let out = NABM + PCM_OUT;
    aci.write(out, 4, 0x2000, &mut ram).unwrap();
    aci.write(out + 0xb, 1, 0x11, &mut ram).unwrap();
    // Before its first descriptor: one frame from now.
    assert_eq!(aci.next_event(), Some(209));
    aci.advance(5_000, &mut ram).unwrap();
    // 24 frames played, 24 to go: 5,000 more units.
    assert_eq!(aci.next_event(), Some(10_000));
    aci.advance(10_000, &mut ram).unwrap();
    assert!(aci.irq());
    assert_eq!(aci.next_event(), None);
}
