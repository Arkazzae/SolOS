use ps2::{Memory, Ps2, StopReason};

fn packet() -> Vec<u128> {
    let xy = |x: u64, y: u64| (x * 16) | ((y * 16) << 16);
    let values = [
        (0x4c, 1u64 << 16),
        (0x40, (63 << 16) | (63 << 48)),
        (0x4e, 32 | (1 << 32)),
        (0, 6),
        (1, 0x8033_2211),
        (5, xy(2, 3)),
        (5, xy(8, 9)),
    ];
    let mut result = vec![7 | (1 << 15) | (1u128 << 60) | (14u128 << 64)];
    result.extend(values.map(|(index, value)| u128::from(value) | ((index as u128) << 64)));
    result
}

fn put(memory: &mut Memory, address: u32, packet: &[u128]) {
    for (i, value) in packet.iter().enumerate() {
        memory.write_u128(address + i as u32 * 16, *value).unwrap();
    }
}

fn verify(memory: &Memory) {
    for y in 0..12 {
        for x in 0..12 {
            let expected = if (2..8).contains(&x) && (3..9).contains(&y) {
                0x8033_2211
            } else {
                0
            };
            assert_eq!(
                memory.gs.read_pixel(0, 64, 0, x, y).unwrap(),
                expected,
                "pixel{x},{y}"
            );
        }
    }
    assert_eq!(memory.hardware.dma[2].chcr & 0x100, 0);
    assert_eq!(memory.hardware.dma[2].qwc, 0);
    assert_eq!(memory.hardware.dma_stat & 4, 4);
}

#[test]
fn ee_program_submits_dma_and_gif_renders_a_real_swizzled_sprite() {
    let mut ps2 = Ps2::new(0x0010_0000);
    let code = [
        0x3c08_1001, // LUI t0,0x1001.
        0x2409_0001, // DMA enable.
        0xad09_e000,
        0x3c0a_0010,
        0x354a_2000,
        0xad0a_a010, // GIF MADR=0x00102000.
        0x2409_0008,
        0xad09_a020, // QWC=8.
        0x2409_0101,
        0xad09_a000, // Start memory->GIF.
        0x0000_000d,
    ];
    for (i, word) in code.into_iter().enumerate() {
        ps2.memory_mut()
            .write_u32(0x0010_0000 + i as u32 * 4, word)
            .unwrap();
    }
    put(ps2.memory_mut(), 0x0010_2000, &packet());
    let result = ps2.run(100).unwrap();
    assert_eq!(result.reason, StopReason::Break { code: 0 });
    assert_eq!(result.instructions, 11);
    verify(ps2.memory());
    ps2.memory_mut().write_u64(0x1200_0000, 1).unwrap();
    ps2.memory_mut().write_u64(0x1200_0070, 1 << 9).unwrap();
    ps2.memory_mut()
        .write_u64(0x1200_0080, (63 << 32) | (63 << 44))
        .unwrap();
    let frame = ps2.frame().unwrap();
    assert_eq!((frame.width, frame.height), (64, 64));
    assert_eq!(frame.pixels[3 * 64 + 2], 0xff33_2211);
    assert_eq!(frame.pixels[3 * 64 + 8], 0xff00_0000);
}

#[test]
fn cnt_ref_end_chain_streams_one_gif_packet_across_noncontiguous_extents() {
    let mut memory = Memory::new();
    let data = packet();
    // CNT header and first half, then REF to second half, then END.
    memory.write_u128(0x1000, 4 | (1 << 28)).unwrap();
    put(&mut memory, 0x1010, &data[..4]);
    memory
        .write_u128(0x1050, 4 | (3 << 28) | (0x3000u128 << 32))
        .unwrap();
    put(&mut memory, 0x3000, &data[4..]);
    memory.write_u128(0x1060, 7 << 28).unwrap();
    memory.write_u32(0x1000_e000, 1).unwrap();
    memory.write_u32(0x1000_a030, 0x1000).unwrap();
    memory.write_u32(0x1000_a000, 0x105).unwrap();
    verify(&memory);
    assert_eq!(memory.hardware.dma[2].tadr, 0x1070);
}

#[test]
fn gs_cpu_fifo_and_local_readback_have_ordered_side_effects() {
    let mut memory = Memory::new();
    for quad in packet() {
        memory.write_u128(0x1000_6000, quad).unwrap();
    }
    assert_eq!(memory.gs.read_pixel(0, 64, 0, 2, 3).unwrap(), 0x8033_2211);
    // Local-to-host rectangle 2 pixels wide.
    memory.gs.write_register(0x50, 1 << 16).unwrap();
    memory.gs.write_register(0x51, 2 | (3 << 16)).unwrap();
    memory.gs.write_register(0x52, 2 | (1 << 32)).unwrap();
    memory.gs.write_register(0x53, 1).unwrap();
    memory.write_u64(0x1200_1040, 1).unwrap();
    assert_eq!(
        memory.bus_read_u64(0x1000_6000).unwrap(),
        0x8033_2211_8033_2211
    );
}
