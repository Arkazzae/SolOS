//! Synthetic macroblocks sent through the SH-4 bus. No image or BIOS is needed.
use dreamcast::{Bus, Dreamcast, Machine, machine::VRAM_SIZE};

const BASE: u32 = 0xA05F_8148;
const CTRL: u32 = 0xA05F_814C;
const COUNT: u32 = 0xA05F_8150;
const FIFO: u32 = 0x1080_0000;
const ISTNRM: u32 = 0xA05F_6900;
const YUV_DONE: u32 = 1 << 6;

fn feed(m: &mut Machine, bytes: &[u8]) {
    for chunk in bytes.chunks_exact(8) {
        m.write64(FIFO, u64::from_le_bytes(chunk.try_into().unwrap())).unwrap();
    }
}

#[test]
fn dma_420_reuses_chroma_for_two_rows_and_interleaves_all_four_luma_tiles() {
    let mut m = Machine::new();
    m.write32(CTRL, 0).unwrap();
    m.write32(BASE, 0xFF00_1007).unwrap();
    assert_eq!(m.read32(BASE).unwrap(), 0x1000);
    // U, V, then the four Y tiles. Each 8x8 tile starts at a distinct value.
    for (i, byte) in m.ram[..384].iter_mut().enumerate() {
        *byte = (i / 64 * 32 + i % 64) as u8;
    }
    m.write32(0xFFA0_0020, 0x0C00_0000).unwrap(); // SAR2
    m.write32(0xA05F_6800, FIFO).unwrap();
    m.write32(0xA05F_6804, 384).unwrap();
    m.write32(0xA05F_6808, 1).unwrap();
    assert_eq!(m.ta.packets, 0);
    assert_eq!(m.read32(COUNT).unwrap(), 1);
    let tex = &m.vram[0x1000..];
    assert_eq!(tex[..4], [0, 64, 32, 65]);
    assert_eq!(tex[16..20], [4, 96, 36, 97]);
    assert_eq!(tex[32..36], [0, 72, 32, 73]);
    assert_eq!(tex[256..260], [32, 128, 64, 129]);
    assert_eq!(tex[508..512], [63, 222, 95, 223]);
}

#[test]
fn store_queues_deliver_422_in_two_independent_eight_line_strips() {
    let mut m = Machine::new();
    m.write32(CTRL, 1 << 24).unwrap();
    m.write32(0xFF00_0038, 4 << 2).unwrap(); // QACR0
    for i in 0..16 {
        assert_eq!(m.read32(COUNT).unwrap(), 0);
        for j in 0..8 {
            let at = i * 32 + j * 4;
            m.write32(0xE080_0000 + j * 4, u32::from_le_bytes([(at / 8) as u8; 4])).unwrap();
        }
        m.pref(0xE080_0000);
    }
    assert_eq!(m.read32(COUNT).unwrap(), 1);
    assert_eq!(m.vram[..4], [0, 16, 8, 16]);
    assert_eq!(m.vram[32..36], [1, 17, 9, 17]);
    assert_eq!(m.vram[256..260], [32, 48, 40, 48]);
    assert_eq!(m.vram[508..512], [39, 63, 47, 63]);
}

#[test]
fn a_grid_wraps_at_the_end_of_vram_and_interrupts_only_after_the_last_block() {
    let mut m = Machine::new();
    m.write32(0xA05F_6910, YUV_DONE).unwrap();
    m.write32(BASE, VRAM_SIZE as u32 - 32).unwrap();
    m.write32(CTRL, 1 | (1 << 8)).unwrap(); // 2x2
    for index in 0..4 {
        m.write32(COUNT, 99).unwrap();
        assert_eq!(m.read32(COUNT).unwrap(), index);
        assert!(m.holly.irq().is_none());
        feed(&mut m, &[index as u8 + 1; 384]);
    }
    assert_eq!(m.read32(COUNT).unwrap(), 4);
    assert_eq!(m.holly.irq(), Some((2, 0x3A0)));
    assert_eq!(m.vram[VRAM_SIZE - 32..], [1; 32]);
    assert_eq!(m.vram[..32], [2; 32]);
    assert_eq!(m.vram[32..64], [1; 32]);
    assert_eq!(m.vram[992..1024], [3; 32]);
    assert_eq!(m.vram[1024..1056], [4; 32]);
    m.write32(ISTNRM, YUV_DONE).unwrap();
    feed(&mut m, &[5; 32]);
    assert_eq!(m.read32(COUNT).unwrap(), 0);
    assert!(m.holly.irq().is_none());
}

#[test]
fn resume_keeps_partial_data_and_grid_position_but_reprogramming_discards_them() {
    let mut dc = Dreamcast::new();
    dc.m.write32(CTRL, 1 << 16 | 1).unwrap(); // two separate 16x16 textures
    feed(&mut dc.m, &[9; 32]);
    dc.m.write32(BASE, 0).unwrap();
    feed(&mut dc.m, &[1; 384]);
    feed(&mut dc.m, &[2; 96]);
    let saved = dc.save_state();
    dc.m.write32(CTRL, 0).unwrap();
    feed(&mut dc.m, &[3; 384]);
    assert_eq!(dc.m.vram[..512], [3; 512]);
    dc.load_state(&saved).unwrap();
    assert_eq!(dc.m.read32(COUNT).unwrap(), 1);
    assert_eq!(dc.m.vram[..512], [1; 512]);
    assert_eq!(dc.m.vram[512..1024], [0; 512]);
    feed(&mut dc.m, &[4; 288]);
    assert_eq!(dc.m.read32(COUNT).unwrap(), 2);
    assert_eq!(dc.m.vram[512..516], [2, 4, 2, 4]);
    assert_eq!(dc.m.vram[1020..1024], [2, 4, 4, 4]);
}

#[test]
fn legacy_state_accepts_no_trailer_and_rejects_an_oversized_pending_block() {
    let mut dc = Dreamcast::new();
    let mut state = dc.save_state();
    feed(&mut dc.m, &[9; 32]);
    dc.load_state(&state).unwrap();
    feed(&mut dc.m, &[5; 384]);
    assert_eq!(dc.m.vram[..512], [5; 512]);

    // A complete 4:2:0 block can never still be pending, even with a valid checksum.
    state.truncate(state.len() - 4);
    state.extend_from_slice(b"YUV\x01");
    state.extend_from_slice(&384u16.to_le_bytes());
    state.extend_from_slice(&[0; 384]);
    state.extend_from_slice(&crc32fast::hash(&state).to_le_bytes());
    assert!(dc.load_state(&state).is_err());
    assert_eq!(dc.m.vram[..512], [5; 512]);
}
