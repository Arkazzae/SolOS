use super::*;
use retro::pad;

const SPIN: u32 = 0x4800_0000;

fn word(data: &mut [u8], at: usize, n: u32) {
    data[at..at + 4].copy_from_slice(&n.to_be_bytes());
}

fn section(dol: &mut Vec<u8>, i: usize, address: u32, words: &[u32]) {
    let offset = dol.len() as u32;
    word(dol, i * 4, offset);
    word(dol, 0x48 + i * 4, address);
    word(dol, 0x90 + i * 4, words.len() as u32 * 4);
    for &w in words {
        dol.extend_from_slice(&w.to_be_bytes());
    }
}

fn program(pc: u32, words: &[u32]) -> Vec<u8> {
    let mut dol = vec![0; 256];
    section(&mut dol, 0, pc, words);
    word(&mut dol, 0xe0, pc);
    dol
}

// A stripped-down PowerPC homebrew. Run the interrupt handler from low
// MEM1, change an XFB pixel via the uncached alias of MEM2 and play a
// looping 24-pair PCM ramp, which straddles the frame boundary.
fn diagnostic() -> Vec<u8> {
    let mut dol = program(
        0x8000_4000,
        &[
            0x3c60_cc00,
            0x3c80_cd00,
            0x3ce0_d001, // bases
            0x3ca0_0010,
            0x60a5_0005,
            0x90a3_2000, // VI, one line
            0x3ca0_0101,
            0x90a3_2048, // 16 pixels
            0x3ca0_1080,
            0x60a5_0800,
            0x90a3_201c, // XFB at physical 0x10010000
            0x3ca0_1001,
            0x60a5_0020,
            0x90a3_5030, // DSP source
            0x38a0_8003,
            0xb0a3_5036, // enable, 3 blocks
            0x38a0_0080,
            0x90a4_6430, // poll SI port 1
            0x3ca0_0800,
            0x90a4_6434, // SI IRQ
            0x38a0_0008,
            0x90a3_3004, // route to PI
            0x7ca0_00a6,
            0x60a5_8000,
            0x7ca0_0124, // enable external IRQs
            SPIN,
        ],
    );
    section(
        &mut dol,
        1,
        0x8000_0500,
        &[
            0x80c4_6404,
            0x74c6_1100, // lwz and andis. A or Start
            0x3ca0_1080,
            0x4182_0008,
            0x3ca0_eb80, // luma 16 or 235
            0x60a5_1080,
            0x90a7_0000,
            0x4c00_0064, // store YUYV, rfi
        ],
    );
    let mut data = vec![0x1080_1080; 8];
    data.extend((1..=24u32).map(|i| (i << 16) | (65536 - i)));
    section(&mut dol, 7, 0x9001_0000, &data);
    dol
}

#[test]
fn interactive_dol_interrupts_video_audio_and_resume() {
    let dol = diagnostic();
    let mut original = Wii::new(&dol).unwrap();
    original.run_frame([0; 4]);
    assert_eq!(original.fault(), None);
    assert_eq!(original.size(), (16, 1));
    assert_eq!(original.pixels(), [0; 16]);
    assert_eq!(original.audio().len(), 1600);
    for (i, pair) in original.audio().chunks_exact(2).enumerate() {
        let value = (i % 24 + 1) as i16;
        assert_eq!(pair, [value, -value]);
    }
    original.run_frame([pad::SOUTH, 0, 0, 0]);
    assert_eq!(original.pixels()[..2], [65535, 0]);
    assert_eq!(original.memory.read_u32(0x1001_0000), Ok(0xeb80_1080));
    let state = original.save_state();
    assert!(state.len() < 6000);
    let mut resumed = Wii::new(&dol).unwrap();
    resumed.load_state(&state).unwrap();
    assert_eq!(resumed.pixels(), original.pixels());
    for input in [0, pad::START, pad::EAST, pad::SOUTH] {
        let pads = [input, 0, 0, 0];
        original.run_frame(pads);
        resumed.run_frame(pads);
        assert_eq!(resumed.fault(), None);
        assert_eq!(
            resumed.pixels()[0],
            if input == pad::START || input == pad::SOUTH {
                65535
            } else {
                0
            }
        );
        assert_eq!(resumed.pixels(), original.pixels());
        assert_eq!(resumed.audio(), original.audio());
        assert_eq!(resumed.save_state(), original.save_state());
    }
}

#[test]
fn mem2_executes_broadway_integer_and_paired_single_code() {
    let mut dol = program(
        0x9000_8000,
        &[
            0x7c7f_42a6, // mfpvr r3
            0x3c80_d001,
            0xc024_0000, // lfs f1,0(r4)
            0x1041_082a, // ps_add f2,f1,f1
            0xf044_0004, // psq_st f2,4(r4),0,0
            SPIN,
        ],
    );
    section(&mut dol, 7, 0x1001_0000, &[1.25f32.to_bits()]);
    word(&mut dol, 0xe0, 0xd000_8000); // uncached alias
    word(&mut dol, 0xd8, 0x9000_0000); // BSS enclosing both sections
    word(&mut dol, 0xdc, 64 << 20);
    let mut wii = Wii::new(&dol).unwrap();
    wii.run_frame([0; 4]);
    assert_eq!(wii.fault(), None);
    assert_eq!(wii.cpu.gpr[3], 0x0008_7200);
    assert_eq!(wii.cpu.time_base, 1_012_500);
    assert_eq!(wii.memory.read_u32(0x8000_00fc), Ok(729_000_000));
    assert_eq!(wii.memory.read_u32(0x8000_3118), Ok(64 << 20));
    assert_eq!(wii.memory.read_u64(0x9001_0004), Ok(0x4020_0000_4020_0000));
    assert_eq!(wii.memory.read_u32(0x93ff_fffc), Ok(0));
    assert_eq!(wii.memory.read_u32(0xcd00_0010), Ok(12_150_000 / 384));
}

#[test]
fn checked_dol_layout_rejects_overlaps_and_invalid_ranges() {
    let valid = diagnostic();
    for cut in [0, 15, 0xff, 0x103, valid.len() - 1] {
        assert!(Wii::new(&valid[..cut]).is_err());
    }
    for (offset, bad) in [
        (0, 0xff),
        (0, u32::MAX),
        (0x90, u32::MAX),
        (0x90, 7),
        (0x48, 0x817f_fffc),
        (0x48, 0x93ff_fffc),
        (0x48, 0xcc00_2000),
        (0x4c, 0xc000_4000),
        (0x64, 0x4000),
        (0xdc, u32::MAX),
        (0xe0, 0x9001_0000),
        (0xe0, 0x8000_4002),
    ] {
        let mut dol = valid.clone();
        word(&mut dol, offset, bad);
        assert!(Wii::new(&dol).is_err(), "offset {offset:#x}, value {bad:#x}");
    }
}

#[test]
fn sparse_pages_are_coherent_across_aliases_and_atomic_at_bank_edges() {
    let mut mem = Memory::default();
    mem.write_u64(0xc000_0ffd, 0x1122_3344_5566_7788).unwrap();
    assert_eq!(mem.read_u64(0xffd), Ok(0x1122_3344_5566_7788));
    assert_eq!(mem.read_u16(0x8000_0fff), Ok(0x3344));
    mem.write_u32(0x9000_0fff, 0x0102_0304).unwrap();
    assert_eq!(mem.read_u32(0xd000_0fff), Ok(0x0102_0304));
    assert_eq!(mem.read_u32(0x1000_0fff), Ok(0x0102_0304));
    for edge in [0x0180_0000, 0xd400_0000, 0xe000_4000] {
        mem.write_u16(edge - 2, 0x55aa).unwrap();
        assert!(mem.write_u32(edge - 2, 1).is_err());
        assert!(mem.read_u32(edge).is_err());
        assert_eq!(mem.read_u16(edge - 2), Ok(0x55aa));
    }
    assert!(mem.write_u64(0xcc00_2000, 0).is_err());
    assert!(mem.write_u16(0xcc00_2003, 1).is_err());
}

#[test]
fn damaged_or_wrong_image_resume_is_transactional() {
    let mut wii = Wii::new(&diagnostic()).unwrap();
    wii.run_frame([pad::START, 0, 0, 0]);
    wii.memory.write_bytes(0x9000_f000, &[0xaa; 4096]).unwrap();
    let good = wii.save_state();
    let mut broken = good.clone();
    broken[36] ^= 0x42;
    let mut forged = good.clone();
    let last = forged.len() - 4;
    forged[last - 2..last].copy_from_slice(&1u16.to_le_bytes()); // page order
    let crc = crc32fast::hash(&forged[..last]);
    forged[last..].copy_from_slice(&crc.to_le_bytes());
    let other = Wii::new(&program(0, &[SPIN])).unwrap().save_state();
    for bad in [&broken[..], &forged, &good[..15], &other] {
        assert!(wii.load_state(bad).is_err());
        assert_eq!(wii.save_state(), good);
    }
    wii.memory.write_u32(0x9000_f020, 0).unwrap();
    wii.memory.write_u32(0x8001_2000, 99).unwrap();
    wii.load_state(&good).unwrap();
    assert_eq!(wii.memory.read_u32(0x9000_f020), Ok(0xaaaa_aaaa));
    assert_eq!(wii.memory.read_u32(0x8001_2000), Ok(0));
    assert_eq!(wii.save_state(), good);
}

#[test]
fn si_routes_all_four_wired_controllers_and_acknowledges_irq() {
    let mut m = Memory::default();
    m.devices
        .si
        .input([pad::UP, pad::DOWN, pad::LEFT, pad::RIGHT | pad::R1 | pad::EAST]);
    m.write_u32(0xcd00_6430, 0xf0).unwrap();
    m.write_u32(0xcd00_6434, 1 << 27).unwrap();
    m.write_u32(0xcc00_3004, 8).unwrap();
    assert!(m.devices.interrupt());
    for (i, value) in [0x0088_80e0, 0x0084_8020, 0x0081_2080, 0x02a2_e080]
        .into_iter()
        .enumerate()
    {
        assert_eq!(m.read_u32(0x0d00_6404 + i as u32 * 12), Ok(value));
    }
    assert!(!m.devices.interrupt());
    m.write_u32(0xcd00_6480, 0x4003_0000).unwrap();
    m.write_u32(0xcd00_6434, 0x4003_0807).unwrap(); // direct transfer, channel 3
    assert_eq!(m.read_u32(0xcd00_6480), Ok(0x02a2_e080));
    assert_eq!(m.read_u32(0xcd00_6484), Ok(0x8080_00ff));
    assert!(m.devices.interrupt());
    m.write_u32(0xcd00_6434, 0x8000_0000).unwrap();
    assert!(!m.devices.interrupt());
}

#[test]
fn vi_weaves_two_mem1_fields_and_blanks_invalid_xfb() {
    let mut wii = Wii::new(&program(0x4000, &[SPIN])).unwrap();
    let m = &mut wii.memory;
    m.write_u32(0xcc00_2000, 0x0010_0001).unwrap();
    m.write_u16(0xcc00_2048, 0x0102).unwrap();
    m.write_u32(0xcc00_201c, 0x8000).unwrap();
    m.write_u32(0xcc00_2024, 0x8020).unwrap();
    m.write_u32(0x8000, 0x515a_51f0).unwrap(); // red
    m.write_u32(0x8020, 0xeb80_1080).unwrap();
    wii.run_frame([0; 4]);
    assert_eq!(wii.size(), (16, 2));
    assert_eq!(wii.pixels()[0], 0xf800);
    assert_eq!(wii.pixels()[16..18], [65535, 0]);
    wii.memory.write_u32(0xcc00_201c, 0x10ff_ffff).unwrap();
    wii.memory.write_u32(0xcc00_2024, 0).unwrap();
    wii.run_frame([0; 4]);
    assert!(wii.pixels().iter().all(|&p| p == 0));
}

#[test]
fn dma_32k_phase_and_interrupts_survive_resume() {
    let mut wii = Wii::new(&diagnostic()).unwrap();
    wii.memory.write_u32(0xcd00_6c0c, 480).unwrap();
    wii.memory.write_u32(0xcd00_6c00, 0x45).unwrap();
    wii.memory.write_u16(0xcc00_500a, 16).unwrap();
    wii.run_frame([0; 4]);
    assert_eq!(&wii.audio()[..8], [1, -1, 1, -1, 2, -2, 3, -3]);
    assert_eq!(wii.memory.read_u32(0xcd00_6c08), Ok(533));
    assert_eq!(wii.memory.read_u32(0xcc00_3000).unwrap() & 96, 96);
    wii.memory.write_u32(0xcd00_6c00, 0x4d).unwrap();
    wii.memory.write_u16(0xcc00_500a, 24).unwrap();
    assert_eq!(wii.memory.read_u32(0xcc00_3000).unwrap() & 96, 0);
    let state = wii.save_state();
    wii.run_frame([0; 4]);
    let samples = wii.audio().to_vec();
    wii.load_state(&state).unwrap();
    wii.run_frame([0; 4]);
    assert_eq!(wii.audio(), samples);
    assert_eq!(wii.memory.read_u32(0xcd00_6c08), Ok(1066));
}

#[test]
fn spin_loop_observes_decrementer_and_vi_interrupts() {
    let mut dol = program(0x4000, &[SPIN]);
    section(&mut dol, 1, 0x900, &[0x3863_0001, 0x4c00_0064]); // increment r3, rfi
    section(&mut dol, 2, 0x500, &[0x9085_2030, 0x38c6_0001, 0x4c00_0064]); // clear VI, count
    let mut wii = Wii::new(&dol).unwrap();
    wii.cpu.msr |= MSR_EE;
    wii.cpu.spr[SPR_DEC] = 100;
    wii.cpu.gpr[5] = 0xcc00_0000;
    wii.memory.write_u16(0xcc00_2002, 5).unwrap();
    wii.memory.write_u32(0xcc00_3004, 1 << 8).unwrap();
    wii.memory.write_u32(0xcc00_2030, 0x1010_0001).unwrap();
    wii.run_frame([0; 4]);
    assert_eq!(wii.fault(), None);
    assert_eq!((wii.cpu.gpr[3], wii.cpu.gpr[6]), (1, 1));
    assert_eq!(wii.cpu.pc, 0x4000);
}

#[test]
fn bad_instruction_or_unimplemented_device_stops_and_resume_restores_fault() {
    for words in [&[0u32, SPIN], &[0x3c60_cd00, 0x8083_0004]] {
        let mut wii = Wii::new(&program(0x4000, words)).unwrap();
        let initial = wii.save_state();
        wii.run_frame([0; 4]);
        let error = wii.fault().unwrap();
        assert!(error.contains("0x000040"));
        let failed = wii.save_state();
        wii.load_state(&initial).unwrap();
        assert_eq!(wii.fault(), None);
        wii.load_state(&failed).unwrap();
        wii.run_frame([0; 4]);
        assert_eq!(wii.fault(), Some(error));
        assert_eq!(wii.audio(), [0; 1600]);
    }
}

#[test]
fn interlaced_beam_counts_both_halves_and_latches_once() {
    let mut m = Memory::default();
    m.write_u16(0xcc00_2002, 1).unwrap();
    m.write_u32(0xcc00_2030, 0x1001_0001).unwrap(); // first line, early
    m.write_u32(0xcc00_2034, 0x1001_01ae).unwrap(); // first line, late
    m.devices.vi.line(0);
    assert_eq!(m.read_u16(0xcc00_2030), Ok(0x9001));
    assert_eq!(m.read_u16(0xcc00_2034), Ok(0x1001));
    m.devices.clocks = CLOCKS_PER_STEP * 190;
    let x = m.read_u16(0xcc00_202e).unwrap();
    assert!((200..220).contains(&x));
    m.write_u16(0xcc00_2030, 0x1001).unwrap();
    m.devices.clocks = u64::from(STEPS / LINES) * CLOCKS_PER_STEP;
    m.devices.vi.line(1);
    assert_eq!(m.read_u16(0xcc00_2030), Ok(0x1001));
    assert_eq!(m.read_u16(0xcc00_2034), Ok(0x9001));
    assert_eq!(m.read_u16(0xcc00_202c), Ok(1));
    assert!(m.read_u16(0xcc00_202e).unwrap() >= 430);
}
