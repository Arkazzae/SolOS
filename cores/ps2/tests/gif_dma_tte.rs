//! GIF's functional tag-marked DMA profile keeps DMAtags outside the GS packet
//! decoder. These original fixtures verify payload and DMA state, not precise
//! hardware tag/FIFO timing. VIF TTE words remain covered in vif_bus.rs.
use ps2::Memory;

const DMA: u32 = 0x1000_a000;
const CONTROL: u32 = 0x1000_e000;
const STATUS: u32 = 0x1000_e010;
const COLOR: u32 = 0x8033_2211;
const SECOND_COLOR: u32 = 0x8077_6655;
const LABEL: u32 = 0x5a19_ef20;
// Numeric observation from Ace's first CNT9 tag: VIF NOP / DIRECT9. The GS
// packet begins in the following qword; these words are not GIF payload.
const VIF_WORDS: u64 = 0x5000_0009_0000_0000;
// If a wrong adapter zero-extended this upper half into a GIF word, it would
// start a real one-loop packet with PRE/PRIM rather than harmless padding.
const GIF_POISON: u64 = 0x1000_4000_0000_0001;

fn sprite(color: u32) -> Vec<u128> {
    let xy = |x: u64, y: u64| (x * 16) | ((y * 16) << 16);
    let writes = [
        (0x4c, 1u64 << 16), // 64-pixel framebuffer, PSMCT32.
        (0x40, (63 << 16) | (63 << 48)),
        (0x4e, 32 | (1 << 32)), // Depth writes masked.
        (0, 6),                 // Sprite primitive.
        (1, u64::from(color)),
        (5, xy(2, 3)),
        (5, xy(8, 9)),
        (0x62, u64::from(LABEL) | (u64::from(u32::MAX) << 32)),
    ];
    let mut data = vec![8 | (1 << 15) | (1u128 << 60) | (14u128 << 64)];
    data.extend(writes.map(|(register, value)| u128::from(value) | (register as u128) << 64));
    data
}
fn put(memory: &mut Memory, address: u32, data: &[u128]) {
    for (i, &quad) in data.iter().enumerate() {
        memory.write_u128(address + i as u32 * 16, quad).unwrap();
    }
}
fn tag(count: u16, id: u8, target: u32, upper: u64, irq: bool) -> u128 {
    u128::from(count)
        | (u128::from(id) << 28)
        | (u128::from(irq) << 31)
        | (u128::from(target) << 32)
        | (u128::from(upper) << 64)
}
fn start(memory: &mut Memory, chcr: u32) {
    memory.write_u32(CONTROL, 1).unwrap();
    memory.write_u32(DMA, chcr).unwrap();
}
fn state_without_tte(memory: &Memory) -> [u32; 8] {
    let channel = memory.hardware.dma[2];
    [
        channel.chcr & !0x40,
        channel.madr,
        channel.qwc,
        channel.tadr,
        channel.asr[0],
        channel.asr[1],
        channel.sadr,
        memory.hardware.dma_stat,
    ]
}
fn no_phantom_packet(memory: &Memory) {
    for path in 1..=3 {
        assert!(
            !memory.gs.gif_busy(path),
            "phantom payload remains in PATH{path}"
        );
    }
}
fn verify_pixels(memory: &Memory, color: u32, draws: u64) {
    for y in 0..12 {
        for x in 0..12 {
            let expected = if (2..8).contains(&x) && (3..9).contains(&y) {
                color
            } else {
                0
            };
            assert_eq!(
                memory.gs.read_pixel(0, 64, 0, x, y).unwrap(),
                expected,
                "pixel {x},{y}"
            );
        }
    }
    assert_eq!(
        memory.gs.draws(),
        draws,
        "one drawing kick per actual sprite"
    );
    assert_eq!(
        memory.read_u64(0x1200_1080).unwrap() >> 32,
        u64::from(LABEL)
    );
    no_phantom_packet(memory);
}
fn verify_done(memory: &Memory, madr: u32, tadr: u32, tag_field: u32) {
    let channel = memory.hardware.dma[2];
    assert_eq!(channel.chcr & 0x100, 0);
    assert_eq!(channel.chcr >> 16, tag_field);
    assert_eq!((channel.madr, channel.qwc, channel.tadr), (madr, 0, tadr));
    assert_eq!(memory.hardware.dma_stat & 4, 4);
    assert_eq!(memory.device_error, None);
}
fn cnt_ref_end(memory: &mut Memory) {
    let data = sprite(COLOR);
    memory
        .write_u128(0x1000, tag(4, 1, 0, VIF_WORDS, false))
        .unwrap();
    put(memory, 0x1010, &data[..4]);
    memory
        .write_u128(0x1050, tag(5, 3, 0x3000, GIF_POISON, false))
        .unwrap();
    put(memory, 0x3000, &data[4..]);
    memory
        .write_u128(0x1060, tag(0, 7, 0, u64::MAX, false))
        .unwrap();
    memory.write_u32(DMA + 0x30, 0x1000).unwrap();
}

#[test]
fn cnt_ref_end_with_poisoned_tags_matches_without_tte_in_pixels_and_dma_state() {
    let mut reference = None;
    for tte in [0, 0x40] {
        let mut memory = Memory::new();
        cnt_ref_end(&mut memory);
        start(&mut memory, 0x105 | tte);
        verify_pixels(&memory, COLOR, 1);
        verify_done(&memory, 0x1070, 0x1070, 0x7000);
        assert_eq!(memory.hardware.dma[2].asr, [0, 0]);
        assert_eq!(memory.hardware.dma[2].chcr & 0x40, tte);
        let state = state_without_tte(&memory);
        if let Some(expected) = reference {
            assert_eq!(state, expected);
        } else {
            reference = Some(state);
        }
    }
}

#[test]
fn normal_101_and_141_transfer_only_qwc_and_never_fetch_the_unmapped_tadr() {
    let mut reference = None;
    for chcr in [0x101, 0x141] {
        let mut memory = Memory::new();
        put(&mut memory, 0x2000, &sprite(COLOR));
        // Not mapped RAM: a normal transfer must never try to read this tag.
        memory.write_u32(DMA + 0x30, 0x0fff_f000).unwrap();
        memory.write_u32(DMA + 0x10, 0x2000).unwrap();
        memory.write_u32(DMA + 0x20, 9).unwrap();
        start(&mut memory, chcr);
        verify_pixels(&memory, COLOR, 1);
        verify_done(&memory, 0x2090, 0x0fff_f000, 0);
        assert_eq!(memory.hardware.dma[2].chcr & 0x40, chcr & 0x40);
        let state = state_without_tte(&memory);
        if let Some(expected) = reference {
            assert_eq!(state, expected);
        } else {
            reference = Some(state);
        }
    }
}

#[test]
fn nested_call_ret_and_zero_count_tags_cannot_insert_gif_words_between_payload_extents() {
    for tte in [0, 0x40] {
        let mut memory = Memory::new();
        let data = sprite(COLOR);
        for (address, quad) in [
            (0x1000, tag(0, 1, 0, u64::MAX, false)),
            (0x1010, tag(0, 5, 0x2000, GIF_POISON, false)),
            (0x2000, tag(0, 5, 0x3000, VIF_WORDS, false)),
            (0x3000, tag(4, 1, 0, GIF_POISON, false)),
            (0x3050, tag(0, 6, 0, u64::MAX, false)),
            (0x2010, tag(5, 6, 0, VIF_WORDS, false)),
            (0x1020, tag(0, 7, 0, GIF_POISON, false)),
        ] {
            memory.write_u128(address, quad).unwrap();
        }
        put(&mut memory, 0x3010, &data[..4]);
        put(&mut memory, 0x2020, &data[4..]);
        memory.write_u32(DMA + 0x30, 0x1000).unwrap();
        start(&mut memory, 0x105 | tte);
        verify_pixels(&memory, COLOR, 1);
        verify_done(&memory, 0x1030, 0x1030, 0x7000);
        assert_eq!(memory.hardware.dma[2].chcr & 0x30, 0);
        assert_eq!(memory.hardware.dma[2].asr, [0x1020, 0x2010]);
    }
}

#[test]
fn irq_tie_completes_the_cnt9_payload_before_stopping_and_restart_reads_the_next_tag() {
    let mut memory = Memory::new();
    memory
        .write_u128(0x1000, tag(9, 1, 0, VIF_WORDS, true))
        .unwrap();
    put(&mut memory, 0x1010, &sprite(COLOR));
    memory
        .write_u128(0x10a0, tag(9, 7, 0, GIF_POISON, false))
        .unwrap();
    put(&mut memory, 0x10b0, &sprite(SECOND_COLOR));
    memory.write_u32(DMA + 0x30, 0x1000).unwrap();
    start(&mut memory, 0x1c5);
    verify_pixels(&memory, COLOR, 1);
    verify_done(&memory, 0x10a0, 0x10a0, 0x9000);
    // Clearing only CIS2 and restarting at the untouched TADR executes the
    // second real packet, rather than replaying the IRQ tag or any tag data.
    memory.write_u32(STATUS, 4).unwrap();
    assert_eq!(memory.hardware.dma_stat & 4, 0);
    memory.write_u32(DMA, 0x145).unwrap();
    verify_pixels(&memory, SECOND_COLOR, 2);
    verify_done(&memory, 0x1140, 0x1140, 0x7000);
}

#[test]
fn gif_pause_and_path3_mask_retain_the_unread_tte_chain_until_explicit_resume() {
    for (register, pause) in [(0x1000_3000, 8), (0x1000_3010, 1)] {
        let mut memory = Memory::new();
        cnt_ref_end(&mut memory);
        memory.write_u32(register, pause).unwrap();
        start(&mut memory, 0x145);
        let saved = state_without_tte(&memory);
        assert_ne!(memory.hardware.dma[2].chcr & 0x100, 0);
        assert_eq!(memory.hardware.dma[2].tadr, 0x1000);
        assert_eq!(memory.hardware.dma_stat & 4, 0);
        for _ in 0..4 {
            memory.advance(8);
            assert_eq!(memory.device_error, None);
            assert_eq!(state_without_tte(&memory), saved);
            assert_eq!(memory.gs.draws(), 0);
            assert_eq!(memory.read_u64(0x1200_1080).unwrap() >> 32, 0);
            no_phantom_packet(&memory);
        }
        memory.write_u32(register, 0).unwrap();
        memory.advance(1);
        verify_pixels(&memory, COLOR, 1);
        verify_done(&memory, 0x1070, 0x1070, 0x7000);
        let done = state_without_tte(&memory);
        memory.advance(100);
        assert_eq!(state_without_tte(&memory), done);
        assert_eq!(memory.gs.draws(), 1, "resume must not replay payload");
    }
}

#[test]
fn pause_mid_gif_packet_preserves_parser_progress_and_does_not_replay_the_dma_tag() {
    let mut memory = Memory::new();
    // One long PACKED NOP packet crosses the bounded DMA quantum, followed by
    // a real sprite. Pausing must retain both decoder and DMA progress.
    let mut data = vec![80 | (1 << 15) | (1u128 << 60) | (15u128 << 64)];
    data.extend([0u128; 80]);
    data.extend(sprite(COLOR));
    assert_eq!(data.len(), 90);
    memory
        .write_u128(0x1000, tag(90, 7, 0, GIF_POISON, false))
        .unwrap();
    put(&mut memory, 0x1010, &data);
    memory.write_u32(DMA + 0x30, 0x1000).unwrap();
    start(&mut memory, 0x145);
    let channel = memory.hardware.dma[2];
    assert!(channel.qwc > 0 && channel.qwc < 90);
    assert!(memory.gs.gif_busy(3));
    assert_eq!(memory.gs.draws(), 0);
    memory.write_u32(0x1000_3000, 8).unwrap();
    let saved = state_without_tte(&memory);
    memory.advance(100);
    assert_eq!(state_without_tte(&memory), saved);
    assert_eq!(memory.device_error, None);
    assert!(memory.gs.gif_busy(3));
    assert_eq!(memory.hardware.dma_stat & 4, 0);
    memory.write_u32(0x1000_3000, 0).unwrap();
    for _ in 0..16 {
        if memory.hardware.dma[2].chcr & 0x100 == 0 {
            break;
        }
        memory.advance(1);
        assert_eq!(memory.device_error, None);
    }
    verify_pixels(&memory, COLOR, 1);
    verify_done(&memory, 0x15b0, 0x15b0, 0x7000);
}

#[test]
fn zero_count_end_with_a_tag_that_resembles_gif_data_cannot_create_a_phantom_packet() {
    let mut memory = Memory::new();
    memory
        .write_u128(0x1000, tag(0, 7, 0, GIF_POISON, false))
        .unwrap();
    memory.write_u32(DMA + 0x30, 0x1000).unwrap();
    start(&mut memory, 0x145);
    verify_done(&memory, 0x1010, 0x1010, 0x7000);
    assert_eq!(memory.gs.draws(), 0);
    assert_eq!(memory.read_u64(0x1200_1080).unwrap() >> 32, 0);
    assert_eq!(memory.gs.read_pixel(0, 64, 0, 2, 3).unwrap(), 0);
    no_phantom_packet(&memory);
}

#[test]
fn gif_stat_reflects_mode_imt_vif_maskpath3_and_pause() {
    let mut memory = Memory::new();
    assert_eq!(memory.read_u32(0x1000_3020).unwrap(), 0);

    // GIF_MODE = 4 (IMT = 1, M3R = 0)
    memory.write_u32(0x1000_3010, 4).unwrap();
    assert_eq!(memory.read_u32(0x1000_3020).unwrap(), 4);

    // VIF1 executes MSKPATH3(1) setting vif_mask_path3 -> GIF_STAT = 4 | 2 = 6
    memory.hardware.vif_mask_path3 = true;
    assert_eq!(memory.read_u32(0x1000_3020).unwrap(), 6);

    // VIF1 FBRST reset (bit 0 write to 0x1000_3c10) clears vif_mask_path3
    memory.write_u32(0x1000_3c10, 1).unwrap();
    assert!(!memory.hardware.vif_mask_path3);
    assert_eq!(memory.read_u32(0x1000_3020).unwrap(), 4);

    // GIF_CTRL reset (bit 0 write to 0x1000_3000) resets GIF registers and status
    memory.write_u32(0x1000_3000, 1).unwrap();
    assert_eq!(memory.read_u32(0x1000_3010).unwrap(), 0);
    assert_eq!(memory.read_u32(0x1000_3020).unwrap(), 0);
}

#[test]
fn the_direction_bit_does_not_matter_to_the_gif_channel() {
    // Only VIF1 and SIF2 read CHCR.DIR; Jak and Daxter starts its GIF chain with it clear.
    let mut reference: Option<[u32; 8]> = None;
    for chcr in [0x105, 0x104] {
        let mut memory = Memory::new();
        cnt_ref_end(&mut memory);
        start(&mut memory, chcr);
        verify_pixels(&memory, COLOR, 1);
        verify_done(&memory, 0x1070, 0x1070, 0x7000);
        let state = state_without_tte(&memory);
        if let Some(expected) = reference {
            assert_eq!(state[1..], expected[1..]);
        } else {
            reference = Some(state);
        }
    }
}
