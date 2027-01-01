use ps2::{
    Memory, MemoryError,
    iop::Bus,
    iop_sio2::{BASE, DmaPadding, FIFO_CAPACITY, IRQ},
};
const CTRL: u32 = BASE + 0x68;
const INPUT: u32 = BASE + 0x60;
const OUTPUT: u32 = BASE + 0x64;
const ISTAT: u32 = BASE + 0x80;
const IN_DMA: u32 = 0x1f801540;
const OUT_DMA: u32 = 0x1f801550;
const SOURCE: u32 = 0x8000;
const DEST: u32 = 0x10000;
fn write(m: &mut Memory, a: u32, v: u32) {
    Bus::write32(m, a, v).unwrap();
}
fn read(m: &mut Memory, a: u32) -> u32 {
    Bus::read32(m, a).unwrap()
}
fn descriptor(length: u32, port: u32) -> u32 {
    (length << 8) | (length << 18) | 0x40 | port
}
fn prepare(m: &mut Memory, entries: &[(u32, u32)]) {
    write(m, CTRL, 0x3bc);
    for (index, &(length, port)) in entries.iter().enumerate() {
        write(m, BASE + index as u32 * 4, descriptor(length, port));
    }
    if entries.len() < 16 {
        write(m, BASE + entries.len() as u32 * 4, 0);
    }
}
fn start(m: &mut Memory) {
    let value = read(m, CTRL) | 1;
    write(m, CTRL, value);
}
fn advance(m: &mut Memory, count: usize) {
    for _ in 0..count {
        m.advance(1);
        assert_eq!(m.device_error, None);
    }
}
fn setup_dma(m: &mut Memory, block_words: u32, blocks: u32) {
    write(m, 0x1f801578, 1);
    write(m, 0x1f80157c, 1);
    write(m, 0x1f801570, 0x00bb0000);
    write(m, 0x1f8010f4, 1 << 23);
    write(m, 0x1f801574, (1 << 20) | (1 << 21));
    write(m, IN_DMA, SOURCE);
    write(m, IN_DMA + 4, block_words | (blocks << 16));
    write(m, IN_DMA + 8, 0x01000201);
    write(m, OUT_DMA, DEST);
    write(m, OUT_DMA + 4, block_words | (blocks << 16));
    write(m, OUT_DMA + 8, 0x41000200);
}
fn ram(m: &mut Memory, address: u32, data: &[u8]) {
    m.load(0x1c000000 | address, data).unwrap();
}

#[test]
fn reset_register_flow_preserves_values_and_cannot_invent_an_irq() {
    let mut m = Memory::new();
    write(&mut m, CTRL, 0x3bc);
    advance(&mut m, 8);
    assert_eq!(read(&mut m, CTRL), 0x3bc);
    assert_eq!(read(&mut m, ISTAT), 0);
    assert_eq!(m.iop_hardware.interrupt_status & IRQ, 0);
    for index in 0..8 {
        write(&mut m, BASE + 0x40 + index * 4, 0xaabb0000 | index);
    }
    Bus::write8(&mut m, BASE + 0x45, 0x12).unwrap();
    assert_eq!(read(&mut m, BASE + 0x44), 0xaabb1201);
    assert_eq!(read(&mut m, BASE + 0x40), 0xaabb0000);
    write(&mut m, BASE + 0x78, 0x12345678);
    write(&mut m, BASE + 0x7c, 0x87654321);
    assert_eq!(read(&mut m, BASE + 0x78), 0x12345678);
    assert_eq!(read(&mut m, BASE + 0x7c), 0x87654321);
}

#[test]
fn pio_three_bc_to_three_bd_start_does_not_erase_the_real_input() {
    let mut m = Memory::new();
    prepare(&mut m, &[(5, 0)]);
    for byte in [1, 0x42, 0, 0, 0] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    assert_eq!(m.iop_hardware.sio2.snapshot().input_bytes, 5);
    start(&mut m);
    assert_eq!(read(&mut m, CTRL), 0x3bd);
    assert_eq!(read(&mut m, ISTAT), 0);
    advance(&mut m, 1);
    let snapshot = m.iop_hardware.sio2.snapshot();
    assert_eq!(
        (
            snapshot.wire_bytes,
            snapshot.input_padding_bytes,
            snapshot.output_bytes,
            snapshot.completed_batches
        ),
        (5, 0, 5, 1)
    );
    assert_eq!(read(&mut m, BASE + 0x6c), 0x1d100);
    assert_eq!(read(&mut m, BASE + 0x70), 0xf);
    assert_eq!(read(&mut m, BASE + 0x74), 0);
    assert_eq!(read(&mut m, ISTAT), 1);
    assert_ne!(m.iop_hardware.interrupt_status & IRQ, 0);
    for _ in 0..5 {
        assert_eq!(Bus::read8(&mut m, OUTPUT).unwrap(), 0xff);
    }
    assert_eq!(m.iop_hardware.sio2.snapshot().output_bytes, 0);
}

#[test]
fn start_waits_for_every_required_byte_and_repeated_start_cannot_replay_it() {
    let mut m = Memory::new();
    prepare(&mut m, &[(5, 0)]);
    start(&mut m);
    advance(&mut m, 3);
    assert_eq!(read(&mut m, ISTAT), 0);
    for byte in [1, 0x42] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    advance(&mut m, 1);
    assert_eq!(m.iop_hardware.sio2.snapshot().wire_bytes, 2);
    assert_eq!(read(&mut m, ISTAT), 0);
    for _ in 0..3 {
        Bus::write8(&mut m, INPUT, 0).unwrap();
    }
    advance(&mut m, 1);
    assert_eq!(read(&mut m, ISTAT), 1);
    write(&mut m, ISTAT, 1);
    write(&mut m, 0x1f801070, !IRQ);
    start(&mut m);
    advance(&mut m, 3);
    assert_eq!(read(&mut m, ISTAT), 0);
    assert_eq!(m.iop_hardware.interrupt_status & IRQ, 0);
    assert_eq!(m.iop_hardware.sio2.snapshot().completed_batches, 1);
}

#[test]
fn byte_fifo_word_and_halfword_reads_pop_one_byte_and_high_lanes_do_not_pop() {
    let mut m = Memory::new();
    prepare(&mut m, &[(5, 0)]);
    for _ in 0..5 {
        write(&mut m, INPUT, 1);
    }
    start(&mut m);
    advance(&mut m, 1);
    assert_eq!(Bus::read8(&mut m, OUTPUT + 1).unwrap(), 0);
    assert_eq!(m.iop_hardware.sio2.snapshot().output_bytes, 5);
    assert_eq!(read(&mut m, OUTPUT), 0xff);
    assert_eq!(m.iop_hardware.sio2.snapshot().output_bytes, 4);
    assert_eq!(Bus::read16(&mut m, OUTPUT).unwrap(), 0xff);
    assert_eq!(m.iop_hardware.sio2.snapshot().output_bytes, 3);
}

#[test]
fn istat_w1c_does_not_ack_the_separate_intc_latch_or_reassert_without_new_work() {
    let mut m = Memory::new();
    prepare(&mut m, &[(1, 0)]);
    Bus::write8(&mut m, INPUT, 1).unwrap();
    start(&mut m);
    advance(&mut m, 1);
    Bus::write8(&mut m, ISTAT + 1, 0xff).unwrap();
    assert_eq!(read(&mut m, ISTAT), 1);
    write(&mut m, ISTAT, 0);
    assert_eq!(read(&mut m, ISTAT), 1);
    Bus::write8(&mut m, ISTAT, 1).unwrap();
    assert_eq!(read(&mut m, ISTAT), 0);
    assert_ne!(m.iop_hardware.interrupt_status & IRQ, 0);
    write(&mut m, 0x1f801070, !IRQ);
    advance(&mut m, 2);
    assert_eq!(m.iop_hardware.interrupt_status & IRQ, 0);
}

#[test]
fn missing_status_is_per_descriptor_even_when_only_the_second_physical_port_is_addressed() {
    let mut m = Memory::new();
    prepare(&mut m, &[(1, 1)]);
    Bus::write8(&mut m, INPUT, 1).unwrap();
    start(&mut m);
    advance(&mut m, 1);
    assert_eq!(read(&mut m, BASE + 0x6c), 0x1d100);
    prepare(&mut m, &[(1, 1), (1, 0)]);
    for _ in 0..2 {
        Bus::write8(&mut m, INPUT, 1).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);
    assert_eq!(read(&mut m, BASE + 0x6c), 0x3d200);
}

#[test]
fn all_sixteen_descriptors_are_bounded_and_terminate_without_a_seventeenth_entry() {
    let mut m = Memory::new();
    prepare(&mut m, &[(1, 0); 16]);
    for _ in 0..16 {
        Bus::write8(&mut m, INPUT, 1).unwrap();
    }
    start(&mut m);
    advance(&mut m, 2);
    assert_eq!(m.iop_hardware.sio2.snapshot().wire_bytes, 16);
    assert_eq!(read(&mut m, BASE + 0x6c), 0xffffd100);
    assert_eq!(read(&mut m, ISTAT), 1);
}

#[test]
fn empty_unequal_or_ten_bit_lengths_are_explicit_and_never_complete() {
    for value in [
        0,
        (5 << 8) | (4 << 18) | 0x40,
        (1 << 17) | 0x40,
        descriptor(5, 0) | (1 << 27),
    ] {
        let mut m = Memory::new();
        write(&mut m, CTRL, 0x3bc);
        write(&mut m, BASE, value);
        assert!(matches!(
            Bus::write32(&mut m, CTRL, 0x3bd),
            Err(MemoryError::Device { .. })
        ));
        advance(&mut m, 2);
        assert_eq!(read(&mut m, ISTAT), 0);
        assert_eq!(m.iop_hardware.interrupt_status & IRQ, 0);
    }
}

#[test]
fn dma_144_byte_blocks_skip_padding_and_commit_real_cursors_before_completion() {
    let mut m = Memory::new();
    prepare(&mut m, &[(5, 2), (5, 3)]);
    let mut input = vec![0xaa; 288];
    input[..5].copy_from_slice(&[0x81, 0x11, 0, 0, 0]);
    input[144..149].copy_from_slice(&[0x81, 0x11, 0, 0, 0]);
    ram(&mut m, SOURCE, &input);
    ram(&mut m, DEST, &[0x55; 288]);
    setup_dma(&mut m, 36, 2);
    start(&mut m);
    assert_eq!(read(&mut m, ISTAT), 0);
    advance(&mut m, 1);
    assert!(read(&mut m, IN_DMA) > SOURCE);
    assert!(read(&mut m, IN_DMA) < SOURCE + 288);
    assert_eq!(read(&mut m, ISTAT), 0);
    for _ in 0..128 {
        advance(&mut m, 1);
        if read(&mut m, IN_DMA + 8) & (1 << 24) == 0 && read(&mut m, OUT_DMA + 8) & (1 << 24) == 0 {
            break;
        }
    }
    assert_eq!(
        (read(&mut m, IN_DMA), read(&mut m, OUT_DMA)),
        (SOURCE + 288, DEST + 288)
    );
    assert_eq!(
        (read(&mut m, IN_DMA + 4), read(&mut m, OUT_DMA + 4)),
        (36, 36)
    );
    assert_eq!(
        (
            m.iop_hardware.dma.remaining(11),
            m.iop_hardware.dma.remaining(12)
        ),
        (0, 0)
    );
    assert_eq!(m.read(0x1c000000 | DEST, 288).unwrap(), &[0xff; 288]);
    assert_eq!(m.iop_hardware.sio2.snapshot().wire_bytes, 10);
    assert_eq!(m.iop_hardware.sio2.snapshot().input_padding_bytes, 278);
    assert_eq!(read(&mut m, ISTAT), 1);
    assert_eq!(read(&mut m, 0x1f801574) & 0x30000000, 0x30000000);
    assert_eq!(m.iop_hardware.interrupt_status & (IRQ | 8), IRQ | 8);
}

#[test]
fn dma_padding_value_is_an_explicit_profile_separate_from_absent_wire_ff() {
    let mut m = Memory::new();
    m.iop_hardware
        .sio2
        .set_dma_padding(DmaPadding::Zero)
        .unwrap();
    prepare(&mut m, &[(5, 0)]);
    ram(&mut m, SOURCE, &[1, 0x42, 0, 0, 0, 0x99, 0x88, 0x77]);
    setup_dma(&mut m, 2, 1);
    start(&mut m);
    advance(&mut m, 8);
    assert_eq!(
        m.read(0x1c000000 | DEST, 8).unwrap(),
        &[0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0]
    );
    assert_eq!(m.iop_hardware.sio2.snapshot().wire_bytes, 5);
    assert_eq!(m.iop_hardware.sio2.snapshot().input_padding_bytes, 3);
}

#[test]
fn output_dma_cannot_retire_empty_fifo_or_raise_completion_before_input_arrives() {
    let mut m = Memory::new();
    prepare(&mut m, &[(5, 0)]);
    ram(&mut m, DEST, &[0x55; 8]);
    setup_dma(&mut m, 2, 1);
    write(&mut m, IN_DMA + 8, 0x201);
    start(&mut m);
    advance(&mut m, 4);
    assert_eq!(read(&mut m, OUT_DMA), DEST);
    assert_ne!(read(&mut m, OUT_DMA + 8) & (1 << 24), 0);
    assert_eq!(m.read(0x1c000000 | DEST, 8).unwrap(), &[0x55; 8]);
    assert_eq!(read(&mut m, ISTAT), 0);
    assert_eq!(read(&mut m, 0x1f801574) & 0x30000000, 0);
}

#[test]
fn output_dma_fault_preserves_fifo_and_cursor_before_any_destination_write() {
    let mut m = Memory::new();
    prepare(&mut m, &[(5, 0)]);
    ram(&mut m, SOURCE, &[1; 8]);
    setup_dma(&mut m, 2, 1);
    write(&mut m, OUT_DMA, 0x800000);
    start(&mut m);
    for _ in 0..8 {
        m.advance(1);
        if m.device_error.is_some() {
            break;
        }
    }
    assert!(matches!(
        m.device_error,
        Some(MemoryError::Device {
            reason: "IOP DMA address outside RAM",
            ..
        })
    ));
    assert_eq!(read(&mut m, OUT_DMA), 0x800000);
    assert_ne!(read(&mut m, OUT_DMA + 8) & (1 << 24), 0);
    assert_eq!(m.iop_hardware.sio2.snapshot().output_bytes, 8);
    assert_eq!(read(&mut m, ISTAT), 0);
}

#[test]
fn unsupported_dma_modes_and_zero_counts_are_errors_without_fake_irq() {
    for (control, bcr) in [
        (0x01000001, 0x10002),
        (0x01000200, 0x10002),
        (0x01000201, 0),
        (0x01000201, 2),
    ] {
        let mut m = Memory::new();
        prepare(&mut m, &[(5, 0)]);
        setup_dma(&mut m, 2, 1);
        write(&mut m, OUT_DMA + 8, 0x40000200);
        write(&mut m, IN_DMA + 4, bcr);
        write(&mut m, IN_DMA + 8, control);
        m.advance(1);
        assert!(matches!(m.device_error, Some(MemoryError::Device { .. })));
        assert_eq!(read(&mut m, IN_DMA), SOURCE);
        assert_ne!(read(&mut m, IN_DMA + 8) & (1 << 24), 0);
        assert_eq!(read(&mut m, 0x1f801574) & 0x30000000, 0);
        assert_eq!(read(&mut m, ISTAT), 0);
    }
}

#[test]
fn differing_dma_geometry_and_mixed_input_styles_fail_explicitly() {
    let mut m = Memory::new();
    prepare(&mut m, &[(5, 0)]);
    ram(&mut m, SOURCE, &[1; 8]);
    setup_dma(&mut m, 2, 1);
    write(&mut m, OUT_DMA + 4, 0x10003);
    start(&mut m);
    m.advance(1);
    assert!(matches!(
        m.device_error,
        Some(MemoryError::Device {
            reason: "SIO2 input/output DMA block geometry differs",
            ..
        })
    ));
    assert_eq!(read(&mut m, OUT_DMA), DEST);
    assert_eq!(read(&mut m, ISTAT), 0);
    let mut m = Memory::new();
    prepare(&mut m, &[(5, 0)]);
    Bus::write8(&mut m, INPUT, 1).unwrap();
    setup_dma(&mut m, 2, 1);
    m.advance(1);
    assert!(matches!(
        m.device_error,
        Some(MemoryError::Device {
            reason: "mixed or changed SIO2 DMA/PIO geometry",
            ..
        })
    ));
    assert_eq!(read(&mut m, IN_DMA), SOURCE);
}

#[test]
fn zero_byte_enable_write_does_not_reset_a_prepared_fifo() {
    let mut m = Memory::new();
    prepare(&mut m, &[(1, 0)]);
    Bus::write8(&mut m, INPUT, 1).unwrap();
    let before = m.iop_hardware.sio2.snapshot();
    Bus::write_masked32(&mut m, BASE, 0, 0).unwrap();
    assert_eq!(m.iop_hardware.sio2.snapshot(), before);
}

#[test]
fn bounded_fifo_rejects_overflow_before_mutating_queue() {
    let mut sio2 = ps2::iop_sio2::Sio2::new();
    for _ in 0..FIFO_CAPACITY {
        sio2.push_fifo_byte(1).unwrap();
    }
    let before = sio2.snapshot();
    assert!(sio2.push_fifo_byte(2).is_err());
    assert_eq!(sio2.snapshot(), before);
}

#[test]
fn resetting_device_during_active_dma_cannot_apply_stale_words_to_the_new_batch() {
    let mut m = Memory::new();
    prepare(&mut m, &[(5, 0); 16]);
    ram(&mut m, SOURCE, &[1; 2304]);
    setup_dma(&mut m, 36, 16);
    start(&mut m);
    advance(&mut m, 1);
    let madr = read(&mut m, IN_DMA);
    assert!(madr > SOURCE && madr < SOURCE + 2304);
    write(&mut m, BASE, descriptor(5, 0));
    m.advance(1);
    assert!(matches!(
        m.device_error,
        Some(MemoryError::Device {
            reason: "SIO2 reset during an active DMA request",
            ..
        })
    ));
    assert_eq!(read(&mut m, IN_DMA), madr);
    assert_ne!(read(&mut m, IN_DMA + 8) & (1 << 24), 0);
    assert_eq!(read(&mut m, ISTAT), 0);
    assert_eq!(m.iop_hardware.sio2.snapshot().input_bytes, 0);
}

#[test]
fn changing_block_size_to_zero_mid_dma_is_an_explicit_error_not_a_division_panic() {
    let mut m = Memory::new();
    prepare(&mut m, &[(5, 0); 16]);
    ram(&mut m, SOURCE, &[1; 2304]);
    setup_dma(&mut m, 36, 16);
    start(&mut m);
    advance(&mut m, 1);
    let madr = read(&mut m, IN_DMA);
    write(&mut m, IN_DMA + 4, 0x000f0000);
    m.advance(1);
    assert!(matches!(
        m.device_error,
        Some(MemoryError::Device {
            reason: "SIO2 DMA block geometry changed during transfer",
            ..
        })
    ));
    assert_eq!(read(&mut m, IN_DMA), madr);
    assert_ne!(read(&mut m, IN_DMA + 8) & (1 << 24), 0);
}

#[test]
fn pad_disconnected_reports_missing_descriptor_bit_and_ff_data() {
    let mut m = Memory::new();
    prepare(&mut m, &[(9, 0)]);
    for byte in [0x01, 0x42, 0, 0, 0, 0, 0, 0, 0] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);
    let resp = read(&mut m, BASE + 0x6c);
    assert_ne!(resp & (1 << 16), 0, "descriptor 0 missing bit must be set when unplugged");
    for _ in 0..9 {
        assert_eq!(m.iop_hardware.sio2.pop_fifo_byte(), 0xff);
    }
}

#[test]
fn pad_connected_dualshock2_poll_buttons_and_sticks() {
    let mut m = Memory::new();
    m.iop_hardware.sio2.connect_pad(0);
    m.iop_hardware.sio2.set_pad_buttons(0, 0xefff);
    m.iop_hardware.sio2.set_pad_sticks(0, (0x10, 0x20), (0x30, 0x40));

    prepare(&mut m, &[(9, 0)]);
    for byte in [0x01, 0x42, 0, 0, 0, 0, 0, 0, 0] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);

    let resp = read(&mut m, BASE + 0x6c);
    assert_eq!(resp & (1 << 16), 0, "descriptor 0 missing bit must be 0 when connected");

    let out: Vec<u8> = (0..9).map(|_| m.iop_hardware.sio2.pop_fifo_byte()).collect();
    assert_eq!(
        out,
        vec![
            0xff, // header
            0x73, // DualShock 2 analog mode
            0x5a, // sentinel
            0xff, // buttons low byte
            0xef, // buttons high byte (0xefff)
            0x30, // right stick X
            0x40, // right stick Y
            0x10, // left stick X
            0x20, // left stick Y
        ]
    );
}

#[test]
fn pad_config_mode_transition_and_pressure_mode() {
    let mut m = Memory::new();
    m.iop_hardware.sio2.connect_pad(0);

    // Step 1: Enter config mode (command 0x43, arg 0x01)
    prepare(&mut m, &[(5, 0)]);
    for byte in [0x01, 0x43, 0x00, 0x01, 0x00] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);
    for _ in 0..5 {
        m.iop_hardware.sio2.pop_fifo_byte();
    }

    // Step 2: Poll in config mode (command 0x42) - should return mode 0xf3
    prepare(&mut m, &[(9, 0)]);
    for byte in [0x01, 0x42, 0, 0, 0, 0, 0, 0, 0] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);
    let out: Vec<u8> = (0..9).map(|_| m.iop_hardware.sio2.pop_fifo_byte()).collect();
    assert_eq!(out[1], 0xf3, "mode byte must be 0xf3 in config mode");

    // Step 3: Enable pressure mode (command 0x4f)
    prepare(&mut m, &[(9, 0)]);
    for byte in [0x01, 0x4f, 0x00, 0xff, 0xff, 0x03, 0x00, 0x00, 0x00] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);
    for _ in 0..9 {
        m.iop_hardware.sio2.pop_fifo_byte();
    }

    // Step 4: Exit config mode (command 0x43, arg 0x00)
    prepare(&mut m, &[(5, 0)]);
    for byte in [0x01, 0x43, 0x00, 0x00, 0x00] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);
    for _ in 0..5 {
        m.iop_hardware.sio2.pop_fifo_byte();
    }

    // A digital host pad reports full pressure in the matching slots.
    use ps2::iop_sio2::buttons::{CROSS, DOWN, R1, R2};
    let sio = &mut m.iop_hardware.sio2;
    sio.set_pad_buttons(0, !(DOWN | R1));
    sio.press_button(0, CROSS | R2);
    sio.release_button(0, R1);
    prepare(&mut m, &[(21, 0)]);
    for byte in [1, 0x42].into_iter().chain([0; 19]) {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 2);
    let out: Vec<u8> = (0..21).map(|_| m.iop_hardware.sio2.pop_fifo_byte()).collect();
    assert_eq!(out[1], 0x79);
    assert_eq!(&out[9..], &[0, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0, 255]);
}

#[test]
fn pad_port1_independent_of_port0() {
    let mut m = Memory::new();
    m.iop_hardware.sio2.connect_pad(1);

    prepare(&mut m, &[(5, 0), (5, 1)]);
    for byte in [0x01, 0x42, 0, 0, 0] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    for byte in [0x01, 0x42, 0, 0, 0] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);

    let resp = read(&mut m, BASE + 0x6c);
    assert_ne!(resp & (1 << 16), 0, "port 0 must be reported missing");
    assert_eq!(resp & (1 << 17), 0, "port 1 must NOT be reported missing");
}

#[test]
fn pad_button_map_and_vibration_map_answer_like_a_dualshock2() {
    let mut m = Memory::new();
    m.iop_hardware.sio2.connect_pad(0);
    let query = |m: &mut Memory| {
        prepare(m, &[(9, 0)]);
        for byte in [0x01, 0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00] {
            Bus::write8(m, INPUT, byte).unwrap();
        }
        start(m);
        advance(m, 1);
        (0..9)
            .map(|_| m.iop_hardware.sio2.pop_fifo_byte())
            .collect::<Vec<u8>>()
    };
    let out = query(&mut m);
    assert_eq!(out[1], 0x73, "the pad answers in analog mode");
    assert_eq!(&out[3..6], &[0xff, 0xff, 0x03], "two button bytes, dual sticks");
    assert_eq!(out[8], 0x5a);
    // VibrationMap (0x4d): the slots report unmapped until someone maps them.
    prepare(&mut m, &[(9, 0)]);
    for byte in [0x01, 0x4d, 0x00, 0x00, 0x01, 0xff, 0xff, 0xff, 0xff] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);
    let out: Vec<u8> = (0..9).map(|_| m.iop_hardware.sio2.pop_fifo_byte()).collect();
    assert_eq!(&out[3..5], &[0xff, 0xff], "factory mapping");
    assert_eq!(out[8], 0xff);
    prepare(&mut m, &[(9, 0)]);
    for byte in [0x01, 0x4d, 0x00, 0x02, 0x03, 0xff, 0xff, 0xff, 0xff] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);
    let out: Vec<u8> = (0..9).map(|_| m.iop_hardware.sio2.pop_fifo_byte()).collect();
    assert_eq!(&out[3..5], &[0x00, 0x01], "the pad hands back the mapping it held");
    // A ModeSwitch (0x44) to digital leaves the button query unanswered.
    prepare(&mut m, &[(9, 0)]);
    for byte in [0x01, 0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00] {
        Bus::write8(&mut m, INPUT, byte).unwrap();
    }
    start(&mut m);
    advance(&mut m, 1);
    for _ in 0..9 {
        m.iop_hardware.sio2.pop_fifo_byte();
    }
    let out = query(&mut m);
    assert_eq!(out[1], 0x41, "digital mode identity");
    assert!(out[3..9].iter().all(|&byte| byte == 0x00), "a digital pad maps no buttons");
}
