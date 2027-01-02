use super::*;
use loader::ENTRY;
use memory::{HEAP, LINEAR, STACK, TLS};
use retro::pad;

fn put(image: &mut [u8], at: usize, word: u32) {
    image[at..at + 4].copy_from_slice(&word.to_le_bytes());
}

fn image(code: &[u32]) -> Vec<u8> {
    let mut image = vec![0; 56];
    image[..8].copy_from_slice(b"3DSX\x20\0\x08\0");
    put(&mut image, 16, code.len() as u32 * 4);
    for op in code {
        image.extend_from_slice(&op.to_le_bytes());
    }
    image
}

fn machine(code: &[u32]) -> ThreeDs {
    ThreeDs::new(&image(code)).unwrap()
}

#[test]
fn segmented_loader_relocates_before_first_instruction_and_keeps_bss_sparse() {
    // A three-word text, two read-only words and initialized data plus BSS.
    let mut file = image(&[0xef00_0003, 0x1000, 0x2004]);
    put(&mut file, 20, 8);
    put(&mut file, 24, 0x300_0004);
    put(&mut file, 28, 0x300_0000);
    put(&mut file, 32, 1);
    put(&mut file, 44, 1);
    for w in [
        0x1000_0004u32,
        0x2000,
        0x1234_5678,
        0x0002_0001,
        0x0002_0000,
    ] {
        file.extend_from_slice(&w.to_le_bytes());
    }
    let mut m = ThreeDs::new(&file).unwrap();
    assert_eq!(m.mem.word(ENTRY + 4), ENTRY + 0x1000);
    assert_eq!(m.mem.word(ENTRY + 8), ENTRY + 0x2004);
    assert_eq!(m.mem.word(ENTRY + 0x1000), 0x7fff_f004);
    assert_eq!(m.mem.word(ENTRY + 0x1004), 0xffc);
    assert_eq!(m.mem.word(ENTRY + 0x2000), 0x1234_5678);
    let far = ENTRY + 0x300_2000;
    assert_eq!(m.mem.word(far), 0);
    m.mem.write32(far, 42);
    let state = m.save_state();
    assert!(state.len() < 16 * 1024);
    m.mem.write32(far, 1);
    m.mem.write32(ENTRY + 0x2000, 0);
    m.load_state(&state).unwrap();
    assert_eq!(m.mem.word(far), 42);
    assert_eq!(m.mem.word(ENTRY + 0x2000), 0x1234_5678);
    assert_eq!(m.save_state(), state);
}

#[test]
fn truncated_bad_and_out_of_bounds_images_are_rejected() {
    let mut file = image(&[0xef00_0003, 4]);
    put(&mut file, 32, 1);
    file.extend_from_slice(&0x10001u32.to_le_bytes());
    assert!(ThreeDs::new(&file).is_ok());
    for end in 0..file.len() {
        assert!(ThreeDs::new(&file[..end]).is_err());
    }
    for (offset, invalid) in [
        (0, 0),
        (4, 1),
        (8, 1),
        (16, u32::MAX),
        (20, 0x4000000),
        (24, u32::MAX),
        (28, 1),
        (32, u32::MAX),
        (64, 0x20001),
    ] {
        let mut bad = file.clone();
        put(&mut bad, offset, invalid);
        assert!(ThreeDs::new(&bad).is_err(), "offset {offset}");
    }
}

#[test]
fn arm11_exclusive_store_and_tls_access() {
    let mut m = machine(&[
        0xe24d_1004, // SUB r1,sp,#4
        0xe3a0_2080, // MOV r2,#128
        0xe581_2000, // STR r2,[r1]
        0xe191_3f9f, // LDREX r3,[r1]
        0xe283_3001, // ADD r3,#1
        0xe181_4f93, // STREX r4,r3,[r1]
        0xe181_5f92, // STREX r5,r2,[r1] fails after clearing the monitor
        0xe6af_6073, // SXTB r6,r3
        0xe6bf_7f33, // REV r7,r3
        0xee1d_8f70, // TLS
        0xef00_0003,
    ]);
    m.run_frame([0; 4]);
    assert_eq!(m.fault(), None);
    assert!(m.kernel.exited);
    assert_eq!(m.mem.word(STACK - 4), 129);
    assert_eq!(
        &m.cpu.core.r[4..9],
        &[0, 1, (-127i32) as u32, 0x8100_0000, TLS]
    );
}

#[test]
fn switches_to_thumb_and_sleeps_for_two_slices() {
    let mut m = machine(&[
        0xe59f_0010, // LDR r0,=30_000_000 ns
        0xe3a0_1000,
        0xe28f_2001, // ADD r2,pc,#1
        0xe12f_ff12, // BX r2
        0x2380_df0a, // SVC #10, MOVS r3,#128
        0xdf03_b25c, // SXTB r4,r3, SVC #3
        30_000_000,
    ]);
    for _ in 0..2 {
        m.run_frame([0; 4]);
        assert_eq!(m.cpu.core.r[4], 0);
    }
    m.run_frame([0; 4]);
    assert_eq!(m.fault(), None);
    assert_eq!(m.cpu.core.r[4], 0xffff_ff80);
    assert!(m.kernel.exited);
}

// Emit a tiny ARM program using the real TLS and IPC ABI. An inline literal
// after each unconditional branch avoids needing a linker for the test.
struct Guest(Vec<u32>);

impl Guest {
    fn load(&mut self, reg: u32, v: u32) {
        self.0.extend([0xe59f_0000 | reg << 12, 0xea00_0000, v]);
    }

    fn set(&mut self, reg: u32, off: u32, v: u32) {
        self.load(0, v);
        self.0.push(0xe580_0000 | reg << 16 | off);
    }

    fn ipc(&mut self, reg: u32, cmd: &[u32]) {
        for (i, &word) in cmd.iter().enumerate() {
            self.set(10, 4 * i as u32, word);
        }
        self.0.extend([0xe1a0_0000 | reg, 0xef00_0032]);
    }

    fn service(&mut self, name: &[u8; 8], reg: u32) {
        let lo = u32::from_le_bytes(name[..4].try_into().unwrap());
        let hi = u32::from_le_bytes(name[4..].try_into().unwrap());
        self.ipc(11, &[0x50100, lo, hi, 8, 0]);
        self.0.push(0xe59a_000c | reg << 12);
    }

    fn map(&mut self, off: u32, base: u32) {
        self.0.push(0xe59a_0000 | off);
        self.load(1, base);
        self.load(2, 3);
        self.load(3, 0x1000_0000);
        self.0.push(0xef00_001f);
    }
}

const HID: u32 = 0x1000_0000;

fn diagnostic() -> Vec<u8> {
    let mut g = Guest(vec![0xee1d_af70, 0xe28a_a080]); // TLS+0x80
    g.set(10, 64, u32::from_le_bytes(*b"srv:"));
    g.0.extend([0xe28a_1040, 0xef00_002d, 0xe1a0_b001]);
    g.ipc(11, &[0x10002, 0x20, 0]);
    g.service(b"hid:USER", 5);
    g.service(b"gsp::Gpu", 6);
    g.service(b"csnd:SND", 7);
    g.ipc(5, &[0xa0000]);
    g.map(12, HID);
    g.ipc(6, &[0x160042, 0, 0, 0xffff_8001]);
    g.ipc(6, &[0x50200, 0, 0, LINEAR, 0, 480, 2, 0, 0]);
    g.ipc(6, &[0x50200, 1, 0, LINEAR + 0x30000, 0, 480, 2, 0, 0]);
    g.ipc(7, &[0x10140, 0x3000, 0x2000, 0x2008, 0x2188, 0x2198]);
    g.map(16, HID + 0x1000);
    g.ipc(7, &[0x50000]);
    g.load(8, HID + 0x1000);
    g.set(8, 0, 0x000f_ffff);
    g.set(8, 8, 19043 << 16 | 0x4008);
    g.set(8, 12, 0x1000_2000);
    g.set(8, 20, 3);
    g.ipc(7, &[0x30040, 0]);
    g.load(8, HID);
    g.load(9, LINEAR + 478);
    g.load(12, LINEAR + 0x30000 + 478);
    let poll = g.0.len();
    g.0.extend([
        0xe598_001c, // current pad state
        0xe1c9_00b0, // draw on first column of top LCD
        0xe598_00b8, // current touch index
        0xe088_0180, // add index * 8
        0xe590_00c8, // touch x,y
        0xe1cc_00b0, // top left of bottom LCD
        0xe3a0_0000,
        0xe3a0_1000,
        0xef00_000a,
    ]);
    g.0.push(0xea00_0000 | ((poll as u32).wrapping_sub(g.0.len() as u32 + 2) & 0xffffff));
    image(&g.0)
}

#[test]
fn real_arm_ipc_diagnostic_reports_keys_touch_and_stereo() {
    let mut m = ThreeDs::new(&diagnostic()).unwrap();
    m.stylus(Some((319, 239)));
    m.run_frame([pad::SOUTH | pad::START, 0, 0, 0]);
    assert_eq!(m.fault(), None);
    assert_eq!(m.size(), (400, 480));
    assert_eq!(m.pixels()[0], 10);
    assert_eq!(m.pixels()[96039], 0);
    assert_eq!(m.pixels()[96040], 319);
    assert_eq!(m.mem.word(HID + 0xc8), 319 | 239 << 16);
    assert_eq!(m.mem.word(HID + 0x2c), 10);
    assert_eq!(m.audio().len(), 1600);
    assert_eq!(m.audio()[0..2], [8191, 4095]);
    assert!(m.audio().contains(&-8192));
    m.stylus(Some((320, 240))); // off-screen is a release
    m.run_frame([pad::NORTH, 0, 0, 0]);
    assert_eq!(m.pixels()[0], 1024);
    assert_eq!(m.pixels()[96040], 0);
    assert_eq!(m.mem.word(HID + 0x40), 10);
    m.stylus(Some((127, 125)));
    m.run_frame([0; 4]);
    m.stylus(None);
    m.run_frame([pad::L2 | pad::R2 | pad::RIGHT | pad::UP, 0, 0, 0]);
    assert_eq!(m.pixels()[0], 0);
    assert_eq!(m.mem.word(HID + 0xc8 + 3 * 8), 131 | 121 << 16);
    assert_eq!(m.pixels()[96040], 131);
}

#[test]
fn quick_resume_matches_memory_lcd_audio_and_next_input_reports() {
    let file = diagnostic();
    let mut m = ThreeDs::new(&file).unwrap();
    m.stylus(Some((123, 88)));
    m.run_frame([pad::WEST, 0, 0, 0]);
    let saved = m.save_state();
    let mut resumed = ThreeDs::new(&file).unwrap();
    resumed.load_state(&saved).unwrap();
    for pad in [0, pad::SOUTH, pad::L2 | pad::R2 | pad::LEFT, pad::START] {
        assert_eq!(m.audio(), resumed.audio());
        assert_eq!(m.pixels(), resumed.pixels());
        for host in [&mut m, &mut resumed] {
            host.stylus(None);
            host.run_frame([pad, 0, 0, 0]);
        }
        assert_eq!(m.save_state(), resumed.save_state());
    }
    let before = m.save_state();
    let mut broken = saved.clone();
    broken[808] ^= 1;
    let mut extra = saved[..saved.len() - 4].to_vec();
    extra.push(42);
    crc32fast::hash(&extra).save(&mut extra);
    for bad in [
        &broken[..],
        &extra,
        &saved[..18],
        &machine(&[0xef00_0003]).save_state(),
    ] {
        assert!(m.load_state(bad).is_err());
        assert_eq!(m.save_state(), before);
    }
}

#[test]
fn shared_gsp_flip_rotates_bgr_and_acknowledges_at_vblank() {
    let mut m = machine(&[0xef00_0003]);
    m.kernel.gsp.shared = HEAP;
    m.mem.write32(HEAP + 0x200, 0x101);
    m.mem
        .write_words(HEAP + 0x220, &[1, LINEAR, 0, 720, 1, 0, 0]);
    m.mem.write(LINEAR, &[0, 0, 255]);
    m.mem.write(LINEAR + 720 + 717, &[255, 0, 0]);
    m.run_frame([0; 4]);
    assert_eq!(m.pixels()[400 * 239], 0xf800);
    assert_eq!(m.pixels()[1], 0x001f);
    assert_eq!(m.mem.word(HEAP + 0x200), 1);
    assert_eq!(m.mem.read::<2>(HEAP + 12), [2, 3]);
}

#[test]
fn dma_crosses_page_boundary_and_bounds_malformed_lists() {
    let mut m = machine(&[0xef00_0003]);
    m.kernel.gsp.shared = HEAP;
    let q = HEAP + 0x800;
    m.mem.write32(q, 0x100);
    m.mem
        .write_words(q + 32, &[0, LINEAR + 4094, LINEAR + 8191, 4]);
    m.mem.write32(LINEAR + 4094, 0x7856_3412);
    let mut budget = 8;
    m.kernel.gsp.trigger(&mut m.mem, &mut budget).unwrap();
    assert_eq!(m.mem.word(LINEAR + 8191), 0x7856_3412);
    assert_eq!(m.mem.word(q), 1);
    assert_eq!(budget, 4);
    m.mem.write32(q, 0x100);
    m.mem.write32(q + 44, u32::MAX);
    assert!(m.kernel.gsp.trigger(&mut m.mem, &mut budget).is_err());
    m.kernel.csnd.shared = HEAP;
    m.kernel.csnd.size = 4096;
    m.mem.write32(HEAP, 0); // self-referencing list
    assert!(m.kernel.csnd.execute(&mut m.mem, 0).is_err());
}

#[test]
fn unsupported_calls_invalid_writes_and_spinning_code_have_bounded_frames() {
    let mut m = machine(&[0xef00_007e]);
    m.run_frame([0; 4]);
    assert!(m.fault().unwrap().contains("SVC"));
    let mut m = machine(&[0xe580_0000]);
    m.run_frame([0; 4]);
    assert!(m.fault().unwrap().contains("write"));
    let mut m = machine(&[0xe280_0001, 0xeaff_fffd]);
    m.run_frame([0; 4]);
    assert!(m.cpu.core.r[0] > 0);
    assert_eq!(m.fault(), None);
}

#[test]
fn scalar_vfp_aliases_stack_conversions_and_comparison_flags() {
    // Loads are PC-relative. The two stack operations move 5.5 from D4
    // through RAM to D5. D3 holds 30.25 before conversion to signed int.
    let mut m = machine(&[
        0xed9f_0a0c, // VLDR S0,[pc,#48]
        0xeddf_0a0c, // VLDR S1,[pc,#48]
        0xee30_1a20, // VADD.F32 S2,S0,S1
        0xeeb7_4ac1, // VCVT.F64.F32 D4,S2
        0xed2d_4b02, // VPUSH {D4}
        0xecbd_5b02, // VPOP {D5}
        0xee25_3b05, // VMUL.F64 D3,D5,D5
        0xeeb1_2bc3, // VSQRT.F64 D2,D3
        0xeeb4_2b44, // VCMP.F64 D2,D4
        0xeef1_fa10, // VMRS APSR_nzcv,FPSCR
        0xeefd_3bc3, // VCVT.S32.F64 S7,D3
        0xee13_2a90, // VMOV R2,S7
        0x03a0_3001, // MOVEQ R3,#1
        0xef00_0003,
        3.25f32.to_bits(),
        2.25f32.to_bits(),
    ]);
    m.run_frame([0; 4]);
    assert_eq!(m.fault(), None);
    assert_eq!(m.cpu.core.r[13], STACK);
    assert_eq!(m.mem.read::<8>(STACK - 8), 5.5f64.to_le_bytes());
    assert_eq!(&m.cpu.core.r[2..4], &[30, 1]);
}

#[test]
fn csnd_uses_physical_linear_pcm_and_stops_a_one_shot() {
    let mut m = machine(&[0xef00_0003]);
    m.kernel.csnd.shared = HEAP;
    m.kernel.csnd.size = 4096;
    m.mem.write(LINEAR, &[0x01, 0x04, 0xfe, 0xff]);
    m.mem.write_words(
        HEAP,
        &[
            0x000e_ffff,
            0,
            (1396 << 16) | 0x5808,
            0x4000_8000,
            0,
            0x2000_0000,
            0,
            4,
        ],
    );
    m.kernel.csnd.execute(&mut m.mem, 0).unwrap();
    assert_eq!(m.mem.byte(HEAP + 4), 1);
    m.run_frame([0; 4]);
    assert_eq!(m.audio()[..4], [1025, 512, -2, -1]);
    assert!(m.audio()[4..].iter().all(|&sample| sample == 0));
}

#[test]
fn event_wait_resumes_at_vblank_after_restore() {
    let mut m = machine(&[
        0xe3a0_0009, // HID event for the first report
        0xe3e0_2000,
        0xe3e0_3000,
        0xef00_0024,
        0xe3a0_0009, // already consumed, so this one must block
        0xef00_0024,
        0xe3a0_4001,
        0xef00_0003,
    ]);
    m.run_frame([0; 4]);
    assert_eq!(m.cpu.core.r[4], 0);
    let s = m.save_state();
    m.run_frame([0; 4]);
    assert_eq!(m.cpu.core.r[4], 1);
    let done = m.save_state();
    m.load_state(&s).unwrap();
    m.run_frame([0; 4]);
    assert_eq!(m.save_state(), done);
}

#[test]
fn gx_fill_repeats_24_and_32_bit_pixels_across_pages() {
    let mut m = machine(&[0xef00_0003]);
    m.kernel.gsp.shared = HEAP;
    let q = HEAP + 0x800;
    m.mem.write32(q, 0x100);
    m.mem.write_words(
        q + 32,
        &[
            2,
            LINEAR,
            0x0033_2211,
            LINEAR + 4098,
            LINEAR + 8192,
            0xaabb_ccdd,
            LINEAR + 8204,
            0x0201_0101,
        ],
    );
    let mut budget = 4110;
    m.kernel.gsp.trigger(&mut m.mem, &mut budget).unwrap();
    assert_eq!(budget, 0);
    assert_eq!(m.mem.read::<6>(LINEAR + 4092), [17, 34, 51, 17, 34, 51]);
    assert_eq!(m.mem.word(LINEAR + 8200), 0xaabb_ccdd);
    assert_eq!(m.mem.word(LINEAR + 8204), 0);
    assert_eq!(m.mem.byte(HEAP + 1), 1);
    assert_eq!(m.mem.byte(HEAP + 12), 0);
}

#[test]
fn wide_exclusive_stores_require_matching_width_and_saturation_sets_q() {
    let mut m = machine(&[
        0xe24d_0008, // SUB r0,sp,#8
        0xe1b0_2f9f, // LDREXD r2,r3,[r0]
        0xe3a0_2c01, // MOV r2,#256
        0xe3a0_3005, // MOV r3,#5
        0xe1a0_4f92, // STREXD r4,r2,r3,[r0]
        0xe1f0_2f9f, // LDREXH r2,[r0]
        0xe1c0_5f92, // STREXB r5,r2,[r0]
        0xe6e8_6012, // USAT r6,#8,r2
        0xe682_7813, // PKHBT r7,r2,r3,LSL #16
        0xef00_0003,
    ]);
    m.run_frame([0; 4]);
    assert_eq!(m.fault(), None);
    assert_eq!(m.mem.word(STACK - 4), 5);
    assert_eq!(&m.cpu.core.r[4..8], &[0, 1, 255, 0x0005_0100]);
    assert!(m.cpu.core.flag(nds::cpu::Q));
}

#[test]
fn checksummed_but_invalid_device_addresses_do_not_replace_live_state() {
    let mut m = machine(&[0xef00_0003]);
    let saved = m.save_state();
    let mut invalid = machine(&[0xef00_0003]);
    invalid.kernel.gsp.shared = u32::MAX;
    assert!(m.load_state(&invalid.save_state()).is_err());
    invalid.kernel.gsp.shared = 0;
    invalid.kernel.hid.cursor = (500, 0);
    assert!(m.load_state(&invalid.save_state()).is_err());
    assert_eq!(m.save_state(), saved);
}
