//! SPU2 bus and DMAC tests use real R3000 MMIO or physical DMA RAM sources.
use ps2::{
    Memory,
    iop::{Bus, Iop},
    spu2::{EE_CLOCKS_PER_DMA_WORD, EE_CLOCKS_PER_HALFWORD},
};

const BASE: u32 = 0x1f900000;
const DPCR: u32 = 0x1f8010f0;
const DPCR2: u32 = 0x1f801570;
const DICR: u32 = 0x1f8010f4;
const DICR2: u32 = 0x1f801574;
const ENABLE: u32 = 0x1f801578;
const DMAC_IRQ_ENABLE: u32 = 0x1f80157c;
const I_STAT: u32 = 0x1f801070;
const START: u32 = 1 << 24;
const DATA: u32 = 0x12000;
const SOUND: u32 = 0x6000;
const WORDS: [u32; 4] = [0x11223344, 0x55667788, 0x99aabbcc, 0xddeeff00];
const HALVES: [u16; 8] = [
    0x3344, 0x1122, 0x7788, 0x5566, 0xbbcc, 0x99aa, 0xff00, 0xddee,
];
fn write(m: &mut Memory, address: u32, value: u32) {
    Bus::write32(m, address, value).unwrap();
}
fn read(m: &mut Memory, address: u32) -> u32 {
    Bus::read32(m, address).unwrap()
}
fn half(m: &mut Memory, core: usize, offset: u32, value: u16) {
    Bus::write16(m, BASE + core as u32 * 0x400 + offset, value).unwrap();
}
fn address(m: &mut Memory, core: usize, offset: u32, value: u32) {
    half(m, core, offset, (value >> 16) as u16);
    half(m, core, offset + 2, value as u16);
}
fn clocks(m: &mut Memory, ticks: u64) {
    m.advance(ticks);
    assert_eq!(m.device_error, None);
}
fn source(m: &mut Memory, values: &[u32]) {
    for (i, value) in values.iter().enumerate() {
        m.write_u32(0x1c000000 | (DATA + i as u32 * 4), *value)
            .unwrap();
    }
}
fn seed(m: &mut Memory, core: usize, at: u32, data: &[u16]) {
    address(m, core, 0x1a8, at);
    for &value in data {
        half(m, core, 0x1ac, value);
    }
    half(m, core, 0x19a, 0x10);
    clocks(m, EE_CLOCKS_PER_HALFWORD * data.len() as u64);
    half(m, core, 0x19a, 0);
}
fn channel(core: usize) -> u32 {
    if core == 0 { 0x1f8010c0 } else { 0x1f801500 }
}
fn completion_register(core: usize) -> u32 {
    if core == 0 { DICR } else { DICR2 }
}
fn completion_flag(core: usize) -> u32 {
    if core == 0 { 1 << 28 } else { 1 << 24 }
}
fn configure_dma(m: &mut Memory, core: usize, from_spu: bool) {
    write(m, ENABLE, 1);
    write(m, DPCR, 8 << 16); // SPU core0 is channel4.
    write(m, DPCR2, 8); // SPU core1 is channel7.
    write(m, DICR, (1 << 23) | (1 << 20));
    write(m, DICR2, 1 << 16);
    write(m, DMAC_IRQ_ENABLE, 1);
    let ch = channel(core);
    write(m, ch, DATA);
    write(m, ch + 4, (2 << 16) | 2);
    write(m, ch + 8, 0x01000200 | u32::from(!from_spu));
    clocks(m, 0); // Initialize the actual request, never grant elapsed time.
}
fn imm(op: u32, rs: u32, rt: u32, value: u32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | (value & 65535)
}

#[test]
fn actual_libsd_style_r3000_spdif_attr_tsa_and_pio_have_clocked_effects() {
    let code = [
        imm(15, 0, 8, 0xbf90),
        imm(9, 0, 9, 0x0900),
        imm(0x29, 8, 9, 0x7c6),
        imm(9, 0, 9, 0x0200),
        imm(0x29, 8, 9, 0x7c8),
        imm(9, 0, 9, 8),
        imm(0x29, 8, 9, 0x7ca),
        imm(15, 0, 9, 0x2800),
        imm(0x2b, 8, 9, 0x1a8), // Two actual TSA halfword registers.
        imm(9, 0, 9, 0x0707),
        imm(0x29, 8, 9, 0x1ac),
        imm(9, 0, 9, 0x1234),
        imm(0x29, 8, 9, 0x1ac),
        imm(9, 0, 9, 0x8010),
        imm(0x29, 8, 9, 0x19a),
        imm(0x25, 8, 2, 0x7c6),
        0,
        imm(0x2b, 0, 2, 0x5000),
        imm(0x25, 8, 2, 0x19a),
        0,
        imm(0x2b, 0, 2, 0x5004),
    ];
    let mut m = Memory::new();
    for (i, instruction) in code.iter().enumerate() {
        m.write_u32(0x1c001000 + i as u32 * 4, *instruction)
            .unwrap();
    }
    let mut cpu = Iop::new(0xa0001000);
    cpu.status = 0;
    for _ in code {
        let step = cpu.step(&mut m);
        assert_eq!(step.exception, None);
        assert_eq!(step.unsupported, None);
        clocks(&mut m, 8); // Actual IOP:EE clock ratio while executing setup.
    }
    assert_eq!(m.read_u32(0x1c005000).unwrap(), 0x0900);
    assert_eq!(m.read_u32(0x1c005004).unwrap(), 0x8010);
    assert_eq!(Bus::read32(&mut m, BASE + 0x7c8).unwrap(), 0x00080200);
    assert_eq!(m.spu2.snapshot(0).unwrap().pio_queued, 2);
    assert_eq!(m.spu2.ram()[0x2800], 0);
    let phase = m.spu2.snapshot(0).unwrap().transfer_phase;
    clocks(&mut m, EE_CLOCKS_PER_HALFWORD - phase - 1);
    assert_eq!(m.spu2.ram()[0x2800], 0);
    clocks(&mut m, 1);
    assert_eq!(m.spu2.ram()[0x2800], 0x0707);
    clocks(&mut m, EE_CLOCKS_PER_HALFWORD);
    assert_eq!(&m.spu2.ram()[0x2800..0x2802], &[0x0707, 0x1234]);
    assert_eq!(m.spu2.snapshot(0).unwrap().tsa, 0x2802);
    assert_eq!(Bus::read16(&mut m, BASE + 0x344).unwrap() & 0x480, 0x80);
    assert_eq!(read(&mut m, I_STAT) & ((1 << 9) | (1 << 3)), 0);
}

#[test]
fn mmio_lanes_and_wider_preflight_preserve_unwritten_registers_and_fifo() {
    let mut m = Memory::new();
    write(&mut m, BASE, 0x12345678);
    Bus::write8(&mut m, BASE + 1, 0xab).unwrap();
    Bus::write16(&mut m, BASE + 2, 0x2345).unwrap();
    Bus::write_masked32(&mut m, BASE, 0xa1b2c3d4, 0b0101).unwrap();
    assert_eq!(read(&mut m, BASE), 0x23b2abd4);
    assert_eq!(Bus::read8(&mut m, BASE + 1).unwrap(), 0xab);
    assert_eq!(Bus::read16(&mut m, BASE + 2).unwrap(), 0x23b2);
    // The second halfword at1ae is undefined: preflight must reject the whole
    // word before the otherwise valid FIFO low halfword can enqueue anything.
    let before = m.spu2.snapshot(0).unwrap();
    assert!(Bus::write32(&mut m, BASE + 0x1ac, 0x12345678).is_err());
    assert_eq!(m.spu2.snapshot(0).unwrap(), before);
    Bus::write8(&mut m, BASE + 0x1ac, 0x34).unwrap();
    Bus::write8(&mut m, BASE + 0x1ad, 0xab).unwrap();
    assert_eq!(m.spu2.snapshot(0).unwrap().pio_queued, 2);
    half(&mut m, 0, 0x19a, 0x10);
    clocks(&mut m, EE_CLOCKS_PER_HALFWORD * 2);
    assert_eq!(&m.spu2.ram()[..2], &[0x34, 0xab00]);
    half(&mut m, 0, 0x7c6, 0x0900);
    assert!(Bus::write32(&mut m, BASE + 0x7c4, 0xffff0000).is_err());
    assert_eq!(Bus::read16(&mut m, BASE + 0x7c6).unwrap(), 0x0900);
}

#[test]
fn both_dma_channels_and_directions_use_real_clock_credit_ram_and_completion_flags() {
    for core in 0..2 {
        for from_spu in [false, true] {
            let mut m = Memory::new();
            if from_spu {
                seed(&mut m, core, SOUND, &HALVES);
                source(&mut m, &[0xdeadbeef; 4]);
            } else {
                source(&mut m, &WORDS);
            }
            clocks(&mut m, 10000); // Idle device time grants no future DMA credit.
            address(&mut m, core, 0x1a8, SOUND);
            half(&mut m, core, 0x19a, if from_spu { 0x30 } else { 0x20 });
            configure_dma(&mut m, core, from_spu);
            let ch = channel(core);
            assert_eq!(m.spu2.snapshot(core).unwrap().dma_accepted, 0);
            assert_eq!(read(&mut m, ch), DATA);
            assert_eq!(read(&mut m, ch + 4), 0x20002);
            clocks(&mut m, EE_CLOCKS_PER_DMA_WORD - 1);
            assert_eq!(read(&mut m, ch), DATA);
            assert_eq!(read(&mut m, ch + 8) & START, START);
            assert_eq!(
                read(&mut m, completion_register(core)) & completion_flag(core),
                0
            );
            clocks(&mut m, 1);
            assert_eq!(read(&mut m, ch), DATA + 4);
            assert_eq!(read(&mut m, ch + 4), 0x20002);
            assert_eq!(m.spu2.snapshot(core).unwrap().dma_accepted, 1);
            clocks(&mut m, EE_CLOCKS_PER_DMA_WORD);
            assert_eq!(read(&mut m, ch + 4), 0x10002);
            clocks(&mut m, EE_CLOCKS_PER_DMA_WORD * 2);
            assert_eq!(read(&mut m, ch), DATA + 16);
            assert_eq!(read(&mut m, ch + 4), 2);
            assert_eq!(read(&mut m, ch + 8) & START, 0);
            assert_eq!(m.spu2.snapshot(core).unwrap().tsa, SOUND + 8);
            assert_eq!(
                read(&mut m, completion_register(core)) & completion_flag(core),
                completion_flag(core)
            );
            assert_ne!(read(&mut m, I_STAT) & 8, 0);
            assert_eq!(read(&mut m, I_STAT) & (1 << 9), 0);
            if from_spu {
                for (i, value) in WORDS.into_iter().enumerate() {
                    assert_eq!(
                        m.read_u32(0x1c000000 | (DATA + i as u32 * 4)).unwrap(),
                        value
                    );
                }
            } else {
                assert_eq!(&m.spu2.ram()[SOUND as usize..SOUND as usize + 8], &HALVES);
            }
            let controls = if core == 0 {
                (1 << 23) | (1 << 20)
            } else {
                1 << 16
            };
            write(
                &mut m,
                completion_register(core),
                controls | completion_flag(core),
            );
            write(&mut m, I_STAT, !8);
            clocks(&mut m, 0);
            assert_eq!(
                read(&mut m, completion_register(core)) & completion_flag(core),
                0
            );
            assert_eq!(read(&mut m, I_STAT) & 8, 0);
        }
    }
}

#[test]
fn ram_match_irq9_precedes_and_is_independent_from_the_final_dma_irq3() {
    for core in 0..2 {
        let mut m = Memory::new();
        source(&mut m, &WORDS);
        address(&mut m, core, 0x1a8, SOUND);
        address(&mut m, core, 0x19c, SOUND + 1);
        half(&mut m, core, 0x19a, 0x60);
        configure_dma(&mut m, core, false);
        assert_eq!(read(&mut m, I_STAT), 0);
        clocks(&mut m, EE_CLOCKS_PER_DMA_WORD);
        assert_eq!(read(&mut m, I_STAT) & ((1 << 9) | 8), 1 << 9);
        assert_eq!(Bus::read16(&mut m, BASE + 0x7c2).unwrap(), 4 << core);
        assert_eq!(
            read(&mut m, completion_register(core)) & completion_flag(core),
            0
        );
        assert_eq!(read(&mut m, channel(core) + 8) & START, START);
        clocks(&mut m, EE_CLOCKS_PER_DMA_WORD * 3);
        assert_eq!(read(&mut m, I_STAT) & ((1 << 9) | 8), (1 << 9) | 8);
        half(&mut m, core, 0x19a, 0x20); // Acknowledge only the RAM comparator.
        write(&mut m, I_STAT, !(1 << 9));
        clocks(&mut m, 0);
        assert_eq!(read(&mut m, I_STAT) & ((1 << 9) | 8), 8);
        assert_eq!(Bus::read16(&mut m, BASE + 0x7c2).unwrap(), 0);
        assert_eq!(
            read(&mut m, completion_register(core)) & completion_flag(core),
            completion_flag(core)
        );
    }
}

#[test]
fn paused_and_cancelled_dma_preserves_accepted_sound_ram_without_false_completion() {
    for core in 0..2 {
        let mut m = Memory::new();
        source(&mut m, &WORDS);
        address(&mut m, core, 0x1a8, SOUND);
        half(&mut m, core, 0x19a, 0x20);
        configure_dma(&mut m, core, false);
        clocks(&mut m, EE_CLOCKS_PER_DMA_WORD);
        let ch = channel(core);
        let madr = read(&mut m, ch);
        let bcr = read(&mut m, ch + 4);
        write(&mut m, ENABLE, 0);
        clocks(&mut m, EE_CLOCKS_PER_DMA_WORD * 20);
        assert_eq!(read(&mut m, ch), madr);
        assert_eq!(read(&mut m, ch + 4), bcr);
        assert_eq!(read(&mut m, ch + 8) & START, START);
        assert_eq!(
            &m.spu2.ram()[SOUND as usize..SOUND as usize + 8],
            &[0x3344, 0x1122, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            read(&mut m, completion_register(core)) & completion_flag(core),
            0
        );
        write(&mut m, ch + 8, 0); // Cancellation is not a hardware completion.
        write(&mut m, ENABLE, 1);
        clocks(&mut m, EE_CLOCKS_PER_DMA_WORD * 20);
        assert_eq!(read(&mut m, ch), madr);
        assert_eq!(read(&mut m, ch + 4), bcr);
        assert_eq!(read(&mut m, ch + 8) & START, 0);
        assert!(!m.spu2.snapshot(core).unwrap().dma_complete);
        assert_eq!(
            read(&mut m, completion_register(core)) & completion_flag(core),
            0
        );
        assert_eq!(
            &m.spu2.ram()[SOUND as usize..SOUND as usize + 8],
            &[0x3344, 0x1122, 0, 0, 0, 0, 0, 0]
        );
    }
}

#[test]
fn channel_priority_pause_resumes_once_without_duplicating_the_accepted_prefix() {
    for core in 0..2 {
        let mut m = Memory::new();
        source(&mut m, &WORDS);
        address(&mut m, core, 0x1a8, SOUND);
        half(&mut m, core, 0x19a, 0x20);
        configure_dma(&mut m, core, false);
        clocks(&mut m, EE_CLOCKS_PER_DMA_WORD);
        let priority = if core == 0 { DPCR } else { DPCR2 };
        let enabled = read(&mut m, priority);
        write(&mut m, priority, 0);
        clocks(&mut m, EE_CLOCKS_PER_DMA_WORD * 3);
        assert_eq!(read(&mut m, channel(core)), DATA + 4);
        assert_eq!(m.spu2.snapshot(core).unwrap().tsa, SOUND + 2);
        assert_eq!(
            read(&mut m, completion_register(core)) & completion_flag(core),
            0
        );
        write(&mut m, priority, enabled);
        clocks(&mut m, EE_CLOCKS_PER_DMA_WORD * 4);
        assert_eq!(read(&mut m, channel(core)), DATA + 16);
        assert_eq!(read(&mut m, channel(core) + 8) & START, 0);
        assert_eq!(m.spu2.snapshot(core).unwrap().tsa, SOUND + 8);
        assert_eq!(&m.spu2.ram()[SOUND as usize..SOUND as usize + 8], &HALVES);
        let controls = read(&mut m, completion_register(core)) & 0x00ffffff;
        write(
            &mut m,
            completion_register(core),
            controls | completion_flag(core),
        );
        write(&mut m, I_STAT, !8);
        clocks(&mut m, EE_CLOCKS_PER_DMA_WORD * 4);
        assert_eq!(
            read(&mut m, completion_register(core)) & completion_flag(core),
            0
        );
        assert_eq!(read(&mut m, I_STAT) & 8, 0);
        assert_eq!(m.spu2.snapshot(core).unwrap().tsa, SOUND + 8);
    }
}

#[test]
fn wider_write_preflights_busy_high_half_before_changing_the_low_half() {
    let mut m = Memory::new();
    source(&mut m, &WORDS);
    address(&mut m, 0, 0x1a8, SOUND);
    half(&mut m, 0, 0x198, 0x0555);
    half(&mut m, 0, 0x19a, 0x20);
    configure_dma(&mut m, 0, false);
    clocks(&mut m, EE_CLOCKS_PER_DMA_WORD);
    let before = m.spu2.snapshot(0).unwrap();
    // Low is MMIX, high is ATTR. A rejected mode change in the high half must
    // not partially publish the low half, even though MMIX alone is writable.
    assert!(Bus::write32(&mut m, BASE + 0x198, 0x0030dead).is_err());
    assert_eq!(Bus::read16(&mut m, BASE + 0x198).unwrap(), 0x0555);
    assert_eq!(m.spu2.snapshot(0).unwrap(), before);
    assert!(Bus::write32(&mut m, BASE + 0x1a8, 0x12340002).is_err());
    assert_eq!(m.spu2.snapshot(0).unwrap(), before);
    clocks(&mut m, EE_CLOCKS_PER_DMA_WORD * 3);
    assert_eq!(&m.spu2.ram()[SOUND as usize..SOUND as usize + 8], &HALVES);
}
