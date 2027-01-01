//! Clock/arbitration regressions for real overlapping SIF and SPU2 DMA.
//! No BIOS callbacks, host completion calls or fabricated device status.
use ps2::{Memory, iop::Bus, spu2::EE_CLOCKS_PER_SAMPLE};

const SPU: u32 = 0x1f90_0000;
const AUDIO: u32 = 0x1f80_10c0;
const SIF10: u32 = 0x1f80_1530;
const DPCR: u32 = 0x1f80_10f0;
const DPCR2: u32 = 0x1f80_1570;
const DICR: u32 = 0x1f80_10f4;
const DICR2: u32 = 0x1f80_1574;
const I_STAT: u32 = 0x1f80_1070;
const SOURCE: u32 = 0x12000;
const DESTINATION: u32 = 0x20000;
const SOUND: u32 = 0x6000;
const SIF_WORDS: u32 = 124;
const START: u32 = 1 << 24;

fn word(m: &mut Memory, address: u32, value: u32) {
    Bus::write32(m, address, value).unwrap();
}
fn half(m: &mut Memory, offset: u32, value: u16) {
    Bus::write16(m, SPU + offset, value).unwrap();
}
fn ram(m: &Memory, address: u32) -> u32 {
    m.read_u32(0x1c00_0000 | address).unwrap()
}
fn advance(m: &mut Memory, cycles: u64) {
    m.advance(cycles);
    assert_eq!(m.device_error, None);
}
fn fixture(source_word: u32, destination: u32, synthesize: bool) -> Memory {
    let mut m = Memory::new();
    if synthesize {
        // The first sample is 385 clocks after both DMA requests start.
        // SPU's first word is ready at384. The former bulk bug starved it
        // until386, so the voice incorrectly decoded the old zero block.
        advance(&mut m, EE_CLOCKS_PER_SAMPLE - 385);
        half(&mut m, 0x5c0, 0);
        half(&mut m, 0x5c2, SOUND as u16);
        half(&mut m, 0x400, 0x3fff);
        half(&mut m, 0x402, 0x3fff);
        half(&mut m, 0x404, 0x1000);
        half(&mut m, 0x406, 0x000f);
        half(&mut m, 0x408, 0x1fc0);
        half(&mut m, 0x588, 1);
        half(&mut m, 0x590, 1);
        half(&mut m, 0x598, 0xc00);
        half(&mut m, 0x788, 0x3fff);
        half(&mut m, 0x78a, 0x3fff);
        half(&mut m, 0x59a, 0xc000);
        half(&mut m, 0x5a0, 1);
    }
    m.write_u32(0x1c00_0000 | SOURCE, source_word).unwrap();
    half(&mut m, 0x1a8, 0);
    half(&mut m, 0x1aa, SOUND as u16);
    half(&mut m, 0x19c, 0);
    half(&mut m, 0x19e, (SOUND + 1) as u16);
    half(&mut m, 0x19a, 0x60); // writeDMA plus real RAM address IRQ
    word(&mut m, 0x1f80_1578, 1);
    word(&mut m, DPCR, 15 << 16); // audio4 enabled, lower priority7
    word(&mut m, DPCR2, 8 << 12); // SIF10 enabled, higher priority0
    word(&mut m, DICR, (1 << 23) | (1 << 20));
    word(&mut m, DICR2, 1 << 19);
    word(&mut m, 0x1f80_157c, 1);
    word(&mut m, 0x1f80_1074, (1 << 9) | 8);
    word(&mut m, 0x1f80_1078, 1);
    word(&mut m, AUDIO, SOURCE);
    word(&mut m, AUDIO + 4, 0x10001);
    word(&mut m, AUDIO + 8, START | 0x201);
    let mut incoming = vec![0x8000_0000 | destination, SIF_WORDS, 0, 0];
    incoming.extend((0..SIF_WORDS).map(|i| 0x5566_0000 | i));
    m.sif.fifo[1].write(&incoming).unwrap();
    word(&mut m, SIF10 + 8, START | 0x4000_0300);
    m
}
fn single(m: &mut Memory, cycles: u64) {
    for _ in 0..cycles {
        advance(m, 1);
    }
}
fn irregular(m: &mut Memory, mut cycles: u64) {
    let portions = [3, 37, 1, 340, 4, 233, 819, 17, 6144, 5];
    let mut index = 0;
    while cycles != 0 {
        let n = cycles.min(portions[index % portions.len()]);
        advance(m, n);
        cycles -= n;
        index += 1;
    }
}
fn assert_complete(m: &mut Memory, destination: u32, expected_audio: u32) {
    assert_eq!(Bus::read32(m, AUDIO).unwrap(), SOURCE + 4);
    assert_eq!(Bus::read32(m, AUDIO + 4).unwrap(), 1);
    assert_eq!(Bus::read32(m, AUDIO + 8).unwrap() & START, 0);
    assert_eq!(Bus::read32(m, SIF10).unwrap(), destination + SIF_WORDS * 4);
    assert_eq!(Bus::read32(m, SIF10 + 8).unwrap() & START, 0);
    assert_eq!(m.iop_hardware.dma.remaining(4), 0);
    assert_eq!(m.iop_hardware.dma.remaining(10), 0);
    assert_eq!(Bus::read32(m, DICR).unwrap() & (1 << 28), 1 << 28);
    assert_eq!(Bus::read32(m, DICR2).unwrap() & (1 << 27), 1 << 27);
    assert_eq!(
        Bus::read32(m, I_STAT).unwrap() & ((1 << 9) | 8),
        (1 << 9) | 8
    );
    assert!(Bus::irq_pending(m));
    assert!(m.sif.fifo[1].is_empty());
    assert_eq!(m.spu2.snapshot(0).unwrap().tsa, SOUND + 2);
    assert_eq!(m.spu2.ram()[SOUND as usize], expected_audio as u16);
    assert_eq!(
        m.spu2.ram()[SOUND as usize + 1],
        (expected_audio >> 16) as u16
    );
    for i in 0..SIF_WORDS {
        assert_eq!(ram(m, destination + i * 4), 0x5566_0000 | i);
    }
}
fn equivalent(a: &mut Memory, b: &mut Memory) {
    assert_eq!(
        a.read(0x1c00_0000, 0x20_0000),
        b.read(0x1c00_0000, 0x20_0000)
    );
    assert_eq!(a.spu2.ram(), b.spu2.ram());
    for channel in [4, 10] {
        assert_eq!(
            a.iop_hardware.dma.channels[channel],
            b.iop_hardware.dma.channels[channel]
        );
    }
    for address in [DICR, DICR2, I_STAT] {
        assert_eq!(Bus::read32(a, address), Bus::read32(b, address));
    }
    for core in 0..2 {
        assert_eq!(a.spu2.snapshot(core), b.spu2.snapshot(core));
    }
    assert_eq!(Bus::irq_pending(a), Bus::irq_pending(b));
    assert_eq!(a.spu2.drain_audio(), b.spu2.drain_audio());
}

#[test]
fn bulk_384_matches_single_ticks_with_higher_priority_sif10_and_real_completion_irqs() {
    let mut bulk = fixture(0x1122_3344, DESTINATION, false);
    let mut stepped = fixture(0x1122_3344, DESTINATION, false);
    advance(&mut bulk, 384);
    single(&mut stepped, 384);
    assert_complete(&mut bulk, DESTINATION, 0x1122_3344);
    assert_complete(&mut stepped, DESTINATION, 0x1122_3344);
    equivalent(&mut bulk, &mut stepped);
}

#[test]
fn irregular_bulk_and_single_chunks_deliver_dma_before_the_next_real_adpcm_sample() {
    let mut bulk = fixture(0x7777_0700, DESTINATION, true);
    let mut stepped = fixture(0x7777_0700, DESTINATION, true);
    let mut varied = fixture(0x7777_0700, DESTINATION, true);
    let elapsed = 385 + EE_CLOCKS_PER_SAMPLE * 5;
    advance(&mut bulk, elapsed);
    single(&mut stepped, elapsed);
    irregular(&mut varied, elapsed);
    for m in [&mut bulk, &mut stepped, &mut varied] {
        assert_complete(m, DESTINATION, 0x7777_0700);
        assert_eq!(m.spu2.snapshot(1).unwrap().samples, 6);
        assert!(
            m.spu2
                .clone()
                .drain_audio()
                .iter()
                .any(|s| s[0] > 1000 && s[0] == s[1])
        );
    }
    // Draining an output queue is not a device clock or completion operation.
    let mut comparison = bulk.spu2.clone();
    equivalent(&mut bulk, &mut stepped);
    assert_eq!(comparison.drain_audio(), varied.spu2.drain_audio());
    assert_eq!(bulk.spu2.ram(), varied.spu2.ram());
    for core in 0..2 {
        assert_eq!(bulk.spu2.snapshot(core), varied.spu2.snapshot(core));
    }
}

#[test]
fn sif_writes_to_the_live_audio_source_are_observed_at_acceptance_in_all_chunkings() {
    let mut bulk = fixture(0x1122_3344, SOURCE, false);
    let mut stepped = fixture(0x1122_3344, SOURCE, false);
    let mut varied = fixture(0x1122_3344, SOURCE, false);
    advance(&mut bulk, 384);
    single(&mut stepped, 384);
    irregular(&mut varied, 384);
    for m in [&mut bulk, &mut stepped, &mut varied] {
        assert_complete(m, SOURCE, 0x5566_0000);
        assert_eq!(ram(m, SOURCE), 0x5566_0000);
    }
    equivalent(&mut bulk, &mut stepped);
    equivalent(&mut stepped, &mut varied);
}
