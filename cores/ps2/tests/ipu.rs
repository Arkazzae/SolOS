//! Tests for the PS2 Image Processing Unit (IPU) registers, FIFO queues,
//! commands, and DMA channels 3 and 4.

use ps2::ipu::{Fifo, Ipu, DEFAULT_INTRA_MATRIX, DEFAULT_NON_INTRA_MATRIX};
use ps2::{Memory, Ps2};

#[test]
fn ipu_fifo_push_pop_and_clear() {
    let mut fifo = Fifo::<8>::new();
    assert!(fifo.is_empty());
    assert!(!fifo.is_full());
    assert_eq!(fifo.len(), 0);

    for i in 0..8 {
        assert!(fifo.push(i as u128));
    }
    assert!(fifo.is_full());
    assert_eq!(fifo.len(), 8);
    // 9th push should fail
    assert!(!fifo.push(99));

    for i in 0..8 {
        assert_eq!(fifo.pop(), Some(i as u128));
    }
    assert!(fifo.is_empty());
    assert_eq!(fifo.pop(), None);
}

#[test]
fn ipu_reset_and_control_register_fields() {
    let mut ipu = Ipu::new();
    assert_eq!(ipu.read_ctrl(), 0);
    assert_eq!(ipu.intra_matrix, DEFAULT_INTRA_MATRIX);
    assert_eq!(ipu.non_intra_matrix, DEFAULT_NON_INTRA_MATRIX);

    // Write control fields:
    // IDP = 2 (bits 16-17)
    // AS = 1 (bit 20)
    // IVF = 1 (bit 21)
    // QST = 1 (bit 22)
    // MP1 = 1 (bit 23)
    // PCT = 3 (bits 24-26)
    let ctrl_val = (2 << 16) | (1 << 20) | (1 << 21) | (1 << 22) | (1 << 23) | (3 << 24);
    ipu.write_ctrl(ctrl_val);

    let readback = ipu.read_ctrl();
    assert_eq!((readback >> 16) & 3, 2);
    assert_eq!((readback >> 20) & 1, 1);
    assert_eq!((readback >> 21) & 1, 1);
    assert_eq!((readback >> 22) & 1, 1);
    assert_eq!((readback >> 23) & 1, 1);
    assert_eq!((readback >> 24) & 7, 3);
    assert_eq!(readback & (1 << 31), 0); // busy is 0

    // IDP = 3 should clamp to 1 (9 bits)
    ipu.write_ctrl(3 << 16);
    assert_eq!((ipu.read_ctrl() >> 16) & 3, 1);

    // Reset via bit 30
    ipu.write_ctrl(1 << 30);
    assert_eq!(ipu.read_ctrl() & (1 << 30), 0); // RST reads as 0
    assert_eq!(ipu.in_fifo.len(), 0);
    assert_eq!(ipu.out_fifo.len(), 0);
}

#[test]
fn ipu_setiq_and_bclr_commands() {
    let mut ipu = Ipu::new();

    // Push 4 quadwords (64 bytes) into in_fifo for custom non-intra matrix
    let q0 = 0x01020304_05060708_090a0b0c_0d0e0f10u128;
    let q1 = 0x11121314_15161718_191a1b1c_1d1e1f20u128;
    let q2 = 0x21222324_25262728_292a2b2c_2d2e2f30u128;
    let q3 = 0x31323334_35363738_393a3b3c_3d3e3f40u128;

    ipu.push_in_fifo(16, q0);
    ipu.push_in_fifo(16, q1);
    ipu.push_in_fifo(16, q2);
    ipu.push_in_fifo(16, q3);
    assert_eq!(ipu.in_fifo.len(), 4);
    assert_eq!(ipu.read_ctrl() & 0xf, 4); // IFC = 4

    // Command 5 SETIQ with IQM = 1 (bit 27) -> non-intra
    ipu.write_cmd((0x5 << 28) | (1 << 27));
    assert_eq!(ipu.in_fifo.len(), 0); // 4 quadwords consumed
    assert_eq!(ipu.read_ctrl() & 0xf, 0); // IFC = 0
    assert!(ipu.interrupt);

    let mut expected_non_intra = [0u8; 64];
    expected_non_intra[0..16].copy_from_slice(&q0.to_le_bytes());
    expected_non_intra[16..32].copy_from_slice(&q1.to_le_bytes());
    expected_non_intra[32..48].copy_from_slice(&q2.to_le_bytes());
    expected_non_intra[48..64].copy_from_slice(&q3.to_le_bytes());
    assert_eq!(ipu.non_intra_matrix, expected_non_intra);

    // Command 9 SETTH: TH0 = 0x12, TH1 = 0x34
    ipu.write_cmd((0x9 << 28) | (0x34 << 16) | 0x12);
    assert_eq!(ipu.th0, 0x12);
    assert_eq!(ipu.th1, 0x34);

    // Command 0 BCLR with BP = 42
    ipu.push_in_fifo(16, 0x1234);
    assert_eq!(ipu.in_fifo.len(), 1);
    ipu.write_cmd(42); // code 0, BP = 42
    assert_eq!(ipu.in_fifo.len(), 0);
    assert_eq!(ipu.bp, 42);
    assert_eq!(ipu.read_bp() & 0x7f, 42);
}

#[test]
fn ipu_memory_mapped_io_access() {
    let mut mem = Memory::new();

    // IPU_CTRL is at 0x1000_2010
    mem.write_u32(0x1000_2010, 0x4000_0000).unwrap(); // RST
    let ctrl = mem.read_u32(0x1000_2010).unwrap();
    assert_eq!(ctrl & (1 << 31), 0); // not busy

    // IPU_IN_FIFO is at 0x1000_7010: push quadwords
    mem.write_u128(0x1000_7010, 0xaabbccdd_11223344_55667788_99aabbccu128)
        .unwrap();
    let ctrl = mem.read_u32(0x1000_2010).unwrap();
    assert_eq!(ctrl & 0xf, 1); // IFC = 1

    // IPU_CMD write
    mem.write_u32(0x1000_2000, 0).unwrap(); // BCLR
    let ctrl = mem.read_u32(0x1000_2010).unwrap();
    assert_eq!(ctrl & 0xf, 0); // IFC = 0
}

#[test]
fn ipu_dma_channels_3_and_4() {
    let mut mem = Memory::new();
    mem.hardware.dma_control = 1; // enable DMAC

    // Fill RAM with test data for TO_IPU (Channel 4)
    let ram_addr = 0x0010_0000;
    for i in 0..4 {
        mem.write_u128(ram_addr + i * 16, (i as u128 + 1) * 0x1111_2222_3333_4444)
            .unwrap();
    }

    // Configure DMA Channel 4 (TO_IPU, base 0x1000_b400)
    // D4_MADR = ram_addr
    // D4_QWC = 4
    // D4_CHCR = 0x100 (STR) | 1 (DIR from memory)
    mem.write_u32(0x1000_b410, ram_addr).unwrap();
    mem.write_u32(0x1000_b420, 4).unwrap();
    mem.write_u32(0x1000_b400, 0x101).unwrap();

    // After transfer, in_fifo should have 4 quadwords
    assert_eq!(mem.ipu.in_fifo.len(), 4);
    assert_eq!(mem.read_u32(0x1000_2010).unwrap() & 0xf, 4);

    // Verify channel completed
    assert_eq!(mem.read_u32(0x1000_b400).unwrap() & 0x100, 0); // STR cleared
    assert_eq!(mem.read_u32(0x1000_b420).unwrap(), 0); // QWC == 0
}

const FDEC: u32 = 4 << 28;
const SETIQ: u32 = 5 << 28;
const BUSY: u64 = 1 << 63;

#[test]
fn fdec_skips_bits_and_peeks_in_stream_order_across_fifo_wrap() {
    let mut ipu = Ipu::new();
    assert_eq!(ipu.read_top(), BUSY);
    // Put the first word of the stream in the last slot of the ring.
    for _ in 0..7 {
        assert!(ipu.push_in_fifo(16, 0));
        ipu.advance_bp(128);
    }
    let first = [
        0, 0, 1, 0xb3, 0x85, 0x4f, 0x73, 0x91, 0xde, 0xad, 0xab, 0x11, 0x22, 0x33, 0x44, 0x55,
    ];
    assert!(ipu.push_in_fifo(16, u128::from_le_bytes(first)));
    assert_eq!(ipu.read_cmd(), 0x0000_01b3);
    ipu.write_cmd(FDEC);
    assert_eq!(ipu.read_cmd(), 0x0000_01b3);
    assert_eq!(ipu.bp, 0);
    ipu.write_cmd(FDEC | 36);
    assert_eq!(ipu.read_cmd(), 0x54f7_391d);
    assert_eq!(ipu.bp, 36);
    ipu.write_cmd(FDEC | 60);
    assert_eq!(ipu.read_cmd(), 0x2233_4455);
    ipu.interrupt = false;
    ipu.write_cmd(FDEC | 20);
    assert_ne!(ipu.read_cmd() & BUSY, 0);
    assert_eq!(ipu.read_top(), BUSY);
    assert!(!ipu.interrupt);
    assert!(ipu.push_in_fifo(16, 0x9988_7766));
    assert_eq!(ipu.read_cmd(), 0x4556_6778);
    assert_eq!(ipu.read_top(), ipu.read_cmd());
    assert!(ipu.interrupt);
    ipu.write_cmd(FDEC | 12);
    assert_eq!(ipu.read_cmd(), 0x6677_8899);
    assert_eq!(ipu.read_bp(), 1 << 8);
}

#[test]
fn pending_fdec_resumes_with_dma_input_after_a_snapshot() {
    let mut ps2 = Ps2::new(0x100000);
    let mem = ps2.memory_mut();
    mem.hardware.dma_control = 1;
    mem.write_u32(0x1000_2000, 126).unwrap();
    mem.write_u32(0x1000_f000, 1 << 8).unwrap();
    mem.write_u32(0x1000_2000, FDEC | 3).unwrap();
    mem.write_u128(0x1000_7010, 0).unwrap();
    assert_eq!(mem.read_u64(0x1000_2000).unwrap() & BUSY, BUSY);
    assert_eq!(mem.read_u32(0x1000_2010).unwrap() >> 31, 1);
    assert_eq!(mem.hardware.intc_stat & (1 << 8), 0);
    let state = ps2.save_state();
    assert!(!state.is_empty());
    let finish = |mem: &mut Memory| {
        mem.write_u128(0x0010_0000, 0x00ff_6745_2301).unwrap();
        mem.write_u32(0x1000_b410, 0x0010_0000).unwrap();
        mem.write_u32(0x1000_b420, 1).unwrap();
        mem.write_u32(0x1000_b400, 0x101).unwrap();
        mem.advance(1);
        assert_eq!(mem.read_u64(0x1000_2000).unwrap(), 0x0246_8acf);
        assert_eq!(mem.read_u32(0x1000_2020).unwrap(), 0x101);
        assert_eq!(mem.hardware.intc_stat & (1 << 8), 1 << 8);
        mem.write_u32(0x1000_f000, 1 << 8).unwrap();
        mem.advance(1);
        assert_eq!(mem.hardware.intc_stat & (1 << 8), 0);
    };
    finish(ps2.memory_mut());
    ps2.load_state(&state).unwrap();
    finish(ps2.memory_mut());
}

#[test]
fn setiq_waits_for_the_entire_unaligned_matrix_and_leaves_the_following_bits() {
    let mut ipu = Ipu::new();
    ipu.write_cmd(124);
    ipu.interrupt = false;
    ipu.write_cmd(SETIQ | 8);
    // Skip one complete quadword and four bits. The 64-byte matrix
    // straddles five further quadwords and is followed by 0x04142434.
    assert!(ipu.push_in_fifo(16, 0));
    for block in 0..4 {
        let bytes = std::array::from_fn(|i| (block * 16 + i) as u8);
        assert!(ipu.push_in_fifo(16, u128::from_le_bytes(bytes)));
    }
    assert!(ipu.busy);
    assert!(!ipu.interrupt);
    assert_eq!(ipu.intra_matrix, DEFAULT_INTRA_MATRIX);
    assert!(ipu.push_in_fifo(16, 0x0044_4342_4140));
    assert!(!ipu.busy);
    assert!(ipu.interrupt);
    let expected = std::array::from_fn(|i| ((i << 4) | ((i + 1) >> 4)) as u8);
    assert_eq!(ipu.intra_matrix, expected);
    assert_eq!(ipu.non_intra_matrix, DEFAULT_NON_INTRA_MATRIX);
    assert_eq!(ipu.read_bp(), 0x104);
    assert_eq!(ipu.read_top(), 0x0414_2434);
}

#[test]
fn reset_aborts_a_starved_fdec_and_the_next_fifo_write_does_not_restart_it() {
    let mut ipu = Ipu::new();
    ipu.write_cmd(FDEC | 63);
    assert!(ipu.busy);
    assert!(!ipu.interrupt);
    ipu.write_ctrl(1 << 30);
    assert!(ipu.interrupt);
    ipu.interrupt = false;
    assert!(ipu.push_in_fifo(16, u128::MAX));
    assert_eq!(ipu.bp, 0);
    assert!(!ipu.busy);
    assert!(!ipu.interrupt);
}
