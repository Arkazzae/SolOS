use ps2::{
    Memory,
    iop::Iop,
    iop_linker::{self, Library, LibraryProvider, LinkError, NativeExport, TargetKind},
    irx::{ExportLibrary, Image, ImportLibrary, ImportStub, ModuleInfo, Segment},
};

const BASE: u32 = 0x40000;
const NAME: [u8; 8] = *b"sysclib\0";
fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn empty(base: u32) -> Image {
    let mut bytes = vec![0; 0x140];
    bytes[0x100..0x120].fill(0xa5);
    Image {
        base,
        bytes,
        entry: base,
        gp: base + 0x80,
        flags: 0x2092_4001,
        segments: vec![Segment {
            address: base,
            file_size: 0x120,
            memory_size: 0x140,
            flags: 7,
        }],
        module: ModuleInfo {
            address: None,
            name: Some("fixture".into()),
            version: Some(0x101),
            text_size: 0x100,
            data_size: 0x20,
            bss_size: 0x20,
        },
        imports: Vec::new(),
        exports: Vec::new(),
    }
}
fn header(image: &mut Image, at: usize, magic: u32, name: [u8; 8], version: u16, flags: u16) {
    put(&mut image.bytes, at, magic);
    image.bytes[at + 8..at + 10].copy_from_slice(&version.to_le_bytes());
    image.bytes[at + 10..at + 12].copy_from_slice(&flags.to_le_bytes());
    image.bytes[at + 12..at + 20].copy_from_slice(&name);
}
fn importing(name: [u8; 8], version: u16, ordinals: &[u16]) -> Image {
    let mut image = empty(BASE);
    header(&mut image, 0x20, 0x41e0_0000, name, version, 0);
    let mut stubs = Vec::new();
    for (index, &ordinal) in ordinals.iter().enumerate() {
        let at = 0x34 + index * 8;
        put(&mut image.bytes, at, 0x03e0_0008);
        put(&mut image.bytes, at + 4, 0x2400_0000 | u32::from(ordinal));
        stubs.push(ImportStub {
            address: BASE + at as u32,
            ordinal,
        });
    }
    image.imports.push(ImportLibrary {
        address: BASE + 0x20,
        name,
        version,
        flags: 0,
        stubs,
    });
    image
}
fn add_exports(
    image: &mut Image,
    at: usize,
    name: [u8; 8],
    version: u16,
    flags: u16,
    functions: Vec<u32>,
) {
    header(image, at, 0x41c0_0000, name, version, flags);
    for (index, &address) in functions.iter().enumerate() {
        put(&mut image.bytes, at + 20 + index * 4, address);
    }
    image.exports.push(ExportLibrary {
        address: image.base + at as u32,
        name,
        version,
        flags,
        functions,
    });
}
fn exporting(base: u32, name: [u8; 8], version: u16, flags: u16, count: usize) -> Image {
    let mut image = empty(base);
    add_exports(&mut image, 0x40, name, version, flags, vec![base; count]);
    image
}
fn native(version: u16, functions: &[(u16, u32)]) -> Library {
    Library::native(
        NAME,
        version,
        &functions
            .iter()
            .map(|&(ordinal, address)| NativeExport {
                ordinal,
                address,
                token: 0x10000 | u32::from(ordinal),
            })
            .collect::<Vec<_>>(),
    )
    .unwrap()
}

#[test]
fn resolves_every_stub_with_j_preserves_delay_words_and_only_sets_linked_mode_bits() {
    let mut image = importing(NAME, 0x101, &[4, 5]);
    image.imports[0].flags = 0x80;
    image.bytes[0x2a..0x2c].copy_from_slice(&0x80u16.to_le_bytes());
    // loadcore accepts every ADDIU delay encoding, not only addiu zero,zero.
    put(&mut image.bytes, 0x38, 0x252a_0004);
    let before = image.clone();
    let libraries = vec![native(0x105, &[(4, 0x50000), (5, 0x50100)])];
    let linked = iop_linker::link(&image, &libraries).unwrap();
    assert_eq!(image, before);
    assert_eq!(linked.resolutions().len(), 2);
    let output = linked.image();
    assert_eq!(word(&output.bytes, 0x34), 0x0801_4000);
    assert_eq!(word(&output.bytes, 0x3c), 0x0801_4040);
    assert_eq!(word(&output.bytes, 0x38), 0x252a_0004);
    assert_eq!(word(&output.bytes, 0x40), 0x2400_0005);
    assert_eq!(output.imports[0].flags, 0x82);
    let mut expected = before.bytes.clone();
    put(&mut expected, 0x34, 0x0801_4000);
    put(&mut expected, 0x3c, 0x0801_4040);
    expected[0x2a..0x2c].copy_from_slice(&0x82u16.to_le_bytes());
    assert_eq!(output.bytes, expected);
    assert_eq!(output.module, before.module);
    assert_eq!(output.segments, before.segments);
    let resolution = &linked.resolutions()[0];
    assert_eq!(
        (
            resolution.library,
            resolution.requested_version,
            resolution.export_version,
            resolution.ordinal,
            resolution.stub_address
        ),
        (NAME, 0x101, 0x105, 4, BASE + 0x34)
    );
    assert_eq!(
        resolution.target.kind,
        TargetKind::Native { token: 0x10004 }
    );
    assert!(matches!(
        iop_linker::link(output, &libraries),
        Err(LinkError::ImportMode { flags: 0x82, .. })
    ));
}

#[test]
fn loadcore_matches_major_only_and_selects_latest_minor_provider_not_an_import_minimum() {
    let image = importing(NAME, 0x1ff, &[4]);
    let older = vec![native(0x100, &[(4, 0x50000)])];
    assert_eq!(
        iop_linker::link(&image, &older).unwrap().resolutions()[0].export_version,
        0x100
    );
    let libraries = vec![
        native(0x103, &[(4, 0x50300)]),
        native(0x109, &[(4, 0x50900)]),
        native(0x107, &[(4, 0x50700)]),
        native(0x2ff, &[(4, 0x52f00)]),
    ];
    let linked = iop_linker::link(&image, libraries.as_slice()).unwrap();
    assert_eq!(linked.resolutions()[0].target.address, 0x50900);
    let major_mismatch = vec![native(0x2ff, &[(4, 0x52f00)])];
    assert_eq!(
        iop_linker::link(&image, &major_mismatch),
        Err(LinkError::MissingLibrary {
            name: NAME,
            version: 0x1ff
        })
    );
    let duplicate = vec![
        native(0x103, &[(4, 0x50000)]),
        native(0x103, &[(4, 0x51000)]),
    ];
    assert_eq!(
        iop_linker::link(&image, &duplicate),
        Err(LinkError::AmbiguousLibrary {
            name: NAME,
            version: 0x103
        })
    );
}

#[test]
fn name_matching_uses_all_eight_bytes_including_bytes_after_nul_and_letter_case() {
    for (required, provided) in [
        (*b"abc\0WXYZ", *b"abc\0QRST"),
        (*b"sysclib\0", *b"Sysclib\0"),
        (*b"ABCDEFGH", *b"ABCDEFG\0"),
    ] {
        let image = importing(required, 0x101, &[4]);
        let library = Library::native(
            provided,
            0x101,
            &[NativeExport {
                ordinal: 4,
                address: 0x50000,
                token: 4,
            }],
        )
        .unwrap();
        assert!(matches!(
            iop_linker::link(&image, &[library][..]),
            Err(LinkError::MissingLibrary { .. })
        ));
    }
}

#[test]
fn late_unresolved_ordinal_publishes_no_partially_linked_image_or_jr_ra_success() {
    let image = importing(NAME, 0x101, &[4, 99]);
    let before = image.clone();
    let providers = vec![native(0x101, &[(4, 0x50000)])];
    let providers_before = providers.clone();
    assert_eq!(
        iop_linker::link(&image, &providers),
        Err(LinkError::MissingOrdinal {
            name: NAME,
            version: 0x101,
            ordinal: 99
        })
    );
    assert_eq!(image, before);
    assert_eq!(providers, providers_before);
    assert_eq!(word(&image.bytes, 0x34), 0x03e0_0008);
    let guest = exporting(0x50000, NAME, 0x101, 0, 5);
    let providers = vec![Library::from_image(&guest, 0).unwrap()];
    assert!(matches!(
        iop_linker::link(&image, &providers),
        Err(LinkError::MissingOrdinal { ordinal: 99, .. })
    ));
}

#[test]
fn native_whitelists_reject_duplicate_null_unaligned_and_unreachable_targets() {
    for address in [0, 3, 0x50002] {
        assert!(
            Library::native(
                NAME,
                0x101,
                &[NativeExport {
                    ordinal: 4,
                    address,
                    token: 4
                }]
            )
            .is_err()
        );
    }
    let export = NativeExport {
        ordinal: 4,
        address: 0x50000,
        token: 4,
    };
    assert!(Library::native(NAME, 0x101, &[export, export]).is_err());
    let image = importing(NAME, 0x101, &[u16::MAX]);
    let before = image.clone();
    let library = native(0x101, &[(u16::MAX, 0x8005_0000)]);
    assert_eq!(
        iop_linker::link(&image, &[library][..]),
        Err(LinkError::UnreachableTarget {
            stub: BASE + 0x34,
            target: 0x8005_0000
        })
    );
    assert_eq!(image, before);
    let library = native(0x101, &[(u16::MAX, 0x50000)]);
    assert_eq!(
        iop_linker::link(&image, &[library][..])
            .unwrap()
            .resolutions()[0]
            .ordinal,
        u16::MAX
    );
}

struct WrongProvider(Library);
impl LibraryProvider for WrongProvider {
    fn library<'a>(
        &'a self,
        _name: &[u8; 8],
        _major: u8,
    ) -> Result<Option<&'a Library>, LinkError> {
        Ok(Some(&self.0))
    }
}
#[test]
fn provider_identity_and_nonautomatic_export_mode_are_checked_independently() {
    let image = importing(NAME, 0x101, &[4]);
    let wrong_name = Library::native(
        *b"unknown\0",
        0x101,
        &[NativeExport {
            ordinal: 4,
            address: 0x50000,
            token: 4,
        }],
    )
    .unwrap();
    for provider in [wrong_name, native(0x201, &[(4, 0x50000)])] {
        assert!(matches!(
            iop_linker::link(&image, &WrongProvider(provider)),
            Err(LinkError::ProviderMismatch { .. })
        ));
    }
    let guest = exporting(0x50000, NAME, 0x1ff, 1, 5);
    let locked = Library::from_image(&guest, 0).unwrap();
    assert!(matches!(
        iop_linker::link(&image, &[locked.clone()][..]),
        Err(LinkError::MissingLibrary { .. })
    ));
    assert!(matches!(
        iop_linker::link(&image, &WrongProvider(locked.clone())),
        Err(LinkError::ProviderMismatch { .. })
    ));
    let libraries = vec![locked, native(0x100, &[(4, 0x51000)])];
    assert_eq!(
        iop_linker::link(&image, &libraries).unwrap().resolutions()[0]
            .target
            .address,
        0x51000
    );
}

#[test]
fn malformed_public_image_metadata_and_hidden_imports_cannot_bypass_resolution() {
    let providers = vec![native(0x101, &[(4, 0x50000)])];
    let original = importing(NAME, 0x101, &[4]);
    let mut variants = Vec::new();
    let mut image = original.clone();
    image.imports.clear();
    variants.push(image);
    let mut image = original.clone();
    image.imports[0].stubs[0].ordinal = 5;
    variants.push(image);
    let mut image = original.clone();
    image.imports[0].stubs[0].address = u32::MAX;
    variants.push(image);
    let mut image = original.clone();
    image.imports[0].version = 0x102;
    variants.push(image);
    let mut image = original.clone();
    image.imports[0].name = *b"unknown\0";
    variants.push(image);
    let mut image = original.clone();
    put(&mut image.bytes, 0x38, 0);
    variants.push(image);
    let mut image = original.clone();
    put(&mut image.bytes, 0x3c, 1);
    variants.push(image);
    let mut image = original.clone();
    image.imports.push(image.imports[0].clone());
    variants.push(image);
    let mut image = original.clone();
    image.segments[0].flags = 6;
    variants.push(image);
    let mut image = original.clone();
    image.module.text_size = 0x38;
    variants.push(image);
    let mut image = original.clone();
    image.base = 0x1f_fff0;
    variants.push(image);
    for image in variants {
        let before = image.clone();
        assert!(matches!(
            iop_linker::link(&image, &providers),
            Err(LinkError::Invalid(_))
        ));
        assert_eq!(image, before);
    }
    for flags in [1u16, 2, 4, 7] {
        let mut image = original.clone();
        image.imports[0].flags = flags;
        image.bytes[0x2a..0x2c].copy_from_slice(&flags.to_le_bytes());
        assert_eq!(
            iop_linker::link(&image, &providers),
            Err(LinkError::ImportMode {
                address: BASE + 0x20,
                flags
            })
        );
    }
}

#[test]
fn guest_exports_require_matching_table_bytes_executable_file_bytes_and_linked_dependencies() {
    let original = exporting(0x50000, NAME, 0x101, 0, 5);
    let mut variants = Vec::new();
    let mut image = original.clone();
    image.exports[0].functions[4] += 4;
    variants.push(image);
    let mut image = original.clone();
    image.exports[0].functions[4] = 0x50100;
    put(&mut image.bytes, 0x64, 0x50100);
    variants.push(image); // data/BSS, not text
    let mut image = original.clone();
    image.exports[0].functions[4] = 0;
    put(&mut image.bytes, 0x64, 0);
    variants.push(image);
    let mut image = original.clone();
    put(&mut image.bytes, 0x68, 1);
    variants.push(image); // no zero terminator
    let mut image = original.clone();
    image.exports.clear();
    variants.push(image);
    for image in variants {
        assert!(Library::from_image(&image, 0).is_err());
    }
    let mut dependent = importing(NAME, 0x101, &[4]);
    add_exports(
        &mut dependent,
        0x80,
        *b"newlib\0\0",
        0x101,
        0,
        vec![BASE + 4],
    );
    assert_eq!(
        Library::from_image(&dependent, 0),
        Err(LinkError::UnlinkedProvider { base: BASE })
    );
    let linked = iop_linker::link(&dependent, &[native(0x101, &[(4, 0x50000)])][..]).unwrap();
    let verified = Library::from_linked_image(&linked, 0).unwrap();
    assert_eq!(
        verified.target(0).unwrap().kind,
        TargetKind::Guest {
            module_base: BASE,
            library_address: BASE + 0x80
        }
    );
    let mut consumer = importing(*b"newlib\0\0", 0x1ff, &[0]);
    // The consumer is a different resident module, not an overlapping image.
    consumer.base += 0x20000;
    consumer.entry += 0x20000;
    consumer.gp += 0x20000;
    consumer.segments[0].address += 0x20000;
    consumer.imports[0].address += 0x20000;
    consumer.imports[0].stubs[0].address += 0x20000;
    assert_eq!(
        iop_linker::link(&consumer, &[verified][..])
            .unwrap()
            .resolutions()[0]
            .target
            .address,
        BASE + 4
    );
}

#[test]
fn actual_iop_jal_import_j_and_export_return_preserve_ra_and_both_delay_slots() {
    let mut image = importing(NAME, 0x101, &[4]);
    put(&mut image.bytes, 0, 0x0c00_0000 | ((BASE + 0x34) >> 2)); // JAL import
    put(&mut image.bytes, 4, 0x2408_0005); // caller delay
    let mut provider = exporting(0x50000, NAME, 0x101, 0, 5);
    put(&mut provider.bytes, 0, 0x2402_1234);
    put(&mut provider.bytes, 4, 0x03e0_0008);
    put(&mut provider.bytes, 8, 0x240a_0007);
    let linked =
        iop_linker::link(&image, &[Library::from_image(&provider, 0).unwrap()][..]).unwrap();
    assert_eq!(word(&linked.image().bytes, 0x34) >> 26, 2); // never JAL
    let mut memory = Memory::new();
    memory
        .load(0x1c00_0000 | BASE, &linked.image().bytes)
        .unwrap();
    memory.load(0x1c05_0000, &provider.bytes).unwrap();
    let mut cpu = Iop::new(BASE);
    for _ in 0..7 {
        let step = cpu.step(&mut memory);
        assert_eq!(step.exception, None);
        assert_eq!(step.unsupported, None);
    }
    assert_eq!(cpu.pc, BASE + 8);
    assert_eq!(cpu.r[31], BASE + 8);
    assert_eq!(cpu.r[2], 0x1234);
    assert_eq!(cpu.r[8], 5);
    assert_eq!(cpu.r[10], 7);
}
