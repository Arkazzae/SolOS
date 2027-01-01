mod common;
use snes::{Error, HEIGHT, Mapper, Region, Snes, WIDTH};

/// Drive the cartridge ports from the S-CPU. Save between the two bytes of a
/// result, then let a fresh machine finish the read through the bank mirror.
#[test]
fn dsp3_and_dsp4_resume_in_the_middle_of_a_result_without_firmware() {
    // DSP-3 sets a 66 × 65 board, then finds cell (3, 5).
    // DSP-4 multiplies 0x0700 by 2 as in the race startup.
    for (title, bank, command, expected) in [
        (&b"SD\xb6\xde\xdd\xc0\xde\xd1GX"[..], 0x20, [6, 66, 65, 3, 3, 5], 333u16),
        (&b"TOP GEAR 3000"[..], 0x30, [0, 0, 0, 7, 2, 0], 0x0e00),
    ] {
        let mut p = common::Program::new();
        for byte in command {
            p.0.extend([0xa9, byte, 0x8f, 0x00, 0x80, bank]); // LDA #byte, STA long
        }
        p.0.extend([0xaf, 0x00, 0x80, bank, 0x85, 0]); // LDA long, STA $00
        p.0.extend([0xaf, 0xff, 0xbf, bank | 0x80, 0x85, 1, 0xdb]);
        let mut rom = common::rom(&p.0);
        rom[0x7fc0..0x7fc0 + title.len()].copy_from_slice(title);
        rom[0x7fd5] = 0x30;
        rom[0x7fd6] = if bank == 0x20 { 5 } else { 3 };
        rom[0x7fd8] = if bank == 0x20 { 3 } else { 0 };
        let mut snes = Snes::new(&rom).unwrap();
        for _ in 0..16 {
            snes.step();
        }
        let [lo, hi] = expected.to_le_bytes();
        assert_eq!(snes.peek(0), lo);
        let port = u32::from(bank) << 16 | 0x8000;
        assert_eq!(snes.peek(port), hi);
        assert_eq!(snes.peek(port | 0x4000) & 0x90, 0x90);
        let mut copy = Snes::new(&rom).unwrap();
        copy.load_state(&snes.save_state()).unwrap();
        for machine in [&mut snes, &mut copy] {
            for _ in 0..3 {
                machine.step();
            }
            assert!(machine.stopped());
            assert_eq!(machine.peek(1), hi);
        }
        assert_eq!(snes.save_state(), copy.save_state());
    }
}

#[test]
fn long_multichannel_dma_yields_each_field_and_defers_cpu_and_nmi() {
    for region in [Region::Ntsc, Region::Pal] {
        for interlace in [false, true] {
            check_long_dma(region, interlace);
        }
    }
}

fn check_long_dma(region: Region, interlace: bool) {
    let mut p = common::Program::new();
    p.write(0x2133, u8::from(interlace));
    p.write(0x4200, 0x80);
    for channel in 0..8 {
        let base = 0x4300 + channel * 16;
        for (reg, value) in [(0, 8), (1, 0x26), (2, 0), (3, 0x90), (4, 0), (5, 0), (6, 0)] {
            p.write(base + reg, value);
        }
    }
    p.write(0x420b, 0xff); // eight 64 KiB fixed-source transfers
    p.write(0, 0x77); // must wait for all eight channels
    p.0.extend([0xcb, 0x80, 0xfd]);
    let mut rom = common::rom(&p.0);
    rom[0x1000] = 0x5a;
    rom[0x7fd9] = if region == Region::Pal { 2 } else { 1 };
    rom[0x700..0x706].copy_from_slice(&[0xe6, 1, 0xad, 0x10, 0x42, 0x40]);
    rom[0x7ffa..0x7ffc].copy_from_slice(&0x8700u16.to_le_bytes());
    let mut snes = Snes::new(&rom).unwrap();
    let mut previous = 0;
    // With WRAM refresh this job spans thirteen NTSC or eleven PAL fields.
    let (busy_fields, field_clocks, samples) = if region == Region::Pal {
        (10, 425_000..428_000, 630..660)
    } else {
        (12, 357_000..360_000, 500..600)
    };
    for _ in 0..busy_fields {
        snes.run_frame([0; 2]);
        let elapsed = snes.clocks() - previous;
        assert!(
            field_clocks.contains(&elapsed),
            "{region:?}, interlace={interlace}: one call crossed {elapsed} clocks"
        );
        assert_eq!(
            snes.peek(0),
            0,
            "CPU remains halted while DMA is unfinished"
        );
        assert_eq!(
            snes.peek(1),
            0,
            "NMI waits for the DMA engine to release the bus"
        );
        assert!(samples.contains(&(snes.audio().len() / 2)));
        previous = snes.clocks();
    }
    let state = snes.save_state();
    let mut fresh = Snes::new(&rom).unwrap();
    fresh.load_state(&state).unwrap();
    snes.run_frame([snes::A, 0]);
    fresh.run_frame([snes::A, 0]);
    assert_eq!(snes.peek(0), 0x77);
    assert!(snes.peek(1) > 0);
    assert_eq!(snes.save_state(), fresh.save_state());
    assert_eq!(snes.frame(), fresh.frame());
    assert_eq!(snes.audio(), fresh.audio());
}

#[test]
fn software_initialized_midframe_hdma_draws_gradient_and_resumes() {
    let mut p = common::Program::new();
    for (addr, value) in [
        (0x420c, 0),
        (0x212c, 0),
        (0x212d, 0),
        (0x2121, 0),
        (0x2122, 0),
        (0x2122, 0),
        (0x2130, 0),
        (0x2131, 0x20),
        (0x2132, 0xe0),
        (0x2100, 15),
    ] {
        p.write(addr, value);
    }
    // Let frame setup run with HDMA disabled, then initialize a channel
    // by hand as software such as Yoshi's Island does.
    p.0.extend([0xad, 0x12, 0x42, 0x29, 0x80, 0xf0, 0xf9]); // wait for VBlank
    p.0.extend([0xad, 0x12, 0x42, 0x29, 0x80, 0xd0, 0xf9]); // wait for active field
    for (addr, value) in [
        (0x4300, 0),
        (0x4301, 0x32),
        (0x4304, 0),
        (0x4302, 0),
        (0x4303, 0x93),
        (0x4308, 0),
        (0x4309, 0x93),
        (0x430a, 1),
        (0x420c, 1),
        (0, 1),
    ] {
        p.write(addr, value);
    }
    p.0.extend([0xcb, 0x80, 0xfd]);
    let mut rom = common::rom(&p.0);
    rom[0x1300..0x1304].copy_from_slice(&[0x82, 0x21, 0x23, 0]);
    let mut snes = Snes::new(&rom).unwrap();
    for _ in 0..100_000 {
        snes.step();
        if snes.peek(0) != 0 {
            break;
        }
    }
    assert_eq!(snes.peek(0), 1);
    let state = snes.save_state();
    let mut restored = Snes::new(&rom).unwrap();
    restored.load_state(&state).unwrap();
    snes.run_frame([0; 2]);
    restored.run_frame([0; 2]);
    assert_eq!(snes.save_state(), restored.save_state());
    assert_eq!(snes.frame(), restored.frame());
    assert_eq!(snes.audio(), restored.audio());
    let mut rows = Vec::new();
    for line in snes.frame().chunks_exact(WIDTH) {
        assert!(line.iter().all(|&p| p == line[0]));
        if rows.last().copied() != Some(line[0]) {
            rows.push(line[0]);
        }
    }
    assert_eq!(
        rows,
        vec![0, 1, 3],
        "HDMA changes fixed red during the active field"
    );
    for version in [6, 7] {
        let mut old = state.clone();
        old[7] = version;
        assert_eq!(restored.load_state(&old), Err(Error::BadState));
    }
}

#[test]
fn superfx_plots_tile_in_cart_ram_interrupts_cpu_and_resumes_mid_program() {
    let mut shader = Vec::new();
    for row in 0..8 {
        shader.extend([0xa2, row, 0xa1, 0]); // IBT R2,y; IBT R1,0
        for pixel in 0..8 {
            shader.extend([0xa0, if pixel % 2 == 0 { 1 } else { 2 }, 0x4e, 0x4c]);
        }
    }
    shader.extend([0x3d, 0x4c, 0]); // RPIX flushes both pixel buffers; STOP raises IRQ
    let mut rom = common::display_rom();
    let end = rom[..0x100]
        .windows(3)
        .position(|w| w == [0xcb, 0x80, 0xfd])
        .unwrap()
        + 3;
    let display = rom[..end].to_vec();
    let mut p = common::Program::new();
    p.0.extend([0x18, 0xfb, 0xc2, 0x30]); // native, 16-bit A/X/Y
    p.0.push(0xa9);
    p.0.extend(((shader.len() - 1) as u16).to_le_bytes());
    p.0.extend([0xa2, 0, 0x92, 0xa0, 0, 1, 0x54, 0x70, 0, 0xe2, 0x20]); // MVN 00 -> 70
    p.0.extend([0xa9, 0, 0x48, 0xab]); // restore DBR=0
    for (addr, value) in [(0x3034, 0x70), (0x303a, 9), (0x3038, 0), (0x3037, 0)] {
        p.write(addr, value);
    }
    p.0.push(0x58); // CLI before starting the controlled GSU job
    p.write(0x301e, 0);
    p.write(0x301f, 1);
    p.0.push(0xcb); // WAI, woken by GSU STOP IRQ
    p.0.extend(display);
    let source =
        p.0.windows(5)
            .position(|w| w == [0xa9, 0x90, 0x8d, 3, 0x43])
            .unwrap();
    p.0[source + 1] = 0x60; // tile DMA comes from the cart RAM low window
    assert!(p.0.len() < 0x100);
    rom[..p.0.len()].copy_from_slice(&p.0);
    rom[0x1200..0x1200 + shader.len()].copy_from_slice(&shader);
    let handler = [0xe6, 2, 0xad, 0x31, 0x30, 0x40]; // IRQ counter, read SFR high, RTI
    rom[0x300..0x300 + handler.len()].copy_from_slice(&handler);
    rom[0x7fee..0x7ff0].copy_from_slice(&0x8300u16.to_le_bytes());
    rom[0x7fd6] = 0x15;
    rom[0x7fda] = 0x33;
    rom[0x7fbd] = 5;
    rom[0x7fd8] = 0;
    let mut snes = Snes::new(&rom).unwrap();
    assert_eq!(snes.cartridge().ram_bytes, 32768);
    for _ in 0..2000 {
        snes.step();
        if snes.peek(0x3030) & 0x20 != 0 {
            break;
        }
    }
    assert_ne!(snes.peek(0x3030) & 0x20, 0);
    for _ in 0..12 {
        snes.step();
    }
    let state = snes.save_state();
    let mut restored = Snes::new(&rom).unwrap();
    restored.load_state(&state).unwrap();
    for _ in 0..3 {
        snes.run_frame([0; 2]);
        restored.run_frame([0; 2]);
    }
    assert_eq!(
        snes.peek(2),
        1,
        "GSU STOP IRQ enters the CPU handler exactly once"
    );
    for (x, pixel) in snes.frame().iter().enumerate() {
        assert_eq!(*pixel, if x % 2 == 0 { 0x001f } else { 0x03e0 });
    }
    assert_eq!(snes.save_state(), restored.save_state());
    assert_eq!(snes.frame(), restored.frame());
    assert_eq!(snes.audio(), restored.audio());
    let mut bad = state;
    let source = 16 + 18 + 4 + 32768 + 32 + 2;
    bad[source..source + 4].fill(255); // invalid GSU source-register selector
    let intact = restored.save_state();
    assert_eq!(restored.load_state(&bad), Err(Error::BadState));
    assert_eq!(restored.save_state(), intact);
}

#[test]
#[ignore = "fetch Krom's pinned ROMs and pictures with cores/snes/tests/roms/fetch-gsu-roms.py"]
fn public_gsu_instruction_roms_match_all_31_reference_screens() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/roms/gsu");
    for name in [
        "ADC",
        "ADD",
        "AND",
        "ASR",
        "BIC",
        "CACHEINJECT",
        "CMP",
        "DEC",
        "DIV2",
        "FMULT",
        "HIB",
        "IBT",
        "INC",
        "IWT",
        "LMULT",
        "LOB",
        "LSR",
        "MERGE",
        "MOVE",
        "MOVES",
        "MULT",
        "NOT",
        "OR",
        "ROL",
        "ROR",
        "SBC",
        "SEX",
        "SUB",
        "SWAP",
        "UMULT",
        "XOR",
    ] {
        let rom =
            std::fs::read(root.join(format!("GSU{name}.sfc"))).expect("run fetch-gsu-roms.py");
        let golden =
            std::fs::read(root.join(format!("GSU{name}.rgb555"))).expect("run fetch-gsu-roms.py");
        assert_eq!(golden.len(), WIDTH * HEIGHT * 2);
        let mut snes = Snes::new(&rom).unwrap();
        assert_eq!(snes.cartridge().mapper, Mapper::SuperFx);
        for _ in 0..180 {
            snes.run_frame([0; 2]);
        }
        assert_eq!((snes.width(), snes.height()), (WIDTH, HEIGHT));
        let differences = snes
            .frame()
            .iter()
            .zip(golden.chunks_exact(2))
            .filter(|(pixel, bytes)| **pixel != u16::from_le_bytes([bytes[0], bytes[1]]))
            .count();
        assert_eq!(
            differences, 0,
            "GSU{name}: pixels differ from Krom's reference"
        );
    }
}

#[test]
fn sa1_host_irq_uses_native_vector_override_and_survives_4211_read() {
    let mut p = common::Program::new();
    p.0.extend([0x18, 0xfb]); // native mode
    for (address, value) in [(0x2201, 0x80), (0x2203, 0x20), (0x2204, 0x82), (0x2200, 0)] {
        p.write(address, value);
    }
    p.0.extend([0x58, 0xcb, 0x80, 0xfd]); // CLI; WAI; BRA WAI
    let mut rom = common::rom(&p.0);
    rom[0x7fd5] = 0x23;
    rom[0x7fd6] = 0x35;
    let mut sa = common::Program::new();
    for (address, value) in [(0x220e, 0), (0x220f, 0x83), (0x2209, 0xc0)] {
        sa.write(address, value);
    }
    sa.0.push(0xdb); // STP
    rom[0x220..0x220 + sa.0.len()].copy_from_slice(&sa.0);
    // Reading the 5A22 IRQ flag must not acknowledge a cartridge IRQ.
    let handler = [
        0xe6, 1, 0xad, 0x11, 0x42, 0xad, 0x00, 0x23, 0x29, 0x80, 0x85, 2, 0xa9, 0x80, 0x8d, 2,
        0x22, 0x40,
    ];
    rom[0x300..0x300 + handler.len()].copy_from_slice(&handler);
    let mut snes = Snes::new(&rom).unwrap();
    for _ in 0..2000 {
        snes.step();
    }
    assert_eq!(snes.peek(1), 1, "SA-1 IRQ enters the override handler once");
    assert_eq!(snes.peek(2), 0x80, "4211 leaves cartridge request asserted");
    assert_eq!(
        snes.peek(0x2300),
        0x40,
        "SIC clears the request, retaining the vector switch"
    );
    assert!(!snes.stopped());
}

#[test]
fn sa1_cpu_converts_shared_bitmap_for_snes_dma_and_snapshot_resume() {
    let mut rom = common::display_rom();
    let end = rom[..0x100]
        .windows(3)
        .position(|w| w == [0xcb, 0x80, 0xfd])
        .unwrap()
        + 3;
    let display = rom[..end].to_vec();
    let mut p = common::Program::new();
    for (addr, value) in [(0x2203, 0), (0x2204, 0x82), (0x2200, 0)] {
        p.write(addr, value);
    }
    p.0.extend([0xad, 0x00, 0x23, 0x29, 0x20, 0xf0, 0xf9]); // wait for CC1 ready
    p.write(0x2202, 0x20);
    p.0.extend(display);
    // Redirect the original tile DMA from ROM $9000 to the CC1 BW-RAM window.
    let source =
        p.0.windows(5)
            .position(|w| w == [0xa9, 0x90, 0x8d, 0x03, 0x43])
            .unwrap();
    p.0[source + 1] = 0x60;
    assert!(p.0.len() < 0x100);
    rom[..p.0.len()].copy_from_slice(&p.0);

    let mut sa = common::Program::new();
    // ROM -> BW-RAM DMA, then make a planar tile available through CC1.
    for (addr, value) in [
        (0x2230, 0x84),
        (0x2238, 32),
        (0x2239, 0),
        (0x2232, 0),
        (0x2233, 0x91),
        (0x2234, 0),
        (0x2235, 0),
        (0x2236, 0),
        (0x2237, 0),
        (0x2230, 0xb0),
        (0x2231, 1),
        (0x2232, 0),
        (0x2233, 0),
        (0x2234, 0),
        (0x2235, 0xe0),
        (0x2236, 7),
    ] {
        sa.write(addr, value);
    }
    sa.0.extend([0xcb, 0x80, 0xfd]);
    rom[0x200..0x200 + sa.0.len()].copy_from_slice(&sa.0);
    rom[0x1100..0x1120].fill(0x21); // alternating colour indices 1 and 2
    rom[0x7fd5] = 0x23;
    rom[0x7fd6] = 0x35;
    let mut snes = Snes::new(&rom).unwrap();
    assert_eq!(snes.cartridge().mapper, Mapper::Sa1);
    for _ in 0..2 {
        snes.run_frame([0; 2]);
    }
    assert_eq!(snes.peek(0), 2);
    for (x, pixel) in snes.frame().iter().enumerate() {
        assert_eq!(*pixel, if x % 2 == 0 { 0x001f } else { 0x03e0 });
    }
    assert_eq!(&snes.save_data().unwrap()[..32], &[0x21; 32]);
    let state = snes.save_state();
    let mut restored = Snes::new(&rom).unwrap();
    restored.load_state(&state).unwrap();
    for _ in 0..3 {
        snes.run_frame([snes::A, 0]);
        restored.run_frame([snes::A, 0]);
    }
    assert_eq!(restored.save_state(), snes.save_state());
    assert_eq!(restored.frame(), snes.frame());
    assert_eq!(restored.audio(), snes.audio());
    // Corrupt the chip CPU's E flag, after the main CPU, RAM size and RAM.
    let mut bad = state;
    bad[16 + 18 + 4 + 8192 + 15] = 2;
    let intact = restored.save_state();
    assert_eq!(restored.load_state(&bad), Err(Error::BadState));
    assert_eq!(restored.save_state(), intact);
}

#[test]
fn rom_dma_renders_background_and_nmi_returns_from_wai() {
    let mut snes = Snes::new(&common::display_rom()).unwrap();
    for frame in 1..=4 {
        snes.run_frame([snes::A | snes::START, 0]);
        assert_eq!(snes.peek(0), frame, "one NMI per frame");
    }
    assert_eq!(snes.frame().len(), WIDTH * HEIGHT);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            assert_eq!(
                snes.frame()[y * WIDTH + x],
                if x % 2 == 0 { 0x001f } else { 0x03e0 },
                "pixel {x},{y}"
            );
        }
    }
    assert_eq!(snes.cartridge().mapper, Mapper::LoRom);
    assert_eq!(snes.cartridge().region, Region::Ntsc);
    assert!(!snes.stopped());
}

#[test]
fn snapshot_resumes_cpu_dma_ppu_and_pending_interrupts() {
    let rom = common::display_rom();
    let mut snes = Snes::new(&rom).unwrap();
    // Snapshot during startup, rather than only at a frame boundary.
    for _ in 0..60 {
        snes.step();
    }
    let state = snes.save_state();
    for _ in 0..3 {
        snes.run_frame([snes::B, snes::LEFT]);
    }
    let expected = snes.save_state();
    let picture = snes.frame().to_vec();
    snes.load_state(&state).unwrap();
    for _ in 0..3 {
        snes.run_frame([snes::B, snes::LEFT]);
    }
    assert_eq!(snes.save_state(), expected);
    assert_eq!(snes.frame(), picture);
    let intact = snes.save_state();
    for cut in [0, 1, 7, 16, state.len() / 2, state.len() - 1] {
        assert_eq!(snes.load_state(&state[..cut]), Err(Error::BadState));
        assert_eq!(snes.save_state(), intact);
    }
    let mut trailing = state.clone();
    trailing.push(0);
    assert_eq!(snes.load_state(&trailing), Err(Error::BadState));
    let mut previous = state.clone();
    previous[7] = 1;
    assert_eq!(snes.load_state(&previous), Err(Error::BadState));
    let mut other = rom.clone();
    other[0x1000] ^= 1;
    assert_eq!(
        Snes::new(&other).unwrap().load_state(&state),
        Err(Error::OtherGame)
    );
    let mut copied = vec![0; 512];
    copied.extend_from_slice(&rom);
    assert!(Snes::new(&copied).unwrap().load_state(&state).is_ok());
}

#[test]
fn cartridge_sram_is_persistent_and_size_checked() {
    // LDA #$5a; STA $700123; LDA #$a5; STA $f00124; STP.
    let rom = common::rom(&[
        0xa9, 0x5a, 0x8f, 0x23, 0x01, 0x70, 0xa9, 0xa5, 0x8f, 0x24, 0x01, 0xf0, 0xdb,
    ]);
    let mut snes = Snes::new(&rom).unwrap();
    snes.run_frame([0; 2]);
    assert!(snes.stopped());
    assert_eq!(snes.peek(0xf00123), 0x5a);
    assert_eq!(snes.peek(0x700124), 0xa5);
    let save = snes.save_data().unwrap().to_vec();
    assert_eq!(save.len(), 8192);
    let mut next = Snes::new(&rom).unwrap();
    next.load_save_data(&save).unwrap();
    assert_eq!(next.peek(0x700123), 0x5a);
    assert_eq!(next.load_save_data(&save[..10]), Err(Error::BadSave));
    assert_eq!(next.save_data(), Some(save.as_slice()));
}

#[test]
fn pal_and_stopped_cpu_keep_the_video_clock_running() {
    let mut rom = common::rom(&[0xdb]);
    rom[0x7fd9] = 2;
    let mut snes = Snes::new(&rom).unwrap();
    snes.run_frame([0; 2]);
    assert!(snes.stopped());
    assert_eq!(snes.cartridge().region, Region::Pal);
    assert!((425568..425574).contains(&snes.clocks()));
    let before = snes.clocks();
    snes.run_frame([0; 2]);
    assert!((425562..425574).contains(&(snes.clocks() - before)));
}

#[test]
fn rom_uploads_brr_produces_stereo_and_resumes_sound_exactly() {
    let mut snes = Snes::new(&common::sound_rom()).unwrap();
    for _ in 0..8 {
        snes.run_frame([0; 2]);
    }
    assert!(snes.stopped(), "S-CPU must complete IPL upload");
    assert_eq!(snes.audio().len() % 2, 0);
    assert!((530..=534).contains(&(snes.audio().len() / 2)));
    assert!(snes.audio().iter().any(|s| s.unsigned_abs() > 20000));
    assert!(
        snes.audio().chunks_exact(2).any(|p| p[0] != p[1]),
        "separate stereo volumes"
    );
    let state = snes.save_state();
    snes.run_frame([0; 2]);
    let expected = snes.audio().to_vec();
    let machine = snes.save_state();
    snes.load_state(&state).unwrap();
    assert!(snes.audio().is_empty());
    snes.run_frame([0; 2]);
    assert_eq!(snes.audio(), expected);
    assert_eq!(snes.save_state(), machine);
}

#[test]
fn mode7_rom_uploads_packed_vram_and_scales_pixels_by_two() {
    let mut snes = Snes::new(&common::mode7_rom()).unwrap();
    for _ in 0..2 {
        snes.run_frame([0; 2]);
    }
    assert!(snes.stopped());
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            assert_eq!(
                snes.frame()[y * WIDTH + x],
                if x % 4 < 2 { 31 } else { 0x3e0 },
                "Mode 7 pixel {x},{y}"
            );
        }
    }
    let state = snes.save_state();
    snes.run_frame([0; 2]);
    let expected = snes.save_state();
    snes.load_state(&state).unwrap();
    snes.run_frame([0; 2]);
    assert_eq!(snes.save_state(), expected);
}

#[test]
fn color_window_rom_clips_and_blends_backdrop_then_resumes_fixed_color() {
    let mut snes = Snes::new(&common::color_window_rom()).unwrap();
    for _ in 0..2 {
        snes.run_frame([0; 2]);
    }
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            assert_eq!(
                snes.frame()[y * WIDTH + x],
                if (64..=191).contains(&x) {
                    0x7c00
                } else {
                    0x3c0f
                },
                "color window {x},{y}"
            );
        }
    }
    let state = snes.save_state();
    snes.run_frame([0; 2]);
    let expected = snes.frame().to_vec();
    snes.load_state(&state).unwrap();
    snes.run_frame([0; 2]);
    assert_eq!(snes.frame(), expected);
}

#[test]
fn interlace_rom_outputs_512_by_478_and_snapshot_keeps_the_other_field() {
    let rom = common::hires_rom(5);
    let mut snes = Snes::new(&rom).unwrap();
    for _ in 0..4 {
        snes.run_frame([0; 2]);
    }
    assert_eq!((snes.width(), snes.height()), (512, 478));
    assert_eq!(snes.frame().len(), 512 * 478);
    for y in 0..478 {
        for x in 1..512 {
            assert_eq!(
                snes.frame()[y * 512 + x],
                if y % 2 == 0 { 31 } else { 0x3e0 },
                "hires field pixel {x},{y}"
            );
        }
    }
    let state = snes.save_state();
    let mut fresh = Snes::new(&rom).unwrap();
    fresh.load_state(&state).unwrap();
    assert_eq!(fresh.frame(), snes.frame());
    assert_eq!((fresh.width(), fresh.height()), (512, 478));
    snes.run_frame([0; 2]);
    fresh.run_frame([0; 2]);
    assert_eq!(snes.frame(), fresh.frame());
    assert_eq!(snes.save_state(), fresh.save_state());
}

#[test]
fn setini_exposes_low_res_pseudo_hires_overscan_and_interlaced_sizes() {
    for (settings, width, height) in [
        (0, 256, 224),
        (4, 256, 239),
        (1, 256, 448),
        (5, 256, 478),
        (8, 512, 224),
        (12, 512, 239),
        (13, 512, 478),
    ] {
        let rom = common::rom(&[0xa9, settings, 0x8d, 0x33, 0x21, 0xdb]);
        let mut snes = Snes::new(&rom).unwrap();
        for _ in 0..4 {
            snes.run_frame([0; 2]);
        }
        assert_eq!(
            (snes.width(), snes.height()),
            (width, height),
            "SETINI={settings:02x}"
        );
        assert_eq!(snes.frame().len(), width * height);
    }
}

#[test]
fn exhirom_boots_from_the_extra_chip_reads_both_chips_and_resumes() {
    let mut rom = vec![0; 0x600000];
    let base = common::rom(&[]);
    rom[0x40ffc0..0x410000].copy_from_slice(&base[0x7fc0..]);
    rom[0x40ffd5] = 0x35;
    rom[0x40ffd7] = 13;
    // Code only exists on the second chip at bank 00:8000. Load from
    // chip 0 through C0 and chip 1 through 40; store into WRAM and SRAM.
    let code = [
        0xaf, 0x00, 0x00, 0xc0, 0x85, 0x00, 0xaf, 0x00, 0x00, 0x40, 0x85, 0x01, 0xa9, 0xa5, 0x8f,
        0x23, 0x61, 0xa0, 0xdb,
    ];
    rom[0x408000..0x408000 + code.len()].copy_from_slice(&code);
    rom[0] = 0x12;
    rom[0x400000] = 0x34;
    let mut snes = Snes::new(&rom).unwrap();
    for _ in 0..4 {
        snes.step();
    }
    let state = snes.save_state();
    let mut restored = Snes::new(&rom).unwrap();
    restored.load_state(&state).unwrap();
    snes.run_frame([0; 2]);
    restored.run_frame([0; 2]);
    assert!(snes.stopped());
    assert_eq!(
        (snes.peek(0), snes.peek(1), snes.peek(0x206123)),
        (0x12, 0x34, 0xa5)
    );
    assert_eq!(snes.save_state(), restored.save_state());
    assert_eq!(snes.save_data().unwrap()[0x123], 0xa5);
}

#[test]
fn fresh_snapshot_rebuilds_the_deadline_for_a_pending_multiplication() {
    let rom = common::rom(&[
        0xa9, 17, 0x8d, 0x02, 0x42, 0xa9, 13, 0x8d, 0x03, 0x42, 0xea, 0xea, 0xea, 0xea, 0xad, 0x16,
        0x42, 0x85, 0, 0xdb,
    ]);
    let mut original = Snes::new(&rom).unwrap();
    for _ in 0..4 {
        original.step();
    }
    let mut restored = Snes::new(&rom).unwrap();
    restored.load_state(&original.save_state()).unwrap();
    original.run_frame([0; 2]);
    restored.run_frame([0; 2]);
    assert_eq!(original.peek(0), 221);
    assert_eq!(original.save_state(), restored.save_state());
}

#[test]
#[ignore = "download gilyon/snes-tests with cores/snes/tests/roms/fetch.sh"]
fn gilyon_full_cpu_rom() {
    let rom = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/roms/cputest-full.sfc"
    ))
    .expect("run cores/snes/tests/roms/fetch.sh");
    let mut snes = Snes::new(&rom).unwrap();
    for _ in 0..300 {
        snes.run_frame([0; 2]);
    }
    // v1.4's success loop, after all 0x64a tests. Failure waits for a pad
    // elsewhere; merely reaching the last test is not sufficient.
    assert_eq!(snes.registers().pbr, 0);
    assert_eq!(
        snes.registers().pc,
        0x81a2,
        "test {:02x}{:02x}",
        snes.peek(0x11),
        snes.peek(0x10)
    );
    assert_eq!([snes.peek(0x10), snes.peek(0x11)], [0x49, 6]);
    assert!(snes.frame().iter().filter(|&&p| p == 0x7fff).count() > 200);
}

#[test]
#[ignore = "download gilyon/snes-tests with cores/snes/tests/roms/fetch.sh"]
fn gilyon_spc_rom_uploads_and_passes_all_tests() {
    let rom = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/roms/spctest.sfc"
    ))
    .expect("run cores/snes/tests/roms/fetch.sh");
    let mut snes = Snes::new(&rom).unwrap();
    for _ in 0..600 {
        snes.run_frame([0; 2]);
    }
    assert_eq!(snes.registers().pbr, 0);
    assert_eq!(
        snes.registers().pc,
        0x8060,
        "SPC ROM must reach its success loop"
    );
    assert_eq!(
        [snes.peek(4), snes.peek(5)],
        [0x57, 5],
        "all 1368 tests must finish"
    );
    assert!(snes.frame().iter().filter(|&&p| p == 0x7fff).count() > 200);
}

#[test]
#[ignore = "build Object dropout test with cores/snes/tests/roms/fetch-ppu-roms.sh"]
fn public_object_dropout_rom_exercises_all_five_panels() {
    let rom = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/roms/object-dropout-test.sfc"
    ))
    .expect("run cores/snes/tests/roms/fetch-ppu-roms.sh (requires C++, make, git, Python/Pillow)");
    let mut snes = Snes::new(&rom).unwrap();
    for _ in 0..8 {
        snes.run_frame([0; 2]);
    }
    assert_eq!(snes.cartridge().title, "OBJECT DROPOUT TEST");
    assert_eq!((snes.width(), snes.height()), (256, 224));
    // Regions derived from the five panels in Marcus Rowe's test v3.
    // Check dropout boundaries and visible controls rather than treating
    // our own screenshot as an independent pixel-accuracy oracle.
    let check = |rect: (usize, usize, usize, usize), visible: bool, panel: &str| {
        let (left, top, right, bottom) = rect;
        let ink = (top..bottom)
            .flat_map(|y| &snes.frame()[y * 256 + left..y * 256 + right])
            .any(|&p| p != 0);
        assert_eq!(ink, visible, "{panel}: {rect:?}");
    };
    check(
        (204, 8, 242, 12),
        true,
        "32 objects: before middle objects enter",
    );
    check((204, 12, 242, 16), false, "32 objects: last four disappear");
    for top in [32, 88] {
        // normal and H/V-flipped 32x32 sprites
        check((24, top, 56, top + 3), true, "34 slivers: control");
        check(
            (24, top + 18, 72, top + 32),
            false,
            "34 slivers: first three disappear",
        );
        check(
            (72, top + 18, 88, top + 32),
            true,
            "34 slivers: half of fourth survives",
        );
    }
    check((192, 144, 256, 148), true, "X=-256 range: control");
    check(
        (192, 148, 256, 152),
        false,
        "X=-256 range: eight invisible objects count",
    );
    check((0, 184, 64, 188), true, "X=-256 time: control");
    check(
        (0, 188, 64, 192),
        false,
        "X=-256 time: ten hidden slivers count",
    );
    check(
        (64, 188, 96, 192),
        true,
        "X=-256 time: third object survives",
    );
    check(
        (0, 196, 32, 200),
        false,
        "X=-256 time: eight hidden slivers remain",
    );
    check(
        (32, 196, 48, 200),
        true,
        "X=-256 time: half of second survives",
    );
    check(
        (48, 196, 64, 200),
        false,
        "X=-256 time: right half is discarded",
    );

    let state = snes.save_state();
    let mut restored = Snes::new(&rom).unwrap();
    restored.load_state(&state).unwrap();
    snes.run_frame([0; 2]);
    restored.run_frame([0; 2]);
    assert_eq!(snes.frame(), restored.frame());
    assert_eq!(snes.save_state(), restored.save_state());
}

#[test]
fn sdd1_cartridge_decompresses_dma_directly_into_vram_and_resumes_pending_dma() {
    for dma_steps in [0, 5, 13] {
        check_sdd1_dma_resume(dma_steps);
    }
}

fn check_sdd1_dma_resume(dma_steps: usize) {
    let rom = common::sdd1_rom();
    let mut snes = Snes::new(&rom).unwrap();
    // SEI/CLD, then 13 pairs of LDA/STA: DMA is armed at this boundary
    // but has not run. Later checkpoints also retain the decoder's partial
    // output and the DMA engine's position in the B-bus transfer pattern.
    for _ in 0..28 + dma_steps {
        snes.step();
    }
    let checkpoint = snes.save_state();
    let mut fresh = Snes::new(&rom).unwrap();
    fresh.load_state(&checkpoint).unwrap();
    for _ in 0..2 {
        snes.run_frame([0; 2]);
        fresh.run_frame([0; 2]);
    }
    assert!(snes.stopped());
    assert_eq!(snes.cartridge().mapper, Mapper::Sdd1);
    assert_eq!(snes.save_state(), fresh.save_state());
    // First decoded tile from the independent Snes9x golden, not from
    // our decoder. Verify every rendered pixel after both DMA channels.
    let tile = [
        213, 127, 0, 37, 247, 198, 226, 181, 41, 207, 20, 31, 106, 195, 151, 121, 166, 236, 205,
        160, 145, 127, 68, 25, 51, 13, 212, 230, 113, 113, 38, 29,
    ];
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let row = (y + 1) & 7;
            let bit = 7 - (x & 7);
            let color = ((tile[row * 2] >> bit) & 1)
                | (((tile[row * 2 + 1] >> bit) & 1) << 1)
                | (((tile[row * 2 + 16] >> bit) & 1) << 2)
                | (((tile[row * 2 + 17] >> bit) & 1) << 3);
            assert_eq!(snes.frame()[y * WIDTH + x], color, "S-DD1 pixel {x},{y}");
        }
    }
    // Chip registers are validated before replacing the live machine.
    let mut corrupt = checkpoint;
    let chip_start = 16 + 18 + 4 + 8192; // header, CPU, SRAM length + bytes
    corrupt[chip_start + 2] = 0x40; // impossible bank-register bits
    let intact = snes.save_state();
    assert_eq!(snes.load_state(&corrupt), Err(Error::BadState));
    assert_eq!(snes.save_state(), intact);
}
