use ps2::iop_reboot::{
    BootConfig, BootDirective, BootRequest, KNOWN_FIRMWARE_PROFILES, NativeFirmwareProfile,
    RESET_COMMAND, RESET_PACKET_BYTES, RebootError, ResetRequest, RomImage, fingerprint,
    select_overlay_file,
};

fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn hex(bytes: [u8; 32]) -> String {
    bytes.into_iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn sha256_matches_nist_one_and_two_block_message_samples() {
    // NIST worked SHA-256 examples, independently published intermediate words
    // and final digests, not values generated from our implementation:
    // https://csrc.nist.gov/CSRC/media/Projects/Cryptographic-Standards-and-Guidelines/documents/examples/SHA256.pdf
    assert_eq!(
        hex(fingerprint(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(fingerprint(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn sha256_empty_and_long_message_vectors() {
    assert_eq!(
        hex(fingerprint(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex(fingerprint(&vec![b'a'; 1_000_000])),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}
fn reset(mode: u32, arguments: &[u8]) -> Vec<u8> {
    let mut b = vec![0xa5; RESET_PACKET_BYTES];
    b[0] = RESET_PACKET_BYTES as u8;
    put(&mut b, 8, RESET_COMMAND);
    put(&mut b, 16, arguments.len() as u32);
    put(&mut b, 20, mode);
    b[24..24 + arguments.len()].copy_from_slice(arguments);
    b
}
fn ext(kind: u8, value: u16, payload: &[u8]) -> Vec<u8> {
    assert_eq!(payload.len() % 4, 0);
    let mut b = value.to_le_bytes().to_vec();
    b.extend([payload.len() as u8, kind]);
    b.extend(payload);
    b
}
fn rom(bootstrap: &[u8], files: &[(&str, &[u8], Vec<u8>)]) -> Vec<u8> {
    let table_size = (files.len() + 4) * 16;
    let ext_size: usize = files.iter().map(|(_, _, e)| e.len()).sum();
    let table = vec![0; table_size];
    let info = vec![0; ext_size];
    let mut all = vec![
        ("RESET", bootstrap, Vec::new()),
        ("ROMDIR", table.as_slice(), Vec::new()),
        ("EXTINFO", info.as_slice(), Vec::new()),
    ];
    all.extend(files.iter().cloned());
    let directory = (bootstrap.len() + 15) & !15;
    let mut result = Vec::new();
    for (name, data, _) in &all {
        assert!(name.len() <= 10);
        result.extend(*data);
        result.resize((result.len() + 15) & !15, 0);
    }
    let mut ext_at = directory + table_size;
    for (i, (name, data, info)) in all.iter().enumerate() {
        let at = directory + i * 16;
        result[at..at + name.len()].copy_from_slice(name.as_bytes());
        result[at + 10..at + 12].copy_from_slice(&(info.len() as u16).to_le_bytes());
        put(&mut result, at + 12, data.len() as u32);
        result[ext_at..ext_at + info.len()].copy_from_slice(info);
        ext_at += info.len();
    }
    result
}

#[test]
fn reset_ignores_the_sdk_uninitialized_extra_data_header() {
    let b = reset(0, b"rom0:UDNL cdrom0:\\IOPRP300.IMG;1");
    let request = ResetRequest::decode(&b).unwrap();
    assert_eq!(request.mode, 0);
    assert_eq!(request.arguments, b"rom0:UDNL cdrom0:\\IOPRP300.IMG;1");
    assert_eq!(
        request.plan(),
        Ok(BootRequest::Udnl {
            images: vec!["cdrom0:\\IOPRP300.IMG;1".into()]
        })
    );
}

#[test]
fn reset_preserves_exact_bytes_and_maximum_nonterminated_argument() {
    let arguments = vec![b'x'; 79];
    assert_eq!(
        ResetRequest::decode(&reset(0x8123, &arguments)).unwrap(),
        ResetRequest {
            mode: 0x8123,
            arguments,
        }
    );
    let request = ResetRequest::decode(&reset(0, b"a\0b")).unwrap();
    assert_eq!(request.arguments, b"a\0b");
    assert!(matches!(request.plan(), Err(RebootError::Unsupported(_))));
}

#[test]
fn reset_rejects_bad_header_lengths_and_signed_negative_arglen() {
    let good = reset(0, b"");
    for len in 0..good.len() {
        assert!(ResetRequest::decode(&good[..len]).is_err(), "{len}");
    }
    for size in [0, 16, 103, 113, 255] {
        let mut b = good.clone();
        b[0] = size;
        assert!(ResetRequest::decode(&b).is_err());
    }
    for length in [80, 81, 0x8000_0000, u32::MAX] {
        let mut b = good.clone();
        put(&mut b, 16, length);
        assert!(ResetRequest::decode(&b).is_err());
    }
    let mut b = good;
    put(&mut b, 8, RESET_COMMAND + 1);
    assert!(ResetRequest::decode(&b).is_err());
}

#[test]
fn reset_checks_advertised_padding_and_default_request() {
    let mut b = reset(0, b"");
    assert_eq!(
        ResetRequest::decode(&b).unwrap().plan(),
        Ok(BootRequest::NativeDefault)
    );
    b[0] = 112;
    assert!(ResetRequest::decode(&b).is_err());
    b.resize(112, 0xee);
    assert_eq!(
        ResetRequest::decode(&b).unwrap().plan(),
        Ok(BootRequest::NativeDefault)
    );
}

#[test]
fn updater_plan_never_discards_unknown_modes_options_or_executable() {
    for (mode, arg) in [
        (1, ""),
        (0x100, "rom0:UDNL"),
        (0, "rom0:OTHER file"),
        (0, "rom0:UDNL -nocacheini file"),
        (0, "rom0:UDNL -v"),
    ] {
        assert!(matches!(
            ResetRequest::decode(&reset(mode, arg.as_bytes()))
                .unwrap()
                .plan(),
            Err(RebootError::Unsupported(_))
        ));
    }
    assert!(
        ResetRequest::decode(&reset(0, b" \t\n"))
            .unwrap()
            .plan()
            .is_err()
    );
    assert_eq!(
        ResetRequest::decode(&reset(0, b"rom0:UDNL a\tb\nc"))
            .unwrap()
            .plan(),
        Ok(BootRequest::Udnl {
            images: vec!["a".into(), "b".into(), "c".into()]
        })
    );
}

#[test]
fn romdir_locates_bootstrap_and_retains_last_unpadded_file() {
    let mut b = rom(&[0x51; 37], &[("1234567890", b"abc", Vec::new())]);
    b.truncate(b.len() - 13);
    let image = RomImage::parse(&b).unwrap();
    assert_eq!(image.directory_offset, 48);
    assert_eq!(image.entries.len(), 4);
    let file = image.find("1234567890").unwrap();
    assert_eq!(file.data, b"abc");
    assert_eq!(file.offset, 128);
    assert_eq!(image.find("RESET").unwrap().data, &[0x51; 37]);
    assert_eq!(image.boot_config().unwrap(), None);
}

#[test]
fn extinfo_decodes_version_comment_date_and_retains_unknown_fields() {
    let mut info = ext(2, 0x1234, &[]);
    info.extend(ext(1, 0, &[0x20, 0x24, 0x10, 0x30]));
    info.extend(ext(3, 0, b"abc\0"));
    info.extend(ext(0x55, 0xabcd, &[1, 2, 3, 4]));
    let b = rom(&[], &[("MOD", b"\x7fELF", info)]);
    let image = RomImage::parse(&b).unwrap();
    let entry = image.find("MOD").unwrap();
    assert_eq!(entry.version(), Some(0x1234));
    assert_eq!(entry.extinfo.len(), 4);
    assert_eq!(entry.extinfo[3].kind, 0x55);
    assert_eq!(entry.extinfo[3].value, 0xabcd);
    assert_eq!(entry.extinfo[3].data, &[1, 2, 3, 4]);
}

#[test]
fn extinfo_uses_udnl_masked_length_and_first_version() {
    let mut info = ext(3, 0, b"abc\0");
    info[2] |= 3;
    info.extend(ext(2, 2, &[]));
    info.extend(ext(2, 99, &[]));
    let b = rom(&[], &[("MOD", b"code", info)]);
    let image = RomImage::parse(&b).unwrap();
    let entry = image.find("MOD").unwrap();
    assert_eq!(entry.extinfo[0].encoded_length, 7);
    assert_eq!(entry.extinfo[0].data, b"abc\0");
    assert_eq!(entry.version(), Some(2));
}

#[test]
fn romdir_rejects_truncated_required_ranges_without_panicking() {
    let b = rom(&[], &[("MOD", b"code", ext(2, 2, &[]))]);
    let used = RomImage::parse(&b).unwrap().find("MOD").unwrap().offset + 4;
    for len in 0..used {
        assert!(RomImage::parse(&b[..len]).is_err(), "{len}");
    }
    let mut bad = b.clone();
    put(&mut bad, 28, 0xffff_fff0);
    assert!(RomImage::parse(&bad).is_err());
    let mut bad = b;
    put(&mut bad, 60, u32::MAX);
    assert!(RomImage::parse(&bad).is_err());
}

#[test]
fn romdir_rejects_missing_terminator_duplicate_names_and_invalid_order() {
    let original = rom(&[], &[("MOD", b"code", Vec::new())]);
    let mut b = original.clone();
    b[64] = b'X';
    assert!(RomImage::parse(&b).is_err());
    let mut b = original.clone();
    b[48..58].copy_from_slice(b"ROMDIR\0\0\0\0");
    assert!(RomImage::parse(&b).is_err());
    let mut b = original;
    b[32] = b'X';
    assert!(RomImage::parse(&b).is_err());
}

#[test]
fn romdir_rejects_malformed_extinfo_and_file_extents() {
    let original = rom(&[], &[("MOD", b"code", ext(2, 1, &[]))]);
    let mut b = original.clone();
    b[58..60].copy_from_slice(&8u16.to_le_bytes());
    assert!(RomImage::parse(&b).is_err());
    let mut b = original.clone();
    b[58..60].copy_from_slice(&3u16.to_le_bytes());
    assert!(RomImage::parse(&b).is_err());
    let mut b = original.clone();
    b[82] = 4;
    assert!(RomImage::parse(&b).is_err());
    let mut b = original;
    put(&mut b, 44, 8);
    assert!(RomImage::parse(&b).is_err());
}

#[test]
fn overlay_precedence_prefers_largest_version_then_later_image() {
    let a = rom(&[], &[("MOD", b"a", ext(2, 0x102, &[]))]);
    let b = rom(&[], &[("MOD", b"b", ext(2, 0x101, &[]))]);
    let c = rom(&[], &[("MOD", b"c", ext(2, 0x102, &[]))]);
    let images = [
        RomImage::parse(&a).unwrap(),
        RomImage::parse(&b).unwrap(),
        RomImage::parse(&c).unwrap(),
    ];
    let (index, entry) = select_overlay_file(&images, "MOD").unwrap();
    assert_eq!(index, 2);
    assert_eq!(entry.data, b"c");
    assert!(select_overlay_file(&images, "MISSING").is_none());
}

#[test]
fn overlay_absent_version_is_zero_and_is_not_name_based_approval() {
    let a = rom(&[], &[("SIFCMD", b"untrusted a", Vec::new())]);
    let b = rom(&[], &[("SIFCMD", b"untrusted b", Vec::new())]);
    let images = [RomImage::parse(&a).unwrap(), RomImage::parse(&b).unwrap()];
    assert_eq!(select_overlay_file(&images, "SIFCMD").unwrap().0, 1);
    assert!(matches!(
        images[0].recognize_native_profile(),
        Err(RebootError::Unsupported(_))
    ));
}

#[test]
fn familiar_module_names_versions_and_order_do_not_authorize_unknown_code() {
    for manifest in KNOWN_FIRMWARE_PROFILES {
        let files: Vec<_> = manifest
            .modules
            .iter()
            .map(|m| {
                (
                    m.name,
                    b"modified kernel".as_slice(),
                    ext(2, m.version, &[]),
                )
            })
            .collect();
        let bytes = rom(&[], &files);
        let image = RomImage::parse(&bytes).unwrap();
        assert!(matches!(
            image.recognize_native_profile(),
            Err(RebootError::Unsupported(_))
        ));
    }
}

#[test]
fn exact_profiles_have_distinct_content_and_complete_ordered_manifests() {
    let expected = [
        "SYSMEM",
        "LOADCORE",
        "SIFCMD",
        "SIFMAN",
        "THREADMAN",
        "IOMAN",
        "MODLOAD",
        "FILEIO",
        "CDVDMAN",
        "CDVDFSV",
        "LOADFILE",
        "TIMEMANI",
        "ROMDRV",
        "EESYNC",
        "SYSCLIB",
        "STDIO",
    ];
    let a = NativeFirmwareProfile::Ioprp280.manifest().unwrap();
    let b = NativeFirmwareProfile::Ioprp300.manifest().unwrap();
    assert_ne!(a.image_sha256, b.image_sha256);
    for manifest in [a, b] {
        assert_eq!(
            manifest.modules.iter().map(|m| m.name).collect::<Vec<_>>(),
            expected
        );
        assert!(
            manifest
                .modules
                .iter()
                .all(|m| m.bytes > 0 && m.version > 0 && m.sha256 != [0; 32])
        );
    }
    assert_eq!(
        hex(a.image_sha256),
        "58e8ddcf97b494600bac8df81397a0b51f6dea1eacfc242d56fe2cfdc8339916"
    );
    assert_eq!(
        hex(b.image_sha256),
        "02d314464c17c715d7e809297b0aba184173a98616b1fafeac27fe33fc480c82"
    );
}

#[test]
fn boot_config_retains_order_addresses_and_unresolved_includes() {
    let text =
        b"# boot\r\n@20000\r\nSYSMEM\nLOADCORE\n!addr 00080000\nCUSTOM\n!include EXTRA\n\0\0";
    assert_eq!(
        BootConfig::parse(text).unwrap().directives,
        vec![
            BootDirective::StartAddress(0x20000),
            BootDirective::Module("SYSMEM".into()),
            BootDirective::Module("LOADCORE".into()),
            BootDirective::LoadAt(0x80000),
            BootDirective::Module("CUSTOM".into()),
            BootDirective::Include("EXTRA".into()),
        ]
    );
    let b = rom(&[], &[("IOPBTCONF", text, Vec::new())]);
    assert_eq!(
        RomImage::parse(&b).unwrap().boot_config().unwrap(),
        Some(BootConfig::parse(text).unwrap())
    );
}

#[test]
fn boot_config_rejects_unknown_directives_hidden_lines_and_bad_numbers() {
    for b in [
        b"!unknown x".as_slice(),
        b"MOD args",
        b"!include TOOLONGNAME",
        b"@",
        b"@fffffffff",
        b"@12g",
        b"@12 34",
        b"@ 20000",
        b"@0x20000",
        b"!addr  20000",
        b"!include  EXTRA",
        b" SIFCMD",
        b"SIFCMD\0CUSTOM",
        b"\xff",
    ] {
        assert!(BootConfig::parse(b).is_err(), "{b:?}");
    }
    assert!(BootConfig::parse(&vec![b' '; 65537]).is_err());
    assert!(BootConfig::parse("MOD\n".repeat(257).as_bytes()).is_err());
}

/// A minimal IRX whose module ID names it NAME, with EXTRA in its text.
fn named_irx(name: &str, extra: &[u8]) -> Vec<u8> {
    let half = |b: &mut [u8], at: usize, v: u16| b[at..at + 2].copy_from_slice(&v.to_le_bytes());
    let mut bytes = vec![0; 0x298];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 0xff80);
    half(&mut bytes, 18, 8);
    put(&mut bytes, 20, 1);
    put(&mut bytes, 28, 52);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, 2);
    put(&mut bytes, 52, 0x7000_0080);
    put(&mut bytes, 56, 0x280);
    put(&mut bytes, 68, 24);
    put(&mut bytes, 84, 1);
    put(&mut bytes, 88, 0x80);
    put(&mut bytes, 100, 0x200);
    put(&mut bytes, 104, 0x240);
    put(&mut bytes, 108, 7);
    put(&mut bytes, 112, 16);
    // Module ID at 0x100 of the image: the name's address, then the version.
    for (i, value) in [0x100, 0, 0x1c0, 0x180, 0x80, 0x40].into_iter().enumerate() {
        put(&mut bytes, 0x280 + i * 4, value);
    }
    put(&mut bytes, 0x80 + 0x100, 0x110);
    half(&mut bytes, 0x80 + 0x104, 0x0201);
    bytes[0x80 + 0x110..][..name.len()].copy_from_slice(name.as_bytes());
    bytes[0x80 + 0x140..][..extra.len()].copy_from_slice(extra);
    bytes
}

fn standard(files: &[(&'static str, Vec<u8>)]) -> Vec<u8> {
    let files: Vec<_> = files
        .iter()
        .map(|(name, data)| (*name, data.as_slice(), ext(2, 0x0201, &[])))
        .collect();
    rom(&[], &files)
}

#[test]
fn an_image_of_standard_modules_known_by_their_irx_names_is_our_firmware_with_its_loadfile_tag() {
    let bytes = standard(&[
        ("LOADCORE", named_irx("Module_Manager", b"")),
        ("CDVDMAN", named_irx("cdvd_driver", b"")),
        ("CDVDFSV", named_irx("cdvd_ee_driver", b"")),
        (
            "LOADFILE",
            named_irx("LoadModuleByEE", b"PsIIloadfile2340`"),
        ),
        ("MODLOAD", named_irx("Moldule_File_loader", b"")),
    ]);
    let profile = RomImage::parse(&bytes)
        .unwrap()
        .recognize_native_profile()
        .unwrap();
    assert_eq!(
        profile,
        NativeFirmwareProfile::Standard {
            loadfile_version: *b"2340"
        }
    );
    assert_eq!(profile.loadfile_version(), *b"2340");
    assert_eq!(profile.name(), "standard (LOADFILE 2340)");
    assert_eq!(profile.manifest(), None);

    // Without its own LOADFILE, the one already running keeps answering.
    let bytes = standard(&[("SIFCMD", named_irx("IOP_SIF_rpc_interface", b""))]);
    let profile = RomImage::parse(&bytes)
        .unwrap()
        .recognize_native_profile()
        .unwrap();
    assert_eq!(profile.loadfile_version(), *b"3000");
}

#[test]
fn a_file_name_without_its_modules_irx_or_any_other_file_is_refused() {
    let refused = |files: &[(&'static str, Vec<u8>)], reason: &str| {
        let bytes = standard(files);
        assert_eq!(
            RomImage::parse(&bytes).unwrap().recognize_native_profile(),
            Err(RebootError::Unsupported(match reason {
                "name" => "IOPRP module with another module's IRX name",
                "irx" => "IOPRP module that is not an IRX",
                "other" => "IOPRP file that is not a standard ROM module",
                "tag" => "IOPRP LOADFILE without its version tag",
                _ => unreachable!(),
            })),
            "{reason}"
        );
    };
    refused(&[("CDVDMAN", named_irx("cdvd_ee_driver", b""))], "name");
    refused(&[("CDVDMAN", b"modified kernel".to_vec())], "irx");
    refused(
        &[
            ("SIFCMD", named_irx("IOP_SIF_rpc_interface", b"")),
            ("MYDRIVER", named_irx("My_Driver", b"")),
        ],
        "other",
    );
    refused(&[("IOPBTCONF", b"SYSMEM\nMYDRIVER\n".to_vec())], "other");
    refused(
        &[("LOADFILE", named_irx("LoadModuleByEE", b"PsIIloadfile"))],
        "tag",
    );
}
