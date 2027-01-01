fn vrot_word(destination: u8, source: u8, lanes: usize, immediate: u32) -> u32 {
    let size = lanes as u32 - 1;
    0xf3a0_0000
        | (immediate << 16)
        | (u32::from(source) << 8)
        | u32::from(destination)
        | ((size & 1) << 7)
        | ((size & 2) << 14)
}

fn vrot_run(
    angle: u32,
    immediate: u32,
    source_prefix: u32,
    target_prefix: u32,
    destination_prefix: u32,
) -> psp::vfpu::Vfpu {
    let mut v = psp::vfpu::Vfpu::default();
    v.write_vector(0, 4, [42.0f32, 43.0, 44.0, 45.0].map(f32::to_bits))
        .unwrap();
    v.write_scalar(4, angle).unwrap();
    v.write_control(0, source_prefix).unwrap();
    v.write_control(1, target_prefix).unwrap();
    v.write_control(2, destination_prefix).unwrap();
    v.execute(vrot_word(0, 4, 4, immediate)).unwrap();
    v
}

#[test]
fn vrot_all_widths_and_immediates_match_psp_hardware_overlap_fixture_with_sfu_tolerance() {
    // Reference output is factual hardware data from pspautotests revision
    // f573fe8c9122a8ff5db4f030d74557bed644b4e0, tests/cpu/vfpu/vrot.expected.
    // This checks 768 real PSP cases, including destructive cosine/source overlap.
    let marker = [0x7f80_0001, 0x3f80_0000, 0x4000_0000, 0x4040_0000];
    let (mut lanes, mut source, mut angle) = (0usize, 0u8, 0.0f32);
    let mut cases = 0;
    for line in include_str!("fixtures/vrot.expected").lines() {
        if line.starts_with("== vrot.") {
            let words: Vec<_> = line.split_whitespace().collect();
            lanes = match words[1] {
                "vrot.p" => 2,
                "vrot.t" => 3,
                "vrot.q" => 4,
                _ => panic!("unexpected vector size"),
            };
            let scalar = words[3].as_bytes();
            source = ((scalar[1] - b'0') << 2) | (scalar[2] - b'0') | ((scalar[3] - b'0') << 5);
            angle = words[5].parse().unwrap();
        } else if line.starts_with("imm ") {
            for item in line.split("imm ").skip(1) {
                let (imm, rest) = item.split_once(':').unwrap();
                let imm: u32 = imm.trim().parse().unwrap();
                let expected: Vec<u32> = rest
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .split(',')
                    .map(|hex| u32::from_str_radix(hex, 16).unwrap())
                    .collect();
                let mut v = psp::vfpu::Vfpu::default();
                v.write_vector(0, 4, marker).unwrap();
                v.write_scalar(source, angle.to_bits()).unwrap();
                v.execute(vrot_word(0, source, lanes, imm)).unwrap();
                let actual = v.read_vector(0, 4).unwrap();
                for lane in 0..4 {
                    let e = f32::from_bits(expected[lane]);
                    let a = f32::from_bits(actual[lane]);
                    if lane >= lanes || e == 0.0 || !e.is_finite() {
                        assert_eq!(
                            actual[lane], expected[lane],
                            "lanes{lanes} src{source} angle{angle} imm{imm} lane{lane}"
                        );
                    } else {
                        assert!(
                            (a - e).abs() < 2e-6,
                            "lanes{lanes} src{source} angle{angle} imm{imm} lane{lane}: {a} != {e}"
                        );
                    }
                }
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 768);
}

#[test]
fn real_ffii_vrot_word_decodes_quad_cosine_sine_then_two_zeroes() {
    let mut v = psp::vfpu::Vfpu::default();
    v.write_scalar(4, 1.0f32.to_bits()).unwrap();
    v.execute(0xf3a4_8480).unwrap();
    assert_eq!(
        v.read_vector(0, 4).unwrap(),
        [0x8000_0000, 0x3f80_0000, 0, 0]
    );
    assert_eq!(v.control[..3], [0xe4, 0xe4, 0]);
}

#[test]
fn vrot_s_prefix_changes_only_sine_and_ignores_its_negate_bit() {
    let angle = 0.3f32.to_bits();
    let plain = vrot_run(angle, 4, 0xe4, 0xe4, 0).read_vector(0, 4).unwrap();
    let constant = vrot_run(angle, 4, 0x10e5, 0xe4, 0)
        .read_vector(0, 4)
        .unwrap(); // S.x=1.
    assert_eq!(constant, [plain[0], 1.0f32.to_bits(), 0, 0]);
    assert_eq!(
        vrot_run(angle, 4, 0x100e4, 0xe4, 0)
            .read_vector(0, 4)
            .unwrap(),
        plain
    );
    assert_eq!(
        vrot_run(angle, 20, 0x100e4, 0xe4, 0)
            .read_vector(0, 4)
            .unwrap(),
        [plain[0], plain[1] ^ 0x8000_0000, 0, 0]
    );
    let negative = vrot_run((-0.3f32).to_bits(), 4, 0x1e4, 0xe4, 0)
        .read_vector(0, 4)
        .unwrap(); // S.x=abs(x).
    assert_eq!(negative, plain);
}

#[test]
fn vrot_destination_prefix_applies_to_sine_and_zeroes_but_never_cosine() {
    let angle = (-1.7f32).to_bits();
    let plain = vrot_run(angle, 4, 0xe4, 0xe4, 0).read_vector(0, 4).unwrap();
    assert!(f32::from_bits(plain[0]) < 0.0);
    assert!(f32::from_bits(plain[1]) < 0.0);
    assert_eq!(
        vrot_run(angle, 4, 0xe4, 0xe4, 0x55)
            .read_vector(0, 4)
            .unwrap(),
        [plain[0], 0, 0, 0]
    );
    assert_eq!(
        vrot_run(angle, 4, 0xe4, 0xe4, 0xf00)
            .read_vector(0, 4)
            .unwrap(),
        [
            plain[0],
            43.0f32.to_bits(),
            44.0f32.to_bits(),
            45.0f32.to_bits()
        ]
    );
    assert_eq!(
        vrot_run(angle, 4, 0xe4, 0xe4, 0x101)
            .read_vector(0, 4)
            .unwrap(),
        plain
    );
}

#[test]
fn vrot_equal_indices_broadcast_sine_then_overwrite_cosine_lane() {
    assert_eq!(
        vrot_run(1.0f32.to_bits(), 0, 0xe4, 0xe4, 0)
            .read_vector(0, 4)
            .unwrap(),
        [0x8000_0000, 0x3f80_0000, 0x3f80_0000, 0x3f80_0000]
    );
    assert_eq!(
        vrot_run(1.0f32.to_bits(), 31, 0xe4, 0xe4, 0)
            .read_vector(0, 4)
            .unwrap(),
        [0xbf80_0000, 0xbf80_0000, 0xbf80_0000, 0x8000_0000]
    );
    // Both selected lanes can be outside a pair; only the pair is written.
    let mut v = psp::vfpu::Vfpu::default();
    v.write_vector(0, 4, [42.0f32, 43.0, 44.0, 45.0].map(f32::to_bits))
        .unwrap();
    v.write_scalar(4, 1.0f32.to_bits()).unwrap();
    v.execute(vrot_word(0, 4, 2, 11)).unwrap();
    assert_eq!(
        v.read_vector(0, 4).unwrap(),
        [0, 0, 44.0f32.to_bits(), 45.0f32.to_bits()]
    );
}

#[test]
fn vrot_invalid_swizzles_and_t_prefix_follow_interpreter_crosscheck() {
    let plain = vrot_run(0.3f32.to_bits(), 4, 0xe4, 0xe4, 0)
        .read_vector(0, 4)
        .unwrap();
    let invalid = vrot_run(0.3f32.to_bits(), 20, 0xe5, 0xe4, 0)
        .read_vector(0, 4)
        .unwrap();
    assert_eq!(invalid, [plain[0], 0, 0, 0]);
    assert_eq!(
        vrot_run(0.3f32.to_bits(), 4, 0xe4, 0xf000, 0)
            .read_vector(0, 4)
            .unwrap(),
        plain
    );
    // PPSSPP's Int_Vrot has this unusual invalid-T interaction when S is active;
    // no direct PSP prefix fixture establishes the low-level wiring yet.
    let interacted = vrot_run(0.3f32.to_bits(), 4, 0x1e4, 0xe5, 0)
        .read_vector(0, 4)
        .unwrap();
    assert_eq!(interacted, [plain[0], 0, 0, 0]);
}

#[test]
fn vrot_special_values_use_existing_sfu_nan_and_zero_rules() {
    for (input, cosine, sine) in [
        (0, 0x3f80_0000, 0),
        (0x8000_0000, 0x3f80_0000, 0x8000_0000),
        (1, 0x3f80_0000, 0),
        (0x8000_0001, 0x3f80_0000, 0x8000_0000),
        (0x7f80_0000, 0x7f80_0001, 0x7f80_0001),
        (0xff80_0000, 0x7f80_0001, 0xff80_0001),
        (0xffc0_1234, 0x7f80_0001, 0xff80_0001),
    ] {
        assert_eq!(
            vrot_run(input, 4, 0xe4, 0xe4, 0).read_vector(0, 4).unwrap(),
            [cosine, sine, 0, 0]
        );
    }
}

#[test]
fn vrot_scalar_and_neighboring_unknown_encodings_leave_state_and_prefixes_unchanged() {
    let mut v = psp::vfpu::Vfpu::default();
    v.write_scalar(4, 1.0f32.to_bits()).unwrap();
    v.write_control(0, 0x10e5).unwrap();
    let before = v.clone();
    for word in [vrot_word(0, 4, 1, 4), 0xf3c4_8480, 0xf3e4_8480] {
        assert_eq!(
            v.execute(word),
            Err(psp::vfpu::VfpuError::Unsupported { instruction: word })
        );
        assert_eq!(v, before);
    }
}
