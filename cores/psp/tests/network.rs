use psp::kernel::{Kernel, KernelError};
use psp::{Cpu, Import, Memory};
#[path = "common/module_image.rs"]
mod module_image;

const ENTRY: u32 = 0x0880_4000;
const INPUT: u32 = 0x0880_8001;
const OUTPUT: u32 = 0x0880_8103;
const DEFAULT_MAC: [u8; 6] = [0x02, 0x53, 0x4f, 0x4c, 0, 1];

fn setup() -> (Kernel, Cpu, Memory) {
    let mut c = Cpu::new(ENTRY);
    let mut m = Memory::new();
    let k = Kernel::boot(&mut c, &mut m, &[], 0).unwrap();
    (k, c, m)
}
fn call(
    k: &mut Kernel,
    c: &mut Cpu,
    m: &mut Memory,
    library: &str,
    nid: u32,
    args: &[u32],
) -> Result<u32, KernelError> {
    c.r[4..12].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: library.into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import));
    k.invoke(&import, c, m)?;
    Ok(c.r[2])
}

#[test]
fn sdk_nids_are_mapped_and_the_library_initializes_without_a_live_link() {
    for (library, nid, supported) in [
        ("sceNet", 0xd279_61c9, true),
        ("sceNet", 0x8936_0950, true),
        ("sceWlanDrv", 0x0c62_2081, true),
        ("sceNet", 0x39af_39a6, true),
        ("sceNet", 0x2819_28a9, true),
        ("sceNet", 0x0bf0_a3ae, true),
        ("sceNet", 0x0c62_2081, false),
        ("sceWlanDrv", 0xd279_61c9, false),
        // Physical switch/power inputs do not advertise an initialized stack
        // or live link. Their independent host state is covered in peripherals.
        ("sceWlanDrv", 0xd776_3699, true),
        ("sceWlanDrv", 0x9344_0b11, true),
    ] {
        assert_eq!(
            Kernel::supports(&Import {
                library: library.into(),
                nid,
                stub: ENTRY
            }),
            supported
        );
    }
}

#[test]
fn wlan_getter_validates_eight_bytes_writes_six_and_accepts_byte_aligned_output() {
    let (mut k, mut c, mut m) = setup();
    for out in [OUTPUT, 0x09ff_fff8] {
        m.fill(out, 8, 0xa5).unwrap();
        assert_eq!(
            call(&mut k, &mut c, &mut m, "sceWlanDrv", 0x0c62_2081, &[out]).unwrap(),
            0
        );
        assert_eq!(
            m.read_copy(out, 8).unwrap(),
            [2, 0x53, 0x4f, 0x4c, 0, 1, 0xa5, 0xa5]
        );
    }
    assert_eq!(k.network_mac(), DEFAULT_MAC);
    assert_eq!(k.network_mac()[0] & 3, 2);
}

#[test]
fn synthetic_mac_configuration_is_persistent_per_machine_and_rejects_global_or_group_addresses() {
    let (mut k, mut c, mut m) = setup();
    let chosen = [0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54];
    k.set_network_mac(chosen).unwrap();
    for _ in 0..2 {
        call(&mut k, &mut c, &mut m, "sceWlanDrv", 0x0c62_2081, &[OUTPUT]).unwrap();
        assert_eq!(m.read_copy(OUTPUT, 6).unwrap(), chosen);
    }
    for rejected in [
        [0; 6],
        [0xff; 6],
        [3, 1, 2, 3, 4, 5],
        [0, 0x1a, 0x2b, 3, 4, 5],
    ] {
        assert!(k.set_network_mac(rejected).is_err());
        assert_eq!(k.network_mac(), chosen);
    }
    let (fresh, _, _) = setup();
    assert_eq!(fresh.network_mac(), DEFAULT_MAC);
}

#[test]
fn psp_host_setter_configures_only_the_synthetic_identity() {
    let bytes = module_image::image(ENTRY, false, "net-identity", None, 0xd632_acdb);
    let mut machine = psp::Psp::boot_elf(&bytes).unwrap();
    let chosen = [6, 5, 4, 3, 2, 1];
    machine.set_network_mac(chosen).unwrap();
    assert_eq!(machine.kernel().unwrap().network_mac(), chosen);
    assert!(machine.set_network_mac([1; 6]).is_err());
    assert_eq!(machine.kernel().unwrap().network_mac(), chosen);
    assert!(psp::Psp::new(ENTRY).set_network_mac(chosen).is_err());
}

#[test]
fn ntostr_matches_psp_lowercase_format_length_and_exact_write_extent() {
    // Measured ether.expected: both6/7-byte inputs produce lowercase text and
    // incidental v0=17; the seventh source byte is not part of a MAC.
    let (mut k, mut c, mut m) = setup();
    for (input, expected) in [
        (
            [0xab, 0xcd, 0x12, 0x34, 0x65, 0x43, 0x99],
            b"ab:cd:12:34:65:43\0",
        ),
        ([0; 7], b"00:00:00:00:00:00\0"),
    ] {
        m.load(INPUT, &input).unwrap();
        m.fill(OUTPUT - 1, 21, 0xa5).unwrap();
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "sceNet",
                0x8936_0950,
                &[INPUT, OUTPUT]
            )
            .unwrap(),
            17
        );
        assert_eq!(m.read_copy(OUTPUT, 18).unwrap(), expected);
        assert_eq!(m.read_u8(OUTPUT - 1).unwrap(), 0xa5);
        assert_eq!(m.read_copy(OUTPUT + 18, 2).unwrap(), [0xa5; 2]);
    }
}

#[test]
fn strton_matches_psp_case_trailing_text_and_single_separator_hardware_vectors() {
    // ether.expected and inet/offline.expected establish these permissive
    // valid-pair formats. D27961C9 is Strton, not Ntostr.
    let (mut k, mut c, mut m) = setup();
    for text in [
        "AB:CD:12:34:65:43",
        "ab:cd:12:34:65:43",
        "AB:CD:12:34:65:43:99",
        "AB CD 12 34 65 43",
        "ABZCDZ12Z34Z65Z43",
        "AB-CD-12-34-65-43",
    ] {
        m.fill(INPUT, 32, 0).unwrap();
        m.load(INPUT, text.as_bytes()).unwrap();
        m.fill(OUTPUT - 1, 8, 0xa5).unwrap();
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "sceNet",
                0xd279_61c9,
                &[INPUT, OUTPUT]
            )
            .unwrap(),
            0x43
        );
        assert_eq!(
            m.read_copy(OUTPUT, 6).unwrap(),
            [0xab, 0xcd, 0x12, 0x34, 0x65, 0x43]
        );
        assert_eq!(m.read_u8(OUTPUT - 1).unwrap(), 0xa5);
        assert_eq!(m.read_u8(OUTPUT + 6).unwrap(), 0xa5);
    }
}

#[test]
fn null_void_cases_follow_explicit_no_write_and_unspecified_return_policy() {
    let (mut k, mut c, mut m) = setup();
    m.fill(INPUT, 32, 0xa5).unwrap();
    m.fill(OUTPUT, 32, 0xa5).unwrap();
    let generation = m.write_generation();
    for args in [[0, OUTPUT], [INPUT, 0], [0, 0]] {
        c.r[2] = 0x1234_5678;
        assert_eq!(
            call(&mut k, &mut c, &mut m, "sceNet", 0x8936_0950, &args).unwrap(),
            0x1234_5678
        );
    }
    assert_eq!(
        call(&mut k, &mut c, &mut m, "sceNet", 0xd279_61c9, &[0, OUTPUT]).unwrap(),
        0
    );
    c.r[2] = 0x8765_4321;
    assert_eq!(
        call(&mut k, &mut c, &mut m, "sceNet", 0xd279_61c9, &[0, 0]).unwrap(),
        0x8765_4321
    );
    assert_eq!(m.write_generation(), generation);
    assert_eq!(m.read_copy(OUTPUT, 32).unwrap(), [0xa5; 32]);
}

#[test]
fn nonnull_bad_ranges_raise_core_memory_errors_before_partial_output_writes() {
    let (mut k, mut c, mut m) = setup();
    m.load(INPUT, b"01:23:45:67:89:ab\0").unwrap();
    for (library, nid, args) in [
        ("sceWlanDrv", 0x0c62_2081, vec![0]),
        ("sceWlanDrv", 0x0c62_2081, vec![0x09ff_fff9]),
        ("sceNet", 0x8936_0950, vec![0x09ff_fffb, OUTPUT]),
        ("sceNet", 0x8936_0950, vec![INPUT, 0x09ff_ffef]),
        ("sceNet", 0xd279_61c9, vec![0x09ff_ffef, OUTPUT]),
        ("sceNet", 0xd279_61c9, vec![INPUT, 0x09ff_fffb]),
        ("sceNet", 0xd279_61c9, vec![INPUT, 0]),
    ] {
        m.fill(OUTPUT, 32, 0xa5).unwrap();
        let generation = m.write_generation();
        assert!(matches!(
            call(&mut k, &mut c, &mut m, library, nid, &args),
            Err(KernelError::Memory(_))
        ));
        assert_eq!(m.write_generation(), generation);
        assert_eq!(m.read_copy(OUTPUT, 32).unwrap(), [0xa5; 32]);
    }
}

#[test]
fn malformed_short_and_overlapping_inputs_fail_explicitly_without_partial_writes() {
    let (mut k, mut c, mut m) = setup();
    for text in [
        "",
        "01:23",
        "zz:zz:zz:zz:zz:zz",
        "1:2:3:4:5:6",
        "ABZZCDZZ12ZZ34ZZ65ZZ43",
    ] {
        m.fill(INPUT, 32, 0).unwrap();
        m.load(INPUT, text.as_bytes()).unwrap();
        m.fill(OUTPUT, 8, 0xa5).unwrap();
        let generation = m.write_generation();
        assert!(matches!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "sceNet",
                0xd279_61c9,
                &[INPUT, OUTPUT]
            ),
            Err(KernelError::State(_))
        ));
        assert_eq!(m.write_generation(), generation);
        assert_eq!(m.read_copy(OUTPUT, 8).unwrap(), [0xa5; 8]);
    }
    for nid in [0x8936_0950, 0xd279_61c9] {
        m.load(INPUT, b"01:23:45:67:89:ab\0").unwrap();
        let generation = m.write_generation();
        assert!(matches!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "sceNet",
                nid,
                &[INPUT, INPUT | 0x4000_0000]
            ),
            Err(KernelError::State(_))
        ));
        assert_eq!(m.write_generation(), generation);
    }
}

#[test]
fn helpers_read_and_write_through_noncontiguous_translated_vram_views() {
    let (mut k, mut c, mut m) = setup();
    m.set_edram_translation_width(1024).unwrap();
    let guest = 0x0420_003c;
    m.load(guest, b"01:23:45:67:89:ab\0").unwrap();
    assert!(m.read(guest, 18).is_err());
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "sceNet",
            0xd279_61c9,
            &[guest, OUTPUT]
        )
        .unwrap(),
        0xab
    );
    assert_eq!(
        m.read_copy(OUTPUT, 6).unwrap(),
        [1, 0x23, 0x45, 0x67, 0x89, 0xab]
    );
    m.load(INPUT, &[1, 0x23, 0x45, 0x67, 0x89, 0xab]).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "sceNet",
            0x8936_0950,
            &[INPUT, guest]
        )
        .unwrap(),
        17
    );
    assert_eq!(m.read_copy(guest, 18).unwrap(), b"01:23:45:67:89:ab\0");
    m.fill(guest, 8, 0xa5).unwrap();
    call(&mut k, &mut c, &mut m, "sceWlanDrv", 0x0c62_2081, &[guest]).unwrap();
    assert_eq!(
        m.read_copy(guest, 8).unwrap(),
        [2, 0x53, 0x4f, 0x4c, 0, 1, 0xa5, 0xa5]
    );
}

#[test]
fn net_init_keeps_an_offline_pool_whose_statistics_the_game_reads_until_term() {
    let (mut k, mut c, mut m) = setup();
    const STAT: u32 = 0x0880_9000;
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNet", 0x39af_39a6, &[0, 0x20, 0x1000, 0x20, 0x1000]).unwrap(), 0x8002_00d2);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNet", 0x39af_39a6, &[0x2_0000, 0x78, 0x1000, 0x20, 0x1000]).unwrap(), 0x8002_0193);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNet", 0x39af_39a6, &[0x2_0000, 0x20, 0x1000, 0x20, 0x1000]).unwrap(), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNet", 0xcc39_3e48, &[STAT]).unwrap(), 0);
    // pspautotests net/inet offline: a 0x20000 pool reports 0x1ffe0.
    assert_eq!(m.read_copy(STAT, 12).unwrap(), [[0xe0, 0xff, 1, 0], [0x50, 0x40, 0, 0], [0xe0, 0xff, 1, 0]].concat());
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNet", 0xcc39_3e48, &[0]).unwrap(), 0x8041_0103);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNet", 0x0bf0_a3ae, &[OUTPUT]).unwrap(), 0);
    assert_eq!(m.read_copy(OUTPUT, 6).unwrap(), DEFAULT_MAC);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNet", 0x2819_28a9, &[]).unwrap(), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNet", 0xcc39_3e48, &[STAT]).unwrap(), 0);
    assert_eq!(m.read_copy(STAT, 12).unwrap(), [0; 12]);
}

#[test]
fn ad_hoc_play_initializes_once_and_stays_disconnected() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0x75ec_d386, &[OUTPUT & !3]).unwrap(), 0x8041_0b08);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhoc", 0xe1d6_21d7, &[]).unwrap(), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhoc", 0xe1d6_21d7, &[]).unwrap(), 0x8041_0713);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0xe26f_226e, &[0x800, 0x30, 0]).unwrap(), 0x8041_0b13);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0xe26f_226e, &[0x2000, 0x7f, 0]).unwrap(), 0x8002_0193);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0xe26f_226e, &[0x2000, 0x30, 0]).unwrap(), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0xe26f_226e, &[0x2000, 0x30, 0]).unwrap(), 0x8041_0b07);
    m.write_u32(OUTPUT & !3, 7).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0x75ec_d386, &[OUTPUT & !3]).unwrap(), 0);
    assert_eq!(m.read_u32(OUTPUT & !3).unwrap(), 0, "disconnected");
    for id in 0..4 {
        assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0x20b3_17a0, &[ENTRY, id]).unwrap(), id);
    }
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0x20b3_17a0, &[ENTRY, 9]).unwrap(), 0x8041_0b12);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0x6402_490b, &[1]).unwrap(), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0x20b3_17a0, &[ENTRY, 9]).unwrap(), 1, "the lowest free ID");
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0x20b3_17a0, &[0, 9]).unwrap(), 0x8041_0b04);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhocctl", 0x9d68_9e13, &[]).unwrap(), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhoc", 0xa62c_6f57, &[]).unwrap(), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceNetAdhoc", 0xe1d6_21d7, &[]).unwrap(), 0);
}
