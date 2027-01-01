use ps2::irx::{self, IrxError};

const LOAD: usize = 0x80;
const INFO: usize = 0x280;
const SH: usize = 0x2a0;
const REL: usize = 0x300;
fn put(b: &mut [u8], at: usize, value: u32) {
    b[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn half(b: &mut [u8], at: usize, value: u16) {
    b[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn fixture(extra: &[(u32, u32)]) -> Vec<u8> {
    let mut rels = vec![(0x1c0, 2)];
    rels.extend_from_slice(extra);
    let mut b = vec![0; REL + rels.len() * 8];
    b[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut b, 16, 0xff80);
    half(&mut b, 18, 8);
    put(&mut b, 20, 1);
    put(&mut b, 24, 0x10); // IOPMOD.entry, rather than e_entry, is authoritative.
    put(&mut b, 28, 52);
    put(&mut b, 32, SH as u32);
    put(&mut b, 36, 0x1000_0001);
    half(&mut b, 40, 52);
    half(&mut b, 42, 32);
    half(&mut b, 44, 2);
    half(&mut b, 46, 40);
    half(&mut b, 48, 2);
    put(&mut b, 52, 0x7000_0080);
    put(&mut b, 56, INFO as u32);
    put(&mut b, 68, 24);
    put(&mut b, 76, 4);
    put(&mut b, 80, 4);
    put(&mut b, 84, 1);
    put(&mut b, 88, LOAD as u32);
    put(&mut b, 100, 0x200);
    put(&mut b, 104, 0x280);
    put(&mut b, 108, 7);
    put(&mut b, 112, 16);
    for (i, value) in [0x1c0, 0, 0x7ff0, 0x180, 0x80, 0x80]
        .into_iter()
        .enumerate()
    {
        put(&mut b, INFO + i * 4, value);
    }
    put(&mut b, LOAD, 0x03e0_0008);
    put(&mut b, LOAD + 0x1c0, 0x1d0);
    half(&mut b, LOAD + 0x1c4, 0x0102);
    b[LOAD + 0x1d0..LOAD + 0x1da].copy_from_slice(b"synthetic\0");
    put(&mut b, SH + 40 + 4, 9);
    put(&mut b, SH + 40 + 16, REL as u32);
    put(&mut b, SH + 40 + 20, rels.len() as u32 * 8);
    put(&mut b, SH + 40 + 36, 8);
    for (i, (offset, info)) in rels.into_iter().enumerate() {
        put(&mut b, REL + i * 8, offset);
        put(&mut b, REL + i * 8 + 4, info);
    }
    b
}

#[test]
fn preflight_reports_size_without_copying_and_load_relocates_real_module_metadata() {
    let input = fixture(&[]);
    let before = input.clone();
    assert_eq!(irx::image_size(&input), Ok(0x280));
    let image = irx::load(&input, 0x20030).unwrap();
    assert_eq!(input, before);
    assert_eq!(image.base, 0x20030);
    assert_eq!(image.entry, 0x20030);
    assert_eq!(image.gp, 0x28020); // GP may lie outside a small module's bytes.
    assert_eq!(image.flags, 0x1000_0001);
    assert_eq!(image.bytes.len(), 0x280);
    assert_eq!(word(&image.bytes, 0), 0x03e0_0008);
    assert_eq!(word(&image.bytes, 0x1c0), 0x20200);
    assert_eq!(&image.bytes[0x200..], &[0; 0x80]);
    assert_eq!(image.module.name.as_deref(), Some("synthetic"));
    assert_eq!(image.module.version, Some(0x0102));
    assert_eq!(image.module.address, Some(0x201f0));
    assert_eq!(
        (
            image.module.text_size,
            image.module.data_size,
            image.module.bss_size
        ),
        (0x180, 0x80, 0x80)
    );
    assert_eq!(image.segments[0].address, image.base);
    assert_eq!(image.segments[0].file_size, 0x200);
    assert_eq!(image.segments[0].memory_size, 0x280);
    assert!(image.imports.is_empty());
    assert!(image.exports.is_empty());
}

#[test]
fn mips_16_32_and_26_preserve_opcodes_and_apply_base_addends() {
    let mut input = fixture(&[(0x100, 4), (0x104, 1), (0x108, 0x1234_5602)]);
    put(&mut input, LOAD + 0x100, 0x0c00_0004);
    put(&mut input, LOAD + 0x104, 0x2401_8000);
    put(&mut input, LOAD + 0x108, 0xffff_fff0);
    let image = irx::load(&input, 0x12340).unwrap();
    assert_eq!(word(&image.bytes, 0x100), 0x0c00_48d4);
    assert_eq!(word(&image.bytes, 0x104), 0x2401_a340);
    assert_eq!(word(&image.bytes, 0x108), 0x0001_2330);
}

#[test]
fn hi_lo_pairs_sign_extend_the_low_addend_and_apply_the_high_carry() {
    for (base, low, high_expected, low_expected) in [
        (0x10000, 0x7fff, 2, 0x7fff),
        (0x10000, 0x8000, 2, 0x8000),
        (0x12340, 0x8001, 2, 0xa341),
        (0x12340, 0xffff, 2, 0x233f),
    ] {
        let mut input = fixture(&[(0x110, 5), (0x114, 6)]);
        put(&mut input, LOAD + 0x110, 0x3c08_0001);
        put(&mut input, LOAD + 0x114, 0x2508_0000 | low);
        let image = irx::load(&input, base).unwrap();
        assert_eq!(word(&image.bytes, 0x110), 0x3c08_0000 | high_expected);
        assert_eq!(word(&image.bytes, 0x114), 0x2508_0000 | low_expected);
    }
}

#[test]
fn standalone_lo16_and_bss_targets_are_applied_without_touching_neighbor_bytes() {
    let mut input = fixture(&[(0x118, 6), (0x200, 2), (u32::MAX, 0)]);
    put(&mut input, LOAD + 0x118, 0x2508_ff80);
    let image = irx::load(&input, 0x20030).unwrap();
    assert_eq!(word(&image.bytes, 0x118), 0x2508_ffb0);
    assert_eq!(word(&image.bytes, 0x200), 0x20030);
    assert_eq!(&image.bytes[0x204..], &[0; 0x7c]);
}

#[test]
fn irx2_mhi16_uses_signed_word_links_and_an_explicit_addend_record() {
    let mut input = fixture(&[(0x120, 250), (0x18001, 251)]);
    half(&mut input, 16, 0xff81);
    put(&mut input, LOAD + 0x120, 0x3c08_fffc); // Follow -4 words to0x110.
    put(&mut input, LOAD + 0x110, 0x3c09_0000);
    let image = irx::load(&input, 0x20030).unwrap();
    assert_eq!(word(&image.bytes, 0x120), 0x3c08_0004);
    assert_eq!(word(&image.bytes, 0x110), 0x3c09_0004);
}

#[test]
fn metadata_can_explicitly_omit_module_id_and_relocation_sections() {
    let mut input = fixture(&[]);
    put(&mut input, INFO, u32::MAX);
    put(&mut input, 32, 0);
    half(&mut input, 46, 0);
    half(&mut input, 48, 0);
    let image = irx::load(&input, 0x30000).unwrap();
    assert_eq!(image.module.address, None);
    assert_eq!(image.module.name, None);
    assert_eq!(image.module.version, None);
}

#[test]
fn runtime_base_follows_iop_sysmem_prefix_instead_of_pt_load_alignment() {
    let mut input = fixture(&[]);
    put(&mut input, 112, 0x1000);
    let image = irx::load(&input, 0x20030).unwrap();
    assert_eq!(image.entry, 0x20030);
    assert_eq!(image.module.name.as_deref(), Some("synthetic"));
}

#[test]
fn empty_rela_headers_with_stale_offsets_do_not_require_a_rela_loader() {
    // Retail LGDEV.IRX retains three empty .rela.* headers alongside its
    // actual SHT_REL tables. Their unused sh_offset is beyond the file end.
    // This fixture reproduces that layout without embedding game bytes.
    let mut input = fixture(&[]);
    let table = input[SH..SH + 80].to_vec();
    let new_sh = input.len();
    input.extend_from_slice(&table);
    input.resize(input.len() + 40, 0);
    put(&mut input, 32, new_sh as u32);
    half(&mut input, 48, 3);
    let rela = new_sh + 80;
    put(&mut input, rela + 4, 4);
    put(&mut input, rela + 16, u32::MAX);
    put(&mut input, rela + 36, 12);
    assert_eq!(irx::image_size(&input), Ok(0x280));
    assert_eq!(
        irx::load(&input, 0x20030).unwrap().module.name.as_deref(),
        Some("synthetic")
    );

    // Nonempty RELA remains an explicit unsupported relocation format.
    put(&mut input, rela + 20, 12);
    assert!(matches!(
        irx::load(&input, 0x20030),
        Err(IrxError::Unsupported(_))
    ));
}

#[test]
fn unresolved_imports_and_relocated_exports_have_sdk_layout_and_ordinals() {
    let mut input = fixture(&[(0x94, 2), (0x98, 2)]);
    for (at, value) in [
        (0x40, 0x41e0_0000),
        (0x48, 0x0101),
        (0x54, 0x03e0_0008),
        (0x58, 0x2400_0004),
        (0x5c, 0x03e0_0008),
        (0x60, 0x2400_0005),
        (0x80, 0x41c0_0000),
        (0x88, 0x0001_0102),
        (0x94, 0),
        (0x98, 0x10),
    ] {
        put(&mut input, LOAD + at, value);
    }
    input[LOAD + 0x4c..LOAD + 0x54].copy_from_slice(b"sysmem\0\0");
    input[LOAD + 0x8c..LOAD + 0x94].copy_from_slice(b"ownlib\0\0");
    let image = irx::load(&input, 0x40000).unwrap();
    assert_eq!(image.imports.len(), 1);
    let imp = &image.imports[0];
    assert_eq!(imp.name, *b"sysmem\0\0");
    assert_eq!(imp.version, 0x0101);
    assert_eq!(imp.address, 0x40040);
    assert_eq!(imp.flags, 0);
    assert_eq!(
        imp.stubs
            .iter()
            .map(|s| (s.address, s.ordinal))
            .collect::<Vec<_>>(),
        [(0x40054, 4), (0x4005c, 5)]
    );
    assert_eq!(word(&image.bytes, 0x54), 0x03e0_0008); // Remains unresolved.
    assert_eq!(image.exports.len(), 1);
    let exp = &image.exports[0];
    assert_eq!(exp.name, *b"ownlib\0\0");
    assert_eq!(exp.version, 0x0102);
    assert_eq!(exp.flags, 1);
    assert_eq!(exp.address, 0x40080);
    assert_eq!(exp.functions, [0x40000, 0x40010]);
}

#[test]
fn every_truncated_header_or_consumed_table_is_a_checked_error() {
    let input = fixture(&[]);
    for length in 0..input.len() {
        assert!(irx::load(&input[..length], 0x20000).is_err(), "len{length}");
    }
    for (offset, value) in [
        (28, u32::MAX),
        (32, u32::MAX),
        (56, u32::MAX),
        (88, u32::MAX),
        (SH + 40 + 16, u32::MAX),
        (SH + 40 + 20, u32::MAX),
    ] {
        let mut damaged = input.clone();
        put(&mut damaged, offset, value);
        assert!(irx::image_size(&damaged).is_err());
        assert!(irx::load(&damaged, 0x20000).is_err());
    }
}

#[test]
fn rejects_wrong_architecture_fixed_executables_and_bad_load_layout() {
    let input = fixture(&[]);
    for (at, value) in [(16, 2), (18, 10), (42, 31), (44, 3), (46, 39)] {
        let mut b = input.clone();
        half(&mut b, at, value);
        assert!(irx::load(&b, 0x20000).is_err());
    }
    for (at, value) in [
        (52, 1),
        (84, 2),
        (92, 0x1000),
        (100, 0x281),
        (104, 0x200001),
        (108, 6),
        (112, 3),
        (INFO + 4, 1),
        (INFO + 4, 0x180),
        (INFO + 12, u32::MAX),
        (SH + 40 + 36, 0),
    ] {
        let mut b = input.clone();
        put(&mut b, at, value);
        assert!(irx::load(&b, 0x20000).is_err(), "at{at:x}");
    }
    for base in [1, 0x20004, 0x1ffe00, u32::MAX] {
        assert!(irx::load(&input, base).is_err());
    }
}

#[test]
fn relocation_failure_after_earlier_patches_never_changes_input_or_publishes_an_image() {
    for reloc in [(0x101, 2), (0x280, 2), (0x100, 3), (0x100, 255)] {
        let input = fixture(&[reloc]);
        let before = input.clone();
        assert!(matches!(
            irx::load(&input, 0x20000),
            Err(IrxError::Relocation { .. })
        ));
        assert_eq!(input, before);
    }
}

#[test]
fn orphan_hi16_and_addend_and_mhi_cycles_are_rejected_without_hanging() {
    for extra in [
        vec![(0x100, 5)],
        vec![(0x100, 5), (0x104, 2)],
        vec![(0x100, 250)],
        vec![(0x100, 251)],
    ] {
        assert!(irx::load(&fixture(&extra), 0x20000).is_err());
    }
    let mut input = fixture(&[(0x110, 250), (0x1000, 251)]);
    put(&mut input, LOAD + 0x110, 0x3c08_0004);
    put(&mut input, LOAD + 0x120, 0x3c09_fffc);
    assert!(matches!(
        irx::load(&input, 0x20000),
        Err(IrxError::Relocation {
            reason: "MHI16 chain cycle",
            ..
        })
    ));
    put(&mut input, LOAD + 0x110, 0x3c08_7fff);
    assert!(irx::load(&input, 0x20000).is_err());
}

#[test]
fn invalid_module_name_pointer_and_unterminated_import_export_tables_fail() {
    let mut b = fixture(&[]);
    put(&mut b, LOAD + 0x1c0, 0x280);
    assert!(irx::load(&b, 0x20000).is_err());
    for magic in [0x41e0_0000, 0x41c0_0000] {
        let mut b = fixture(&[]);
        put(&mut b, LOAD + 0x17c, magic);
        assert!(irx::load(&b, 0x20000).is_err());
    }
    let mut b = fixture(&[]);
    put(&mut b, LOAD + 0x40, 0x41e0_0000);
    put(&mut b, LOAD + 0x54, 0x03e0_0008);
    put(&mut b, LOAD + 0x58, 0x3400_0004); // ORI, not the SDK ADDIU ordinal stub.
    assert!(irx::load(&b, 0x20000).is_err());
    let mut b = fixture(&[]);
    put(&mut b, LOAD + 0x40, 0x41c0_0000);
    put(&mut b, LOAD + 0x54, 0x1000);
    assert!(irx::load(&b, 0x20000).is_err());
}
