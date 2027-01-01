//! Tests for the PS2 Image Processing Unit (IPU) registers, FIFO queues,
//! commands, and DMA channels 3 and 4.

use ps2::ipu::{Fifo, Ipu, DEFAULT_INTRA_MATRIX, DEFAULT_NON_INTRA_MATRIX};
use ps2::Memory;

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
