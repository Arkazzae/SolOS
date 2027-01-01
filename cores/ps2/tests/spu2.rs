use ps2::spu2::{
    AUDIO_CAPACITY, Direction, EE_CLOCKS_PER_DMA_WORD, EE_CLOCKS_PER_HALFWORD,
    EE_CLOCKS_PER_SAMPLE, Error, RAM_BYTES, Spu2, Unsupported,
};

fn write(s: &mut Spu2, offset: u32, value: u16) {
    s.write16(offset, value, u16::MAX).unwrap();
}
fn address(s: &mut Spu2, offset: u32, address: u32) {
    write(s, offset, (address >> 16) as u16);
    write(s, offset + 2, address as u16);
}
fn attr(s: &mut Spu2, core: usize, value: u16) {
    write(s, 0x19a + core as u32 * 0x400, value);
}
fn pio(s: &mut Spu2, core: usize, at: u32, data: &[u16]) {
    let base = core as u32 * 0x400;
    address(s, base + 0x1a8, at);
    for &half in data {
        write(s, base + 0x1ac, half);
    }
    let old = s.read16(base + 0x19a).unwrap();
    attr(s, core, old & !0x30 | 0x10);
    s.advance_ee(EE_CLOCKS_PER_HALFWORD * data.len() as u64)
        .unwrap();
    attr(s, core, old & !0x30);
}
fn seed_block(s: &mut Spu2, at: u32, header: u16, data: u16) {
    let mut block = [data; 8];
    block[0] = header;
    pio(s, 0, at, &block);
}
fn voice(s: &mut Spu2, core: usize, n: u32, at: u32) {
    let base = core as u32 * 0x400;
    address(s, base + 0x1c0 + n * 12, at);
    write(s, base + n * 16, 0x3fff);
    write(s, base + n * 16 + 2, 0x3fff);
    write(s, base + n * 16 + 4, 0x1000);
    write(s, base + n * 16 + 6, 0x000f); // fast linear attack, sustain ceiling
    write(s, base + n * 16 + 8, 0x1fc0); // stationary sustain, fast release
    write(s, base + 0x188, 0xffff);
    write(s, base + 0x18a, 0xff);
    write(s, base + 0x190, 0xffff);
    write(s, base + 0x192, 0xff);
    write(s, base + 0x198, 0xc00);
    write(s, 0x760 + core as u32 * 0x28, 0x3fff);
    write(s, 0x762 + core as u32 * 0x28, 0x3fff);
    attr(s, core, 0xc000);
}
fn key_on(s: &mut Spu2, core: usize, bits: u32) {
    write(s, 0x1a0 + core as u32 * 0x400, bits as u16);
    write(s, 0x1a2 + core as u32 * 0x400, (bits >> 16) as u16);
}

#[test]
fn libsd_spdif_setup_and_both_core_banks_have_independent_lane_storage() {
    let mut s = Spu2::new();
    write(&mut s, 0x7c6, 0x900);
    write(&mut s, 0x7c8, 0x200);
    write(&mut s, 0x7ca, 8);
    write(&mut s, 0x7c0, 0xc032);
    s.write16(0x7c6, 0x005a, 0x00ff).unwrap();
    s.write16(0x7c6, 0x8000, 0xff00).unwrap();
    assert_eq!(s.read16(0x7c6).unwrap(), 0x805a);
    assert_eq!(s.read16(0x7c8).unwrap(), 0x200);
    assert_eq!(s.read16(0x7ca).unwrap(), 8);
    write(&mut s, 0x004, 0x1000);
    write(&mut s, 0x404, 0x2345);
    assert_eq!(s.read16(0x004).unwrap(), 0x1000);
    assert_eq!(s.read16(0x404).unwrap(), 0x2345);
    s.advance_ee(1).unwrap();
    assert_eq!(s.ram().len() * 2, RAM_BYTES);
    assert!(!s.irq_pending());
}

#[test]
fn libsd_init_voice_pio_is_a_real_clocked_fifo_not_a_polling_completion() {
    let mut s = Spu2::new();
    address(&mut s, 0x1a8, 0x2800);
    let values: [u16; 16] = std::array::from_fn(|n| if n < 8 { 0x707 } else { 0 });
    for value in values {
        write(&mut s, 0x1ac, value);
    }
    s.advance_ee(1000).unwrap(); // mode0 does not drain queued ingress
    assert_eq!(s.ram()[0x2800], 0);
    attr(&mut s, 0, 0x8010);
    for _ in 0..50 {
        assert_eq!(s.read16(0x344).unwrap() & 0x400, 0x400);
    }
    s.advance_ee(EE_CLOCKS_PER_HALFWORD - 1).unwrap();
    assert_eq!(s.ram()[0x2800], 0);
    s.advance_ee(1).unwrap();
    assert_eq!(s.ram()[0x2800], 0x707);
    assert_eq!(s.snapshot(0).unwrap().pio_queued, 15);
    s.advance_ee(15 * EE_CLOCKS_PER_HALFWORD).unwrap();
    assert_eq!(&s.ram()[0x2800..0x2810], &values);
    assert_eq!(s.snapshot(0).unwrap().tsa, 0x2810);
    assert_eq!(s.read16(0x344).unwrap() & 0x480, 0x80);
    attr(&mut s, 0, 0x8000);
    assert_eq!(s.read16(0x344).unwrap(), 0);
}

#[test]
fn fifo_overflow_and_unknown_registers_do_not_mutate_existing_data() {
    let mut s = Spu2::new();
    address(&mut s, 0x1a8, 0x3000);
    for n in 0..32 {
        write(&mut s, 0x1ac, n);
    }
    let before = s.snapshot(0).unwrap();
    assert_eq!(
        s.write16(0x1ac, 99, 0xffff),
        Err(Error::FifoFull { core: 0 })
    );
    for offset in [1, 0x1ae, 0x1b2, 0x33e, 0x346, 0x746, 0x7c4, 0x800, u32::MAX] {
        assert_eq!(
            s.write16(offset, 1, 0xffff),
            Err(Error::Register { offset })
        );
        assert_eq!(s.read16(offset), Err(Error::Register { offset }));
    }
    assert_eq!(s.snapshot(0).unwrap(), before);
    attr(&mut s, 0, 0x10);
    s.advance_ee(32 * EE_CLOCKS_PER_HALFWORD).unwrap();
    assert_eq!(&s.ram()[0x3000..0x3020], &(0..32u16).collect::<Vec<_>>());
    assert_eq!(s.snapshot(2), Err(Error::Core { core: 2 }));
}

#[test]
fn partial_fifo_writes_use_enabled_bytes_without_merging_adjacent_elements() {
    let mut s = Spu2::new();
    address(&mut s, 0x1a8, 0x4000);
    s.write16(0x1ac, 0x1234, 0x00ff).unwrap();
    s.write16(0x1ac, 0xabcd, 0xff00).unwrap();
    s.write16(0x1ac, 0xffff, 0).unwrap();
    attr(&mut s, 0, 0x10);
    s.advance_ee(2 * EE_CLOCKS_PER_HALFWORD).unwrap();
    assert_eq!(&s.ram()[0x4000..0x4002], &[0x34, 0xab00]);
    assert_eq!(s.snapshot(0).unwrap().tsa, 0x4002);
}

#[test]
fn dma_write_has_no_idle_credit_and_completes_only_after_actual_acceptance() {
    let mut s = Spu2::new();
    s.advance_ee(10000).unwrap();
    address(&mut s, 0x1a8, 0x5000);
    attr(&mut s, 0, 0x20);
    s.begin_dma(0, Direction::ToSpu, 2).unwrap();
    assert!(!s.dma_write_word(0, 0x44332211).unwrap());
    assert_eq!(s.read16(0x344).unwrap() & 0x480, 0x400);
    s.advance_ee(EE_CLOCKS_PER_DMA_WORD - 1).unwrap();
    assert!(!s.dma_write_word(0, 0x44332211).unwrap());
    assert_eq!(s.ram()[0x5000], 0);
    s.advance_ee(1).unwrap();
    assert!(s.dma_write_word(0, 0x44332211).unwrap());
    assert_eq!(&s.ram()[0x5000..0x5002], &[0x2211, 0x4433]);
    assert!(!s.dma_complete(0));
    s.advance_ee(EE_CLOCKS_PER_DMA_WORD).unwrap();
    assert!(!s.dma_complete(0)); // clock alone does not accept source data
    assert!(s.dma_write_word(0, 0x88776655).unwrap());
    assert!(s.dma_complete(0));
    assert_eq!(s.read16(0x344).unwrap() & 0x480, 0x80);
    assert_eq!(s.snapshot(0).unwrap().tsa, 0x5004);
    assert!(!s.dma_write_word(0, 0xdeadbeef).unwrap());
    assert_eq!(s.snapshot(0).unwrap().dma_accepted, 2);
    assert!(!s.irq_pending()); // DMAC completion is the owner's separate IRQ
}

#[test]
fn dma_mode_direction_and_busy_errors_preserve_job_cursor_and_credit() {
    let mut s = Spu2::new();
    assert_eq!(
        s.begin_dma(0, Direction::ToSpu, 0),
        Err(Error::EmptyDma { core: 0 })
    );
    assert_eq!(
        s.begin_dma(0, Direction::ToSpu, 1),
        Err(Error::Unsupported {
            core: 0,
            feature: Unsupported::TransferMode
        })
    );
    attr(&mut s, 0, 0x20);
    s.begin_dma(0, Direction::ToSpu, 1).unwrap();
    s.advance_ee(3).unwrap();
    let before = s.snapshot(0).unwrap();
    assert_eq!(
        s.begin_dma(0, Direction::ToSpu, 1),
        Err(Error::Busy { core: 0 })
    );
    assert_eq!(s.dma_read_word(0), Err(Error::Direction { core: 0 }));
    assert_eq!(s.write16(0x1a8, 1, 0xffff), Err(Error::Busy { core: 0 }));
    assert_eq!(s.write16(0x19a, 0x30, 0xffff), Err(Error::Busy { core: 0 }));
    assert_eq!(s.snapshot(0).unwrap(), before);
    write(&mut s, 0x344, 0xffff); // read-only status cannot force completion
    assert_eq!(s.snapshot(0).unwrap(), before);
}

#[test]
fn shared_ram_dma_readback_wrap_and_both_irq_comparators_touch_real_words() {
    let mut s = Spu2::new();
    address(&mut s, 0x19c, 0xfffff);
    address(&mut s, 0x59c, 0);
    attr(&mut s, 0, 0x60);
    attr(&mut s, 1, 0x40);
    address(&mut s, 0x1a8, 0xfffff);
    s.begin_dma(0, Direction::ToSpu, 1).unwrap();
    s.advance_ee(EE_CLOCKS_PER_DMA_WORD).unwrap();
    assert!(!s.irq_pending());
    s.dma_write_word(0, 0xabcd1234).unwrap();
    assert_eq!(s.ram()[0xfffff], 0x1234);
    assert_eq!(s.ram()[0], 0xabcd);
    assert_eq!(s.read16(0x7c2).unwrap(), 12);
    assert_eq!(s.snapshot(0).unwrap().tsa, 1);
    attr(&mut s, 0, 0x20);
    assert_eq!(s.read16(0x7c2).unwrap(), 8);
    write(&mut s, 0x7c2, 0); // not an acknowledgement register
    assert_eq!(s.read16(0x7c2).unwrap(), 8);
    attr(&mut s, 1, 0x30);
    assert!(!s.irq_pending());
    address(&mut s, 0x5a8, 0xfffff);
    s.begin_dma(1, Direction::FromSpu, 1).unwrap();
    assert_eq!(s.dma_read_word(1).unwrap(), None);
    s.advance_ee(EE_CLOCKS_PER_DMA_WORD).unwrap();
    assert_eq!(s.dma_read_word(1).unwrap(), Some(0xabcd1234));
    assert!(s.dma_complete(1));
    assert_eq!(s.snapshot(1).unwrap().tsa, 1);
}

#[test]
fn cancel_preserves_accepted_ram_and_clock_phase_without_completing_old_job() {
    let mut s = Spu2::new();
    address(&mut s, 0x1a8, 0x6000);
    attr(&mut s, 0, 0x20);
    s.begin_dma(0, Direction::ToSpu, 3).unwrap();
    s.advance_ee(EE_CLOCKS_PER_DMA_WORD).unwrap();
    s.dma_write_word(0, 0x12345678).unwrap();
    s.cancel_dma(0);
    s.advance_ee(10000).unwrap();
    assert!(!s.dma_complete(0));
    assert_eq!(s.snapshot(0).unwrap().tsa, 0x6002);
    assert_eq!(&s.ram()[0x6000..0x6004], &[0x5678, 0x1234, 0, 0]);
    assert_eq!(s.dma_write_word(0, 0), Err(Error::NoDma { core: 0 }));
    s.begin_dma(0, Direction::ToSpu, 1).unwrap();
    assert!(!s.dma_write_word(0, 0xffff).unwrap());
}

#[test]
fn irq_is_latched_by_pio_and_ack_only_clears_the_selected_core() {
    let mut s = Spu2::new();
    address(&mut s, 0x19c, 0x5001);
    address(&mut s, 0x59c, 0x5001);
    attr(&mut s, 0, 0x40);
    attr(&mut s, 1, 0x40);
    address(&mut s, 0x1a8, 0x5000);
    write(&mut s, 0x1ac, 0x1111);
    write(&mut s, 0x1ac, 0x2222);
    attr(&mut s, 0, 0x50);
    s.advance_ee(EE_CLOCKS_PER_HALFWORD).unwrap();
    assert!(!s.irq_pending());
    s.advance_ee(EE_CLOCKS_PER_HALFWORD).unwrap();
    assert_eq!(s.read16(0x7c2).unwrap(), 12);
    attr(&mut s, 0, 0);
    assert_eq!(s.read16(0x7c2).unwrap(), 8);
    attr(&mut s, 1, 0);
    assert!(!s.irq_pending());
    attr(&mut s, 0, 0x40); // enabling alone is not a RAM access
    assert!(!s.irq_pending());
}

#[test]
fn pio_and_sample_clock_are_invariant_under_arbitrary_advance_chunking() {
    let mut bulk = Spu2::new();
    address(&mut bulk, 0x1a8, 0x9000);
    for n in 0..32 {
        write(&mut bulk, 0x1ac, n * 997);
    }
    attr(&mut bulk, 0, 0xc010);
    attr(&mut bulk, 1, 0xc000);
    let mut stepped = bulk.clone();
    let total = EE_CLOCKS_PER_SAMPLE * 9 + 123;
    bulk.advance_ee(total).unwrap();
    let mut left = total;
    while left != 0 {
        let n = left.min(137);
        stepped.advance_ee(n).unwrap();
        left -= n;
    }
    for core in 0..2 {
        assert_eq!(bulk.snapshot(core), stepped.snapshot(core));
    }
    assert_eq!(bulk.ram(), stepped.ram());
    assert_eq!(bulk.drain_audio(), stepped.drain_audio());
}

#[test]
fn real_adpcm_dry_voice_has_sample_clocked_keyon_endx_and_release() {
    let mut s = Spu2::new();
    seed_block(&mut s, 0x5000, 0x0100, 0x7777); // nonlooping positive ADPCM
    voice(&mut s, 1, 0, 0x5000);
    // Align after the transfer's nonzero clock phase.
    let phase = s.snapshot(1).unwrap().sample_phase;
    s.advance_ee(EE_CLOCKS_PER_SAMPLE - phase).unwrap();
    s.drain_audio();
    key_on(&mut s, 1, 1);
    assert_eq!(s.snapshot(1).unwrap().active_voices, 0);
    s.advance_ee(EE_CLOCKS_PER_SAMPLE - 1).unwrap();
    assert!(s.drain_audio().is_empty());
    s.advance_ee(1).unwrap();
    assert_eq!(s.snapshot(1).unwrap().active_voices, 1);
    assert_eq!(s.drain_audio(), vec![[0, 0]]); // initial envelope is zero
    s.advance_ee(26 * EE_CLOCKS_PER_SAMPLE).unwrap();
    assert_eq!(s.read16(0x740).unwrap(), 0);
    let audio = s.drain_audio();
    assert!(audio.iter().any(|s| s[0] > 20000), "{audio:?}");
    assert!(audio.iter().all(|s| s[0] >= 0 && s[0] == s[1]));
    s.advance_ee(EE_CLOCKS_PER_SAMPLE).unwrap();
    assert_eq!(s.read16(0x740).unwrap(), 1);
    assert_eq!(s.snapshot(1).unwrap().active_voices, 0);
    write(&mut s, 0x740, 0); // ENDX write clears, regardless of data
    assert_eq!(s.read16(0x740).unwrap(), 0);
    s.advance_ee(4 * EE_CLOCKS_PER_SAMPLE).unwrap();
    assert!(s.drain_audio().iter().rev().take(4).all(|s| *s == [0, 0]));
}

#[test]
fn looping_adpcm_sets_endx_while_preserving_playback_and_loop_address() {
    let mut s = Spu2::new();
    seed_block(&mut s, 0x7000, 0x0700, 0x9999); // loop start/end/repeat
    voice(&mut s, 1, 3, 0x7000);
    key_on(&mut s, 1, 8);
    s.advance_ee(60 * EE_CLOCKS_PER_SAMPLE).unwrap();
    assert_eq!(s.snapshot(1).unwrap().active_voices, 8);
    assert_eq!(s.read16(0x740).unwrap(), 8);
    assert_eq!(s.read16(0x5c0 + 3 * 12 + 4).unwrap(), 0);
    assert_eq!(s.read16(0x5c0 + 3 * 12 + 6).unwrap(), 0x7000);
    assert!(s.drain_audio().iter().any(|s| s[0] < -20000));
    write(&mut s, 0x5a4, 8);
    s.advance_ee(8 * EE_CLOCKS_PER_SAMPLE).unwrap();
    assert_eq!(s.snapshot(1).unwrap().active_voices, 0);
    assert_eq!(s.read16(0x43a).unwrap(), 0); // real ENVX after release
}

#[test]
fn core_zero_output_reaches_core_one_only_through_external_routing_and_volume() {
    let mut s = Spu2::new();
    seed_block(&mut s, 0x8000, 0x0700, 0x7777);
    voice(&mut s, 0, 0, 0x8000);
    attr(&mut s, 1, 0xc001);
    write(&mut s, 0x598, 0xc); // external dry L/R only
    write(&mut s, 0x790, 0x7fff);
    write(&mut s, 0x792, 0x7fff);
    write(&mut s, 0x788, 0x3fff);
    write(&mut s, 0x78a, 0x3fff);
    key_on(&mut s, 0, 1);
    s.advance_ee(12 * EE_CLOCKS_PER_SAMPLE).unwrap();
    let audio = s.drain_audio();
    assert!(audio.iter().any(|s| s[0] > 20000));
    write(&mut s, 0x598, 0);
    s.advance_ee(EE_CLOCKS_PER_SAMPLE).unwrap();
    assert_eq!(s.drain_audio(), vec![[0, 0]]);
    // Silencing core1 does not stop core0's real capture/mixer.
    assert!(s.ram()[0x800..0xa00].iter().any(|&s| s > 20000));
    attr(&mut s, 1, 0);
    s.advance_ee(EE_CLOCKS_PER_SAMPLE).unwrap();
    assert_eq!(s.drain_audio(), vec![[0, 0]]);
}

#[test]
fn synthesis_capture_reads_and_writes_raise_real_address_irq() {
    let mut s = Spu2::new();
    address(&mut s, 0x19c, 0x1000);
    address(&mut s, 0x59c, 0x2000);
    attr(&mut s, 0, 0xc040);
    attr(&mut s, 1, 0x40); // comparator enabled, synthesis core1 off
    s.advance_ee(EE_CLOCKS_PER_SAMPLE - 1).unwrap();
    assert!(!s.irq_pending());
    s.advance_ee(1).unwrap();
    assert_eq!(s.read16(0x7c2).unwrap(), 12);
    assert_eq!(s.ram()[0x1000], 0); // a zero capture still touched RAM
}

#[test]
fn adpcm_block_fetch_triggers_irq_at_the_actual_shared_ram_word() {
    let mut s = Spu2::new();
    seed_block(&mut s, 0x8000, 0x0700, 0x7777);
    voice(&mut s, 1, 0, 0x8000);
    address(&mut s, 0x19c, 0x8007);
    attr(&mut s, 0, 0x40);
    key_on(&mut s, 1, 1);
    assert!(!s.irq_pending());
    s.advance_ee(EE_CLOCKS_PER_SAMPLE).unwrap();
    assert_eq!(s.read16(0x7c2).unwrap(), 4);
}

#[test]
fn unsupported_engines_preserve_configuration_and_do_not_fake_time_or_completion() {
    let mut s = Spu2::new();
    write(&mut s, 0x1b0, 1);
    attr(&mut s, 0, 0x30);
    let before = s.snapshot(0).unwrap();
    // AutoDMA reads; its writes are the input ring's.
    assert_eq!(
        s.begin_dma(0, Direction::FromSpu, 32),
        Err(Error::Unsupported {
            core: 0,
            feature: Unsupported::AutoDma
        })
    );
    assert_eq!(s.snapshot(0).unwrap(), before);
    assert!(!s.dma_complete(0));
    write(&mut s, 0x1b0, 0);
    attr(&mut s, 0, 0);
    write(&mut s, 0x7c0, 0x100);
    assert_eq!(
        s.advance_ee(1),
        Err(Error::Unsupported {
            core: 0,
            feature: Unsupported::SpdifBypass
        })
    );
    assert_eq!(s.read16(0x7c0).unwrap(), 0x100);
    assert_eq!(
        s.read16(0x1ac),
        Err(Error::Unsupported {
            core: 0,
            feature: Unsupported::PioRead
        })
    );
}

#[test]
fn output_is_bounded_without_stopping_the_device_or_changing_sample_rate() {
    let mut s = Spu2::new();
    s.advance_ee(EE_CLOCKS_PER_SAMPLE - 1).unwrap();
    assert!(s.drain_audio().is_empty());
    s.advance_ee(1 + EE_CLOCKS_PER_SAMPLE * (AUDIO_CAPACITY as u64 + 6))
        .unwrap();
    let snap = s.snapshot(0).unwrap();
    assert_eq!(snap.samples, AUDIO_CAPACITY as u64 + 7);
    assert_eq!(snap.sample_phase, 0);
    assert_eq!(snap.audio_dropped, 7);
    assert_eq!(s.drain_audio(), vec![[0, 0]; AUDIO_CAPACITY]);
    assert!(s.drain_audio().is_empty());
    assert_eq!(s.snapshot(0).unwrap(), snap);
}

#[test]
fn simultaneous_voices_noise_and_pitch_modulation_are_chunking_invariant() {
    let mut a = Spu2::new();
    seed_block(&mut a, 0x8000, 0x0700, 0x7777);
    for n in 0..4 {
        voice(&mut a, 1, n, 0x8000);
    }
    write(&mut a, 0x580, 4); // voice2 pitch-modulated by voice1
    write(&mut a, 0x584, 8); // voice3 noise source
    attr(&mut a, 1, 0xfd00);
    key_on(&mut a, 1, 15);
    let mut b = a.clone();
    a.advance_ee(200 * EE_CLOCKS_PER_SAMPLE).unwrap();
    for _ in 0..200 {
        b.advance_ee(EE_CLOCKS_PER_SAMPLE).unwrap();
    }
    assert_eq!(a.ram(), b.ram());
    assert_eq!(a.snapshot(1), b.snapshot(1));
    assert_eq!(a.drain_audio(), b.drain_audio());
}

#[test]
fn stateful_preflight_detects_second_halfword_busy_without_mutating_first_register() {
    let mut s = Spu2::new();
    write(&mut s, 0x198, 0x0ffc);
    attr(&mut s, 0, 0x20);
    s.begin_dma(0, Direction::ToSpu, 1).unwrap();
    let before = s.snapshot(0).unwrap();
    // MMIO32 at0x198 would address MMIX followed by ATTR. A bus must
    // validate both enabled halves before committing either one.
    assert!(s.validate_write16(0x198, 0, 0xffff).is_ok());
    assert_eq!(
        s.validate_write16(0x19a, 0x30, 0xffff),
        Err(Error::Busy { core: 0 })
    );
    assert_eq!(s.read16(0x198).unwrap(), 0x0ffc);
    assert_eq!(s.snapshot(0).unwrap(), before);
    assert!(s.validate_write16(0x19a, 0x30, 0).is_ok());
    assert_eq!(
        s.validate_write16(0x1b0, 1, 0xffff),
        Err(Error::Busy { core: 0 })
    );
}

#[test]
fn partial_tsa_write_preserves_the_live_cursor_after_dma_instead_of_old_programmed_address() {
    let mut s = Spu2::new();
    address(&mut s, 0x1a8, 0x12345);
    attr(&mut s, 0, 0x20);
    s.begin_dma(0, Direction::ToSpu, 2).unwrap();
    s.advance_ee(EE_CLOCKS_PER_DMA_WORD * 2).unwrap();
    s.dma_write_word(0, 0x11223344).unwrap();
    s.dma_write_word(0, 0x55667788).unwrap();
    assert_eq!(s.snapshot(0).unwrap().tsa, 0x12349);
    s.write16(0x1aa, 0xab00, 0xff00).unwrap();
    assert_eq!(s.snapshot(0).unwrap().tsa, 0x1ab49);
    write(&mut s, 0x1a8, 3);
    assert_eq!(s.snapshot(0).unwrap().tsa, 0x3ab49);
    assert_eq!(s.read16(0x1aa).unwrap(), 0xab49);
    assert_eq!(s.read16(0x1a8).unwrap(), 3);
}

#[test]
fn volume_sweeps_advance_once_per_sample_even_for_inactive_voice_and_master() {
    let mut s = Spu2::new();
    attr(&mut s, 1, 0xc000);
    write(&mut s, 0x400, 0x8000); // voice0 left linear sweep from zero
    write(&mut s, 0x788, 0x8000); // master left sweep
    for expected in [14336, 28672, 32767] {
        s.advance_ee(EE_CLOCKS_PER_SAMPLE).unwrap();
        assert_eq!(s.read16(0x40c).unwrap(), expected);
        assert_eq!(s.read16(0x798).unwrap(), expected);
    }
    assert_eq!(s.snapshot(1).unwrap().active_voices, 0);
    assert_eq!(s.drain_audio(), vec![[0, 0]; 3]);
}

#[test]
fn signed_direct_voice_volume_inverts_one_channel_without_changing_decoder() {
    let mut s = Spu2::new();
    seed_block(&mut s, 0x8000, 0x0700, 0x7777);
    voice(&mut s, 1, 0, 0x8000);
    write(&mut s, 0x402, 0x4000); // -32768 direct right volume
    key_on(&mut s, 1, 1);
    s.advance_ee(12 * EE_CLOCKS_PER_SAMPLE).unwrap();
    let audio = s.drain_audio();
    assert!(audio.iter().any(|s| s[0] > 20000 && s[1] < -20000));
    assert!(audio.iter().all(|s| s[0] >= 0 && s[1] <= 0));
    for frame in audio.into_iter().skip(2) {
        assert!((i32::from(frame[0]) + i32::from(frame[1])).abs() <= 4);
    }
}

#[test]
fn dma_pause_adds_no_credit_and_resume_cannot_burst_using_paused_time() {
    let mut s = Spu2::new();
    address(&mut s, 0x1a8, 0x9000);
    attr(&mut s, 0, 0x20);
    s.begin_dma(0, Direction::ToSpu, 3).unwrap();
    assert_eq!(s.next_dma_event_ee(), Some(384));
    s.advance_ee(100).unwrap();
    assert_eq!(s.next_dma_event_ee(), Some(284));
    s.set_dma_clock_enabled(0, false);
    assert_eq!(s.next_dma_event_ee(), None);
    s.advance_ee(1000000).unwrap();
    assert_eq!(s.snapshot(0).unwrap().dma_credit, 100);
    assert!(!s.dma_write_word(0, 0x12345678).unwrap());
    assert_eq!(&s.ram()[0x9000..0x9006], &[0; 6]);
    s.set_dma_clock_enabled(0, true);
    assert_eq!(s.next_dma_event_ee(), Some(284));
    s.advance_ee(283).unwrap();
    assert!(!s.dma_write_word(0, 0x12345678).unwrap());
    s.advance_ee(1).unwrap();
    assert_eq!(s.next_dma_event_ee(), Some(1));
    assert!(s.dma_write_word(0, 0x12345678).unwrap());
    assert_eq!(&s.ram()[0x9000..0x9002], &[0x5678, 0x1234]);
    assert!(!s.dma_write_word(0, 0xdeadbeef).unwrap());
    assert_eq!(s.next_dma_event_ee(), Some(384));
    assert_eq!(s.snapshot(0).unwrap().dma_remaining, 2);
}

#[test]
fn dma_deadline_selects_enabled_cores_and_retains_a_previously_earned_word() {
    let mut s = Spu2::new();
    assert_eq!(s.next_dma_event_ee(), None);
    attr(&mut s, 0, 0x20);
    attr(&mut s, 1, 0x30);
    s.begin_dma(0, Direction::ToSpu, 2).unwrap();
    s.advance_ee(300).unwrap();
    s.begin_dma(1, Direction::FromSpu, 1).unwrap();
    assert_eq!(s.next_dma_event_ee(), Some(84));
    s.set_dma_clock_enabled(0, false);
    assert_eq!(s.next_dma_event_ee(), Some(384));
    s.advance_ee(384).unwrap();
    assert_eq!(s.snapshot(0).unwrap().dma_credit, 300);
    s.set_dma_clock_enabled(1, false);
    assert_eq!(s.next_dma_event_ee(), None);
    assert_eq!(s.dma_read_word(1).unwrap(), None); // pause gates acceptance too
    s.advance_ee(1000).unwrap();
    assert_eq!(s.snapshot(1).unwrap().dma_credit, 384);
    s.set_dma_clock_enabled(1, true);
    assert_eq!(s.next_dma_event_ee(), Some(1));
    assert_eq!(s.dma_read_word(1).unwrap(), Some(0));
    assert!(s.dma_complete(1));
    assert_eq!(s.next_dma_event_ee(), None); // completed jobs have no deadline
    s.set_dma_clock_enabled(0, true);
    assert_eq!(s.next_dma_event_ee(), Some(84));
    s.cancel_dma(0);
    assert_eq!(s.next_dma_event_ee(), None);
}

// Reverb on core 1, whose output is the device's: its input ring
// (0x2400/0x2600) holds constants, MMIX sends only that input to the reverb,
// and the registers make the reverb a pure delay that can be worked out by
// hand: IIR 0x7fff without a wall term into SAME, the first comb reading
// last step's SAME at full volume, both all-pass filters at volume 0 with a
// delay of one, so each passes on what it took a step earlier.
const AREA: u32 = 0x6e0;
const VOLUMES: u32 = 0x788;
const ESA: u32 = 0x4_0000;

fn reverb_setup(s: &mut Spu2, effects: bool) {
    // The PIO FIFO takes 32 halfwords at a time.
    for (ring, value) in [(0x2400, 0x1000), (0x2600, 0x2000)] {
        for chunk in (0..512).step_by(32) {
            pio(s, 1, ring + chunk, &[value; 32]);
        }
    }
    address(s, AREA, ESA);
    write(s, AREA + 0x5c, 4); // EEA: 0x4ffff
    for (reg, offset) in [
        (0x04, 1),     // FB_SRC_A, the first all-pass delay
        (0x08, 1),     // FB_SRC_B
        (0x0c, 0x100), // IIR_DEST_A0: left SAME
        (0x10, 0x900), // IIR_DEST_A1: right SAME
        (0x14, 0x0ff), // ACC_SRC_A0: left comb 1, last step's SAME
        (0x18, 0x8ff), // ACC_SRC_A1
        (0x24, 0x40),  // IIR_SRC_A0
        (0x28, 0x40),  // IIR_SRC_A1
        (0x2c, 0x200), // IIR_DEST_B0: left DIFF
        (0x30, 0xa00), // IIR_DEST_B1
        (0x44, 0x40),  // IIR_SRC_B1
        (0x48, 0x40),  // IIR_SRC_B0
        (0x4c, 0x300), // MIX_DEST_A0: left all-pass 1
        (0x50, 0xb00), // MIX_DEST_A1
        (0x54, 0x400), // MIX_DEST_B0: left all-pass 2
        (0x58, 0xc00), // MIX_DEST_B1
    ] {
        address(s, AREA + reg, offset);
    }
    for (reg, value) in [
        (0x14, 0x7fff), // IIR_ALPHA
        (0x16, 0x7fff), // ACC_COEF_A
        (0x24, 0x4000), // IN_COEF_L
        (0x26, 0x6000), // IN_COEF_R
    ] {
        write(s, VOLUMES + reg, value);
    }
    for (reg, value) in [
        (0, 0x3fff),
        (2, 0x3fff),
        (4, 0x7fff),
        (6, 0x7fff),
        (12, 0x7fff),
        (14, 0x7fff),
    ] {
        write(s, VOLUMES + reg, value); // MVOL, EVOL, BVOL (the input's)
    }
    write(s, 0x400 + 0x198, 0x30); // MMIX: the input, wet only
    attr(s, 1, if effects { 0xc080 } else { 0xc000 });
}

fn mul(x: i32, v: i32) -> i32 {
    (x * v) >> 15
}
fn clamp(x: i32) -> i32 {
    x.clamp(-0x8000, 0x7fff)
}

#[test]
fn reverb_runs_psx_spx_formula_over_the_work_area_at_half_rate() {
    let mut s = Spu2::new();
    reverb_setup(&mut s, true);
    s.drain_audio();
    let samples = 41;
    s.advance_ee(EE_CLOCKS_PER_SAMPLE * samples).unwrap();
    let audio = s.drain_audio();
    assert_eq!(audio.len(), samples as usize);
    // Per side: the input after BVOL, after IN_COEF; SAME per step; the
    // output three steps behind it.
    let steps = samples as usize / 2;
    for (side, (ring, in_coef, same_at)) in [(0x1000, 0x4000, 0x100), (0x2000, 0x6000, 0x900)]
        .into_iter()
        .enumerate()
    {
        let lin = mul(mul(ring, 0x7fff), in_coef);
        let mut same = vec![];
        let mut previous = 0;
        for _ in 0..steps {
            previous = clamp(mul(lin - previous, 0x7fff) + previous);
            same.push(previous);
        }
        for (k, &value) in same.iter().enumerate() {
            let word = (ESA + same_at + k as u32) as usize;
            assert_eq!(
                s.ram()[word] as i16 as i32,
                value,
                "side {side} SAME at step {k}"
            );
            // DIFF, 0x100 further, follows the same recurrence without a wall.
            assert_eq!(
                s.ram()[word + 0x100] as i16 as i32,
                value,
                "side {side} DIFF at step {k}"
            );
        }
        for (n, sample) in audio.iter().enumerate() {
            // Sample 2k+1 runs step k; sample 2k+2 holds it.
            let out = match n.checked_sub(1).map(|m| m / 2) {
                Some(k) if k >= 3 => mul(same[k - 3], 0x7fff),
                _ => 0,
            };
            let expected = clamp(mul(clamp(mul(out, 0x7fff)), 0x7ffe));
            assert_eq!(i32::from(sample[side]), expected, "side {side} sample {n}");
        }
    }
    assert!(audio.iter().any(|s| s[0] != 0 && s[1] != 0));
}

#[test]
fn reverb_with_effects_disabled_neither_writes_nor_sounds() {
    let mut s = Spu2::new();
    reverb_setup(&mut s, false);
    let before = s.ram()[ESA as usize..ESA as usize + 0x1000].to_vec();
    s.drain_audio();
    s.advance_ee(EE_CLOCKS_PER_SAMPLE * 16).unwrap();
    assert!(s.drain_audio().iter().all(|s| *s == [0, 0]));
    assert_eq!(&s.ram()[ESA as usize..ESA as usize + 0x1000], &before[..]);
}

#[test]
fn reverb_position_wraps_within_esa_and_eea() {
    let mut s = Spu2::new();
    reverb_setup(&mut s, true);
    // Sixteen halfwords at the end of the 0x4xxxx block, offsets inside it.
    address(&mut s, AREA, 0x4_fff0);
    for reg in (0x04..=0x58).step_by(4) {
        address(&mut s, AREA + reg, reg / 4 % 16);
    }
    let before = s.ram().to_vec();
    s.advance_ee(EE_CLOCKS_PER_SAMPLE * 200).unwrap();
    let ram = s.ram();
    for word in 0x2800..RAM_BYTES / 2 {
        if !(0x4_fff0..=0x4_ffff).contains(&word) {
            assert_eq!(
                ram[word], before[word],
                "the reverb wrote outside its area at {word:#x}"
            );
        }
    }
    assert!(ram[0x4_fff0..=0x4_ffff].iter().any(|&h| h != 0));
}

// AutoDMA on core 1, whose output is the device's: two blocks of a ramp,
// each 0x100 halfwords for the left side, then 0x100 for the right.
fn ramp(block: u32, n: u32) -> u16 {
    (block << 12 | n) as u16
}
/// Steps one sample at a time, offering the DMA its next word whenever it
/// may take one; the sample at which each word went in.
fn feed(s: &mut Spu2, core: usize, words: &[u32], samples: u64) -> Vec<u64> {
    let mut accepted = vec![];
    for sample in 0..samples {
        for _ in 0..EE_CLOCKS_PER_SAMPLE / EE_CLOCKS_PER_DMA_WORD {
            s.advance_ee(EE_CLOCKS_PER_DMA_WORD).unwrap();
            if accepted.len() < words.len()
                && s.dma_write_word(core, words[accepted.len()]).unwrap()
            {
                accepted.push(sample);
            }
        }
    }
    accepted
}

#[test]
fn autodma_fills_the_input_ring_half_by_half_as_playback_frees_it() {
    let mut s = Spu2::new();
    let words: Vec<u32> = (0..2)
        .flat_map(|block| {
            (0..0x200)
                .step_by(2)
                .map(move |n| u32::from(ramp(block, n)) | u32::from(ramp(block, n + 1)) << 16)
        })
        .collect();
    write(&mut s, 0x5b0, 2); // ADMAS: core 1
    write(&mut s, 0x400 + 0x198, 0xc0); // MMIX: the input, dry
    for (reg, value) in [(0, 0x3fff), (2, 0x3fff), (12, 0x7fff), (14, 0x7fff)] {
        write(&mut s, 0x788 + reg, value); // MVOL and BVOL
    }
    attr(&mut s, 1, 0xc000); // libsd clears the transfer mode for AutoDMA
    s.begin_dma(1, Direction::ToSpu, words.len() as u32)
        .unwrap();
    let accepted = feed(&mut s, 1, &words, 300);
    assert_eq!(accepted.len(), words.len());
    // Playback starts in half 0, so the first block goes to half 1 at once,
    // the second only once playback enters half 1 (sample 256), into half 0.
    assert!(accepted[0x100 - 1] < 32, "block 0 went in at the DMA rate");
    assert!(
        accepted[0x100] >= 256,
        "block 1 waited for its half: {}",
        accepted[0x100]
    );
    assert!(s.dma_complete(1));
    let ram = s.ram();
    for n in 0..0x100u32 {
        let left = 0x2400 + n as usize;
        let right = 0x2600 + n as usize;
        assert_eq!(ram[left + 256], ramp(0, n), "block 0 left");
        assert_eq!(ram[right + 256], ramp(0, 0x100 + n), "block 0 right");
        assert_eq!(ram[left], ramp(1, n), "block 1 left");
        assert_eq!(ram[right], ramp(1, 0x100 + n), "block 1 right");
    }
    // What played from sample 256 on is block 0, through BVOL and MVOL.
    let audio = s.drain_audio();
    let out = |value: u16| ((((i32::from(value as i16) * 0x7fff) >> 15) * 0x7ffe) >> 15) as i16;
    for (n, sample) in audio.iter().enumerate().take(300).skip(256) {
        let i = (n - 256) as u32;
        assert_eq!(
            *sample,
            [out(ramp(0, i)), out(ramp(0, 0x100 + i))],
            "sample {n}"
        );
    }
}

#[test]
fn current_volume_registers_at_0xb60_are_kept_and_the_gap_below_them_is_not_a_register() {
    // libsd zeroes 0xB60/0xB62 of each core's 0x28-byte block at start-up; they read back as
    // written and change nothing else.
    let mut s = Spu2::new();
    let before = s.snapshot(0).unwrap();
    for offset in [0xb60, 0xb62, 0xb88, 0xb8a, 0xbae] {
        write(&mut s, offset, 0x1234);
        assert_eq!(s.read16(offset), Ok(0x1234), "offset {offset:#x}");
        write(&mut s, offset, 0);
        assert_eq!(s.read16(offset), Ok(0));
    }
    assert_eq!(s.snapshot(0).unwrap(), before);
    for offset in [0x800, 0xb5e, 0xbb0, 0xc00] {
        assert_eq!(
            s.write16(offset, 1, 0xffff),
            Err(Error::Register { offset })
        );
    }
}
