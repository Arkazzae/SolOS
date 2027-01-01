use ps2::vif::{QUEUE_CAPACITY, VifError};
use ps2::{Memory, MemoryError};

const VIF0: u32 = 0x1000_3800;
const VIF1: u32 = 0x1000_3c00;
const FIFO0: u32 = 0x1000_4000;
const FIFO1: u32 = 0x1000_5000;
const DMA0: u32 = 0x1000_8000;
const DMA1: u32 = 0x1000_9000;
const D_CTRL: u32 = 0x1000_e000;
const D_STAT: u32 = 0x1000_e010;
const I_STAT: u32 = 0x1000_f000;
const I_MASK: u32 = 0x1000_f010;
const UPPER_NOP: u32 = 0x2ff;

#[test]
fn vu_pipeline_debt_keeps_bus_busy_and_defers_external_irq_until_completion() {
    let mut bus = Memory::new();
    // E+DIV, followed by a D-interrupt NOP. Stopping drains the pending Q
    // pipeline; the functional pair interpreter computes through cycle seven.
    for (offset, word) in [0x8000_03bc, 0x4000_02ff, 0x8000_033c, 0x1000_02ff]
        .into_iter()
        .enumerate()
    {
        bus.write_u32(0x1100_0000 + offset as u32 * 4, word)
            .unwrap();
    }
    bus.write_vu_control(28, 4).unwrap(); // Enable D interrupt, no reset.
    bus.vu[0].start_micro(0).unwrap();
    bus.advance(2);
    assert!(bus.vu_busy(0));
    assert_eq!(bus.read_vu_control(29) & 1, 1);
    assert_eq!(bus.hardware.intc_stat & (1 << 6), 0);
    for _ in 2..6 {
        bus.advance(1);
        assert!(bus.vu_busy(0));
        assert_eq!(bus.hardware.intc_stat & (1 << 6), 0);
    }
    bus.advance(1);
    assert!(!bus.vu_busy(0));
    assert_eq!(bus.read_vu_control(29) & 1, 0);
    assert_ne!(bus.hardware.intc_stat & (1 << 6), 0);
    assert_eq!(bus.device_error, None);
}

fn vifcode(command: u8, count: u8, immediate: u16) -> u32 {
    u32::from(command) << 24 | u32::from(count) << 16 | u32::from(immediate)
}
fn quad(words: &[u32]) -> u128 {
    words.iter().enumerate().fold(0, |result, (lane, word)| {
        result | u128::from(*word) << (lane * 32)
    })
}
fn pack(mut words: Vec<u32>) -> Vec<u128> {
    words.resize(words.len().next_multiple_of(4), 0);
    words.chunks_exact(4).map(quad).collect()
}
fn words(quad: u128) -> [u32; 4] {
    std::array::from_fn(|lane| (quad >> (lane * 32)) as u32)
}
fn put(memory: &mut Memory, address: u32, quads: &[u128]) {
    for (index, value) in quads.iter().enumerate() {
        memory
            .write_u128(address + index as u32 * 16, *value)
            .unwrap();
    }
}
fn fifo(memory: &mut Memory, address: u32, quads: &[u128]) {
    for value in quads {
        memory.write_u128(address, *value).unwrap();
    }
}
fn direct(memory: &mut Memory, packet: &[u128]) {
    let mut stream = vec![vifcode(0x50, 0, packet.len() as u16)];
    for item in packet {
        stream.extend(words(*item));
    }
    fifo(memory, FIFO1, &pack(stream));
}
fn ad_packet(registers: &[(u8, u64)]) -> Vec<u128> {
    let mut packet = vec![registers.len() as u128 | (1 << 15) | (1u128 << 60) | (14u128 << 64)];
    packet.extend(
        registers
            .iter()
            .map(|&(register, value)| u128::from(value) | u128::from(register) << 64),
    );
    packet
}
fn iaddi(register: u32, immediate: u32) -> u32 {
    0x8000_0032 | register << 16 | (immediate & 31) << 6
}
fn xgkick(register: u32) -> u32 {
    0x8000_06fc | register << 11
}

fn sprite_packet() -> Vec<u128> {
    let xy = |x: u64, y: u64| (x * 16) | ((y * 16) << 16);
    let values = [
        (0x4c, 1u64 << 16),
        (0x40, (63 << 16) | (63 << 48)),
        (0x4e, 32 | (1 << 32)),
        (0x00, 6),
        (0x01, 0x8066_4422),
        (0x05, xy(2, 3)),
        (0x05, xy(8, 9)),
    ];
    let mut packet = vec![7 | (1 << 15) | (1u128 << 60) | (14u128 << 64)];
    packet.extend(values.map(|(register, value)| u128::from(value) | (register as u128) << 64));
    packet
}

fn drawing_stream() -> Vec<u128> {
    let packet = sprite_packet();
    let mut stream = vec![vifcode(1, 0, 0x0101), vifcode(0x6c, packet.len() as u8, 0)];
    for item in packet {
        stream.extend(words(item));
    }
    // E's following pair must run: it performs XGKICK. The third pair must
    // remain unexecuted, which is visible in VI2 and in the final TPC.
    stream.push(vifcode(0x4a, 3, 0));
    stream.extend([
        iaddi(1, 1),
        UPPER_NOP | 0x4000_0000,
        xgkick(0),
        UPPER_NOP,
        iaddi(2, 9),
        UPPER_NOP,
    ]);
    stream.push(vifcode(0x14, 0, 0));
    pack(stream)
}

fn advance_drawing(memory: &mut Memory) {
    assert!(memory.vu[1].running());
    assert_eq!(memory.gs.draws(), 0);
    memory.advance(1);
    assert_eq!(memory.device_error, None);
    assert!(memory.vu[1].running());
    assert_eq!(memory.vu[1].control(1), 1);
    assert_eq!(memory.gs.draws(), 0);
    memory.advance(1);
    assert_eq!(memory.device_error, None);
    assert!(!memory.vu[1].running());
    assert_eq!(memory.vu[1].control(2), 0);
    assert_eq!(memory.gs.draws(), 1);
    for y in 0..12 {
        for x in 0..12 {
            let expected = if (2..8).contains(&x) && (3..9).contains(&y) {
                0x8066_4422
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
    memory.write_u64(0x1200_0000, 1).unwrap();
    memory.write_u64(0x1200_0070, 1 << 9).unwrap();
    memory
        .write_u64(0x1200_0080, (63 << 32) | (63 << 44))
        .unwrap();
    let frame = memory.gs.display_frame().unwrap();
    assert_eq!((frame.width, frame.height), (64, 64));
    assert_eq!(frame.pixels[3 * 64 + 2], 0xff66_4422);
    assert_eq!(frame.pixels[3 * 64 + 8], 0xff00_0000);
}

#[test]
fn fifo_uploads_unpack_and_microcode_then_the_e_delay_pair_kicks_a_real_gs_sprite() {
    let mut memory = Memory::new();
    let stream = drawing_stream();
    fifo(&mut memory, FIFO1, &stream);
    assert_eq!(memory.read_u128(0x1100_c000).unwrap(), sprite_packet()[0]);
    assert_eq!(memory.read_u32(0x1100_8000).unwrap(), iaddi(1, 1));
    assert_eq!(
        memory.read_u32(0x1100_8004).unwrap(),
        UPPER_NOP | 0x4000_0000
    );
    assert_eq!(memory.read_u32(VIF1 + 0x60).unwrap(), 0);
    assert_eq!(memory.vif[1].queued_bytes(), 0);
    advance_drawing(&mut memory);
}

#[test]
fn normal_vif1_dma_keeps_str_while_disabled_then_completes_and_raises_w1c_dma_irq() {
    let mut memory = Memory::new();
    let stream = drawing_stream();
    put(&mut memory, 0x2000, &stream);
    memory.write_u32(D_STAT, 1 << 17).unwrap();
    memory.write_u32(DMA1 + 0x10, 0x2000).unwrap();
    memory.write_u32(DMA1 + 0x20, stream.len() as u32).unwrap();
    memory.write_u32(DMA1, 0x101).unwrap();
    assert_eq!(memory.read_u32(DMA1).unwrap() & 0x100, 0x100);
    assert_eq!(memory.read_u32(DMA1 + 0x20).unwrap(), stream.len() as u32);
    assert!(!memory.vu[1].running());
    memory.write_u32(D_CTRL, 1).unwrap();
    assert_eq!(memory.read_u32(DMA1).unwrap() & 0x100, 0);
    assert_eq!(memory.read_u32(DMA1 + 0x20).unwrap(), 0);
    assert_eq!(
        memory.read_u32(DMA1 + 0x10).unwrap(),
        0x2000 + stream.len() as u32 * 16
    );
    assert_eq!(memory.read_u32(D_STAT).unwrap() & 0x0002_0002, 0x0002_0002);
    assert_eq!(memory.hardware.irq_lines() & 0x800, 0x800);
    memory.write_u32(D_STAT, 2).unwrap();
    assert_eq!(memory.read_u32(D_STAT).unwrap() & 0x0002_0002, 0x0002_0000);
    assert_eq!(memory.hardware.irq_lines() & 0x800, 0);
    memory.write_u32(D_STAT, 1 << 17).unwrap();
    assert_eq!(memory.read_u32(D_STAT).unwrap() & 0x0002_0002, 0);
    advance_drawing(&mut memory);
}

#[test]
fn cnt_ref_end_chain_preserves_one_vif_stream_across_payload_and_microcode_splits() {
    let mut memory = Memory::new();
    let stream = drawing_stream();
    assert_eq!(stream.len(), 11);
    memory.write_u128(0x1000, 4 | (1 << 28)).unwrap();
    put(&mut memory, 0x1010, &stream[..4]);
    memory
        .write_u128(0x1050, 4 | (3 << 28) | (0x3000u128 << 32))
        .unwrap();
    put(&mut memory, 0x3000, &stream[4..8]);
    memory.write_u128(0x1060, 3 | (7 << 28)).unwrap();
    put(&mut memory, 0x1070, &stream[8..]);
    memory.write_u32(D_CTRL, 1).unwrap();
    memory.write_u32(DMA1 + 0x30, 0x1000).unwrap();
    memory.write_u32(DMA1, 0x105).unwrap();
    assert_eq!(memory.read_u32(DMA1).unwrap() & 0x100, 0);
    assert_eq!(memory.read_u32(DMA1 + 0x30).unwrap(), 0x10a0);
    assert_eq!(memory.read_u32(DMA1 + 0x10).unwrap(), 0x10a0);
    assert_eq!(memory.read_u32(D_STAT).unwrap() & 2, 2);
    advance_drawing(&mut memory);
}

#[test]
fn vif0_and_vif1_chain_tte_forward_only_the_tags_upper_two_words() {
    for (unit, registers, dma, data_base) in
        [(0, VIF0, DMA0, 0x1100_4000), (1, VIF1, DMA1, 0x1100_c000)]
    {
        let mut memory = Memory::new();
        let code0 = vifcode(1, 0, 0x0101);
        let code1 = vifcode(0x6c, 1, 3);
        let tag = 1 | (0x2000u128 << 32) | (u128::from(code0) << 64) | (u128::from(code1) << 96);
        memory.write_u128(0x1000, tag).unwrap(); // REFE, one source qword.
        memory.write_u128(0x2000, quad(&[11, 22, 33, 44])).unwrap();
        memory.write_u32(D_CTRL, 1).unwrap();
        memory.write_u32(dma + 0x30, 0x1000).unwrap();
        memory.write_u32(dma, 0x145).unwrap();
        assert_eq!(
            memory.read_u128(data_base + 3 * 16).unwrap(),
            quad(&[11, 22, 33, 44])
        );
        assert_eq!(memory.read_u32(registers + 0x80).unwrap(), code1);
        assert_eq!(memory.read_u32(dma + 0x30).unwrap(), 0x1010);
        assert_eq!(memory.read_u32(dma + 0x10).unwrap(), 0x2010);
        assert_eq!(memory.read_u32(dma).unwrap() & 0x100, 0);
        assert_ne!(memory.read_u32(D_STAT).unwrap() & (1 << unit), 0);
    }
}

#[test]
fn tag_irq_with_tie_stops_after_the_tag_payload_and_does_not_consume_the_next_tag() {
    let mut memory = Memory::new();
    memory
        .write_u128(0x1000, 1 | (1 << 28) | (1 << 31))
        .unwrap();
    memory
        .write_u128(0x1010, quad(&[vifcode(7, 0, 11), 0, 0, 0]))
        .unwrap();
    memory.write_u128(0x1020, 1 | (7 << 28)).unwrap();
    memory
        .write_u128(0x1030, quad(&[vifcode(7, 0, 22), 0, 0, 0]))
        .unwrap();
    memory.write_u32(D_CTRL, 1).unwrap();
    memory.write_u32(DMA0 + 0x30, 0x1000).unwrap();
    memory.write_u32(DMA0, 0x185).unwrap();
    assert_eq!(memory.read_u32(VIF0 + 0x30).unwrap(), 11);
    assert_eq!(memory.read_u32(DMA0 + 0x30).unwrap(), 0x1020);
    assert_eq!(memory.read_u32(DMA0 + 0x10).unwrap(), 0x1020);
    assert_eq!(memory.read_u32(DMA0).unwrap() & 0x100, 0);
    assert_ne!(memory.read_u32(D_STAT).unwrap() & 1, 0);
}

#[test]
fn vif_interrupt_stalls_following_payload_and_intc_ack_does_not_ack_the_vif() {
    let mut memory = Memory::new();
    memory.write_u32(I_MASK, 1 << 5).unwrap();
    memory
        .write_u128(
            FIFO1,
            quad(&[vifcode(0x80, 0, 0), vifcode(0x20, 0, 0), 0x1234_5678, 0]),
        )
        .unwrap();
    assert_eq!(memory.read_u32(VIF1).unwrap() & 0xc02, 0xc02);
    assert_eq!(memory.read_u32(VIF1 + 0x70).unwrap(), 0);
    assert_eq!(memory.read_u32(I_STAT).unwrap() & (1 << 5), 1 << 5);
    assert_eq!(memory.hardware.irq_lines() & 0x400, 0x400);
    memory.write_u32(I_STAT, 1 << 5).unwrap();
    assert_eq!(memory.read_u32(I_STAT).unwrap() & (1 << 5), 0);
    assert_ne!(memory.read_u32(VIF1).unwrap() & 0xc00, 0);
    assert_eq!(memory.vif[1].queued_bytes(), 12);
    memory.write_u32(VIF1 + 0x10, 8).unwrap();
    assert_eq!(memory.read_u32(VIF1 + 0x70).unwrap(), 0x1234_5678);
    assert_eq!(memory.read_u32(VIF1).unwrap() & 0xc00, 0);
    assert_eq!(memory.vif[1].queued_bytes(), 0);
}

#[test]
fn dma_backpressure_retains_str_qwc_and_madr_at_the_bounded_staging_capacity() {
    let mut memory = Memory::new();
    memory.write_u32(VIF1 + 0x10, 2).unwrap(); // Force-break before accepting data.
    memory.write_u32(D_CTRL, 1).unwrap();
    let count = (QUEUE_CAPACITY / 16 + 16) as u32;
    memory.write_u32(DMA1 + 0x10, 0x2000).unwrap();
    memory.write_u32(DMA1 + 0x20, count).unwrap();
    memory.write_u32(DMA1, 0x101).unwrap();
    for _ in 0..80 {
        memory.advance(1);
    }
    assert_eq!(memory.device_error, None);
    assert_eq!(memory.vif[1].queued_bytes(), QUEUE_CAPACITY);
    assert_eq!(memory.read_u32(DMA1 + 0x20).unwrap(), 16);
    assert_eq!(
        memory.read_u32(DMA1 + 0x10).unwrap(),
        0x2000 + QUEUE_CAPACITY as u32
    );
    assert_ne!(memory.read_u32(DMA1).unwrap() & 0x100, 0);
    assert_eq!(memory.read_u32(D_STAT).unwrap() & 2, 0);
    memory.write_u32(VIF1 + 0x10, 8).unwrap();
    memory.advance(1);
    assert_eq!(memory.device_error, None);
    assert_eq!(memory.vif[1].queued_bytes(), 0);
    assert_eq!(memory.read_u32(DMA1 + 0x20).unwrap(), 0);
    assert_eq!(memory.read_u32(DMA1 + 0x10).unwrap(), 0x2000 + count * 16);
    assert_eq!(memory.read_u32(DMA1).unwrap() & 0x100, 0);
    assert_ne!(memory.read_u32(D_STAT).unwrap() & 2, 0);
}

#[test]
fn multiword_fifo_write_rejects_a_full_queue_without_leaving_a_partial_transfer() {
    for width in [8, 16] {
        let mut memory = Memory::new();
        memory.write_u32(VIF0 + 0x10, 2).unwrap();
        for _ in 0..QUEUE_CAPACITY / 4 - 1 {
            memory.vif[0].push_word(0).unwrap();
        }
        let queued = memory.vif[0].queued_bytes();
        let error = if width == 8 {
            memory.write_u64(FIFO0, u64::MAX)
        } else {
            memory.write_u128(FIFO0, u128::MAX)
        };
        assert_eq!(
            error,
            Err(MemoryError::Vif {
                unit: 0,
                error: VifError::QueueFull {
                    queued,
                    incoming: width
                }
            })
        );
        assert_eq!(memory.vif[0].queued_bytes(), queued);
        memory.write_u32(VIF0 + 0x10, 8).unwrap();
        assert_eq!(memory.device_error, None);
        assert_eq!(memory.read_u32(VIF0).unwrap() & 0x2000, 0);
    }
}

#[test]
fn path2_direct_parser_remains_independent_while_path3_consumes_a_complete_packet() {
    let mut memory = Memory::new();
    let tag = 1 | (1 << 15) | (1u128 << 60) | (14u128 << 64);
    let mut start = vec![vifcode(0x50, 0, 1)];
    start.extend(words(tag));
    fifo(&mut memory, FIFO1, &pack(start));
    memory.write_u128(0x1000_6000, tag).unwrap();
    memory
        .write_u128(0x1000_6000, 0x3333_4444 | (0x19u128 << 64))
        .unwrap();
    assert_eq!(memory.gs.register(0x19), Some(0x3333_4444));
    assert_eq!(memory.gs.register(0x18), Some(0));
    let mut finish = vec![vifcode(0x50, 0, 1)];
    finish.extend(words(0x1111_2222 | (0x18u128 << 64)));
    fifo(&mut memory, FIFO1, &pack(finish));
    assert_eq!(memory.gs.register(0x18), Some(0x1111_2222));
    assert_eq!(memory.gs.register(0x19), Some(0x3333_4444));
}

#[test]
fn direct_can_finish_its_own_active_path2_packet_without_waiting_for_itself() {
    let mut memory = Memory::new();
    direct(&mut memory, &sprite_packet());
    assert_eq!(memory.vif[1].queued_bytes(), 0);
    assert!(!memory.gs.gif_busy(2));
    assert_eq!(memory.gs.draws(), 1);
    assert_eq!(memory.gs.read_pixel(0, 64, 0, 2, 3).unwrap(), 0x8066_4422);
    assert_eq!(memory.gs.read_pixel(0, 64, 0, 8, 3).unwrap(), 0);
}

fn prepare_reverse_transfer(memory: &mut Memory) -> u128 {
    let pixels = quad(&[0x1122_3344, 0x5566_7788, 0x99aa_bbcc, 0xddee_ff00]);
    let mut upload = ad_packet(&[
        (0x50, 1 << 48),
        (0x51, (2 << 32) | (3 << 48)),
        (0x52, 4 | (1 << 32)),
        (0x53, 0),
    ]);
    upload.push(1 | (1 << 15) | (2u128 << 58)); // IMAGE, one quadword.
    upload.push(pixels);
    direct(memory, &upload);
    assert_eq!(memory.gs.read_pixel(0, 64, 0, 2, 3).unwrap(), 0x1122_3344);
    assert_eq!(memory.gs.read_pixel(0, 64, 0, 5, 3).unwrap(), 0xddee_ff00);
    direct(
        memory,
        &ad_packet(&[
            (0x50, 1 << 16),
            (0x51, 2 | (3 << 16)),
            (0x52, 4 | (1 << 32)),
            (0x53, 1),
        ]),
    );
    memory.write_u64(0x1200_1040, 1).unwrap();
    pixels
}

#[test]
fn reverse_vif1_normal_dma_reads_real_gs_pixels_and_advances_channel_state() {
    let mut memory = Memory::new();
    let pixels = prepare_reverse_transfer(&mut memory);
    memory.write_u32(VIF1, 1 << 23).unwrap();
    memory.write_u32(D_CTRL, 1).unwrap();
    memory.write_u32(DMA1 + 0x10, 0x2000).unwrap();
    memory.write_u32(DMA1 + 0x20, 1).unwrap();
    memory.write_u32(DMA1, 0x100).unwrap();
    assert_eq!(memory.read_u128(0x2000).unwrap(), pixels);
    assert_eq!(memory.read_u32(DMA1 + 0x10).unwrap(), 0x2010);
    assert_eq!(memory.read_u32(DMA1 + 0x20).unwrap(), 0);
    assert_eq!(memory.read_u32(DMA1).unwrap() & 0x100, 0);
    assert_eq!(memory.read_u32(D_STAT).unwrap() & 2, 2);
    assert_eq!(memory.device_error, None);
}

#[test]
fn cpu_reverse_fifo_read_requires_fdr_then_consumes_the_same_gs_readback_stream() {
    let mut memory = Memory::new();
    let pixels = prepare_reverse_transfer(&mut memory);
    assert!(matches!(
        memory.bus_read_u128(FIFO1),
        Err(MemoryError::Device { .. })
    ));
    memory.write_u32(VIF1, 1 << 23).unwrap();
    assert_eq!(memory.bus_read_u128(FIFO1).unwrap(), pixels);
    assert_eq!(memory.vif[1].queued_bytes(), 0);
    assert_eq!(memory.read_u32(VIF1).unwrap() & (1 << 23), 1 << 23);
}
