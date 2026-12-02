use super::*;
use savestate::State;

fn compressed(header: u8) -> Vec<u8> {
    let mut seed = 0x4c91_a72du32;
    let mut bytes = vec![0; 131072];
    for byte in &mut bytes {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        *byte = (seed >> 24) as u8;
    }
    bytes[0] = header | (bytes[0] & 15);
    bytes
}

#[test]
fn all_layout_and_context_modes_match_independent_snes9x_output() {
    // Synthetic, original input; hashes of 4096 bytes from independently
    // compiled Snes9x 1bcc369e89f08243e0a462882fb1f3e42e51de3a.
    let expected = [
        0x4dcb98a594d0573e,
        0xb773a7d016d39ca0,
        0x2da115c685f820c4,
        0xb8a082f4cc1442a0,
        0x4dd99bfa7c6116ef,
        0x27ee75f38f613601,
        0x9dc86b361843bd84,
        0xc04956c2c2d75dde,
        0x5ca65e54ebf7c00c,
        0xecc1ac8fbad00c72,
        0xf5d5b746380905f0,
        0xf9aa228df402a569,
        0xc441cbdaf1caf280,
        0x3929787f3cb4478d,
        0x9b9dfdb4d3d0d594,
        0x6b2b2d9dcb1be89c,
    ];
    for (mode, golden) in expected.into_iter().enumerate() {
        let input = compressed((mode as u8) << 4);
        let mut read = |addr: u32| input[addr as usize % input.len()];
        let mut decoder = Decoder::new(0, &mut read);
        let mut hash = 0xcbf29ce484222325u64;
        for _ in 0..4096 {
            hash = (hash ^ u64::from(decoder.next(&mut read))).wrapping_mul(0x100000001b3);
        }
        assert_eq!(hash, golden, "header {:02x}", mode << 4);
        assert!(decoder.valid());
    }
}

#[test]
fn stream_snapshot_preserves_pending_plane_bytes_and_adaptive_contexts() {
    for mode in 0..16 {
        let input = compressed(mode << 4);
        let mut read = |addr: u32| input[addr as usize % input.len()];
        let mut decoder = Decoder::new(0, &mut read);
        for position in [1, 7, 16, 31, 129, 1024, 4095] {
            // Advance to different points, including the pending second
            // plane byte and transitions between tile rows and plane pairs.
            for _ in 0..position {
                decoder.next(&mut read);
            }
            let mut state = Vec::new();
            decoder.save(&mut state);
            let mut restored = Decoder::default();
            restored.load(&mut state.as_slice()).unwrap();
            assert!(restored.valid());
            for n in 0..257 {
                assert_eq!(
                    restored.next(&mut read),
                    decoder.next(&mut read),
                    "mode={mode}, position={position}, byte={n}"
                );
            }
        }
    }
}

#[test]
fn all_eight_dma_channels_gate_the_stream_and_clear_only_the_completed_request() {
    let input = compressed(0);
    for channel in 0..8 {
        let bit = 1 << channel;
        let mut chip = Sdd1::new();
        let source = 0xc00000;
        for (reg, value) in [(2, 0), (3, 0), (4, 0xc0), (5, 3), (6, 0)] {
            chip.observe_dma_write(0x4300 + channel * 16 + reg, value);
        }
        chip.write_register(0x4800, 0);
        chip.write_register(0x4801, bit);
        assert_eq!(
            chip.read_stream(source, &input),
            input[0],
            "disabled chip must read raw ROM"
        );
        chip.write_register(0x4800, bit);
        assert_eq!(
            chip.read_stream(source + 1, &input),
            input[1],
            "source must match the DMA latch"
        );
        assert_eq!(chip.read_stream(source, &input), 213);
        assert_eq!(chip.read_stream(source, &input), 127);
        chip.write_register(0x4801, bit | (1 << ((channel + 1) & 7)));
        assert_eq!(chip.read_stream(source, &input), 0);
        assert_eq!(chip.read_register(0x4800, &input), bit);
        assert_eq!(chip.read_register(0x4801, &input), 1 << ((channel + 1) & 7));
        assert!(!chip.active);
        assert_eq!(chip.read_stream(source, &input), input[0]);
    }
}

#[test]
fn decoder_input_crosses_bank_boundaries_using_the_current_mmc_mapping() {
    let input = compressed(0);
    let mut rom = vec![0; 0x600000];
    // Logical CFFFFE maps to the end of physical bank 4; D00000 maps
    // to bank 1. Source reads must not just walk a contiguous file slice.
    rom[0x4ffffe..0x500000].copy_from_slice(&input[..2]);
    rom[0x100000..0x120000 - 2].copy_from_slice(&input[2..]);
    let mut chip = Sdd1::new();
    chip.write_register(0x4804, 4);
    for (reg, value) in [(2, 0xfe), (3, 0xff), (4, 0xcf), (5, 0), (6, 0x10)] {
        chip.observe_dma_write(0x4300 + reg, value);
    }
    chip.write_register(0x4800, 1);
    chip.write_register(0x4801, 1);
    let mut hash = 0xcbf29ce484222325u64;
    for _ in 0..4096 {
        hash = (hash ^ u64::from(chip.read_stream(0xcffffe, &rom))).wrapping_mul(0x100000001b3);
    }
    assert_eq!(hash, 0x4dcb98a594d0573e);
    assert_eq!(chip.request, 0);
}

#[test]
fn chip_snapshot_restores_the_active_stream_source_and_remaining_dma_count() {
    let input = compressed(0);
    let mut chip = Sdd1::new();
    for (reg, value) in [(2, 0), (3, 0), (4, 0xc0), (5, 0), (6, 0x10)] {
        chip.observe_dma_write(0x4350 + reg, value);
    }
    chip.write_register(0x4800, 0x20);
    chip.write_register(0x4801, 0x20);
    let mut hash = 0xcbf29ce484222325u64;
    for _ in 0..17 {
        hash = (hash ^ u64::from(chip.read_stream(0xc00000, &input))).wrapping_mul(0x100000001b3);
    }
    let mut snapshot = Vec::new();
    chip.save(&mut snapshot);
    let mut restored = Sdd1::new();
    restored.load(&mut snapshot.as_slice()).unwrap();
    assert!(restored.valid());
    assert_eq!(restored.sizes[5], 4096 - 17);
    for _ in 17..4096 {
        let byte = restored.read_stream(0xc00000, &input);
        assert_eq!(chip.read_stream(0xc00000, &input), byte);
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
    assert_eq!(hash, 0x4dcb98a594d0573e);
    assert_eq!(restored.request, 0);
    assert_eq!(restored.enable, 0x20);
}
