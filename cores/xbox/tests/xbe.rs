use xbox::xbe::{self, Kind, LoadError};

const BASE: u32 = 0x10000;
const ENTRY: u32 = BASE + 0x1000;
const DATA: u32 = BASE + 0x2000;
const RETAIL_ENTRY: u32 = 0xa8fc_57ab;
const RETAIL_THUNK: u32 = 0x5b6d_40b6;
const DEBUG_ENTRY: u32 = 0x9485_9d4b;
const DEBUG_THUNK: u32 = 0xefb1_f152;

fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn fixture(kind: Kind) -> Vec<u8> {
    let mut bytes = vec![0; 0x1200];
    bytes[..4].copy_from_slice(b"XBEH");
    for (at, value) in [
        (0x104, BASE),
        (0x108, 0x1000),
        (0x10c, 0x4000),
        (0x110, 0x178),
        (0x118, BASE + 0x400),
        (0x11c, 2),
        (0x120, BASE + 0x200),
        (0x12c, BASE + 0x600),
        (0x130, 0x10000),
        (0x200, 6),
        (0x204, ENTRY),
        (0x208, 0x100),
        (0x20c, 0x1000),
        (0x210, 0x80),
        (0x214, BASE + 0x300),
        (0x238, 3),
        (0x23c, DATA),
        (0x240, 0x200),
        (0x244, 0x1100),
        (0x248, 0x100),
        (0x24c, BASE + 0x320),
        (0x400, 0x1d0),
        (0x408, 0x5443000d),
        (0x4a0, 4),
        (0x600, DATA + 0x40),
        (0x604, DATA + 0x48),
        (0x608, DATA + 0x1f0),
        (0x60c, DATA + 0x20),
        (0x610, 16),
        (0x614, 0x10),
        (0x1100, 0x80000008),
        (0x1104, 0x800000ff),
        (0x1108, 0),
        (0x1120, ENTRY + 4),
        (0x1124, 0),
    ] {
        put(&mut bytes, at, value);
    }
    bytes[0x300..0x306].copy_from_slice(b".text\0");
    bytes[0x320..0x326].copy_from_slice(b".data\0");
    for (n, unit) in "Synthetic Xbox 🌍".encode_utf16().enumerate() {
        bytes[0x40c + n * 2..0x40e + n * 2].copy_from_slice(&unit.to_le_bytes());
    }
    bytes[0x1000] = 0xc3;
    bytes[0x1140..0x1148].copy_from_slice(b"TLSbytes");
    let (entry_key, thunk_key) = match kind {
        Kind::Retail => (RETAIL_ENTRY, RETAIL_THUNK),
        Kind::Debug => (DEBUG_ENTRY, DEBUG_THUNK),
    };
    put(&mut bytes, 0x128, ENTRY ^ entry_key);
    put(&mut bytes, 0x158, DATA ^ thunk_key);
    bytes
}

#[test]
fn retail_and_debug_decode_with_matching_keys_and_preserve_metadata() {
    for kind in [Kind::Retail, Kind::Debug] {
        let bytes = fixture(kind);
        let image = xbe::parse(&bytes).unwrap();
        assert_eq!(image.kind, kind);
        assert_eq!(
            (image.base, image.header_size, image.image_size),
            (BASE, 0x1000, 0x4000)
        );
        assert_eq!(
            (image.entry, image.stack_size, image.kernel_thunk),
            (ENTRY, 0x10000, DATA)
        );
        assert_eq!(image.kernel_imports, [8, 255]);
        assert_eq!(image.sections[0].name, ".text");
        assert_eq!(
            (image.sections[1].virtual_size, image.sections[1].raw_size),
            (0x200, 0x100)
        );
        let certificate = image.certificate.as_ref().unwrap();
        assert_eq!(certificate.title_id, 0x5443000d);
        assert_eq!(certificate.title_name, "Synthetic Xbox 🌍");
        assert_eq!(certificate.region, 4);
        let tls = image.tls.as_ref().unwrap();
        assert_eq!(tls.raw_data_start, DATA + 0x40);
        assert_eq!(tls.raw_data_end, DATA + 0x48);
        assert_eq!(tls.zero_fill_size, 16);
        assert_eq!(tls.index_address, DATA + 0x1f0); // Index may live in BSS.
        assert_eq!(tls.callbacks, [ENTRY + 4]);
        assert_eq!(image.raw_bytes(&bytes, ENTRY, 1).unwrap(), [0xc3]);
        assert_eq!(
            image.raw_bytes(&bytes, DATA + 0x40, 8).unwrap(),
            b"TLSbytes"
        );
        assert!(image.raw_bytes(&bytes, DATA + 0x100, 1).is_err());
        assert!(image.raw_bytes(&bytes, DATA + 0xfc, 8).is_err());
        assert!(image.raw_bytes(&bytes, BASE + 0x1800, 1).is_err());
    }
}

#[test]
fn every_truncation_is_rejected_without_panicking() {
    let bytes = fixture(Kind::Retail);
    for len in 0..bytes.len() {
        assert!(
            xbe::parse(&bytes[..len]).is_err(),
            "accepted truncation at {len:x}"
        );
    }
    assert!(xbe::parse(&bytes).is_ok());
}

#[test]
fn invalid_layouts_ranges_and_overflows_are_rejected() {
    for (at, value) in [
        (0x104, 0),
        (0x104, BASE + 1),
        (0x104, 0xfffff000),
        (0x108, 0x100),
        (0x108, 0x5000),
        (0x110, 0x177),
        (0x110, 0x1001),
        (0x10c, 64 << 20),
        (0x10c, u32::MAX),
        (0x11c, 0),
        (0x11c, u32::MAX),
        (0x120, BASE + 0xfc0),
        (0x120, BASE - 1),
        (0x130, (64 << 20) + 1),
        (0x204, u32::MAX - 8),
        (0x204, BASE),
        (0x208, 0),
        (0x208, u32::MAX),
        (0x210, 0x101),
        (0x20c, 0xfff),
        (0x20c, u32::MAX - 4),
        (0x23c, ENTRY + 0x80),
        (0x214, BASE + 0x1800),
        (0x118, BASE + 0xfff),
        (0x400, 0x1cf),
        (0x400, u32::MAX),
    ] {
        let mut bytes = fixture(Kind::Retail);
        put(&mut bytes, at, value);
        assert!(xbe::parse(&bytes).is_err(), "accepted {at:x} = {value:x}");
    }
    let mut bytes = fixture(Kind::Retail);
    bytes[0] = b'Y';
    assert_eq!(xbe::parse(&bytes), Err(LoadError::BadMagic));
}

#[test]
fn entry_must_be_in_initialized_executable_bytes_and_build_keys_must_match() {
    for entry in [BASE, ENTRY + 0x80, DATA, BASE + 0x1800] {
        let mut bytes = fixture(Kind::Retail);
        put(&mut bytes, 0x128, entry ^ RETAIL_ENTRY);
        assert!(xbe::parse(&bytes).is_err());
    }
    let mut bytes = fixture(Kind::Retail);
    put(&mut bytes, 0x158, DATA ^ DEBUG_THUNK);
    assert!(xbe::parse(&bytes).is_err());
    put(&mut bytes, 0x158, (DATA + 1) ^ RETAIL_THUNK);
    assert!(xbe::parse(&bytes).is_err());
}

#[test]
fn import_ordinals_and_terminators_are_validated_before_loading() {
    for ordinal in [8, 0x80000000, 0x80000200, 0xc0000008, u32::MAX] {
        let mut bytes = fixture(Kind::Retail);
        put(&mut bytes, 0x1100, ordinal);
        assert!(xbe::parse(&bytes).is_err(), "accepted import {ordinal:x}");
    }
    let mut bytes = fixture(Kind::Retail);
    for word in bytes[0x1100..].chunks_exact_mut(4) {
        word.copy_from_slice(&0x80000008u32.to_le_bytes());
    }
    assert!(xbe::parse(&bytes).is_err()); // No implicit BSS terminator.
    put(&mut bytes, 0x158, (DATA + 0x100) ^ RETAIL_THUNK);
    assert!(xbe::parse(&bytes).is_err()); // Table itself in BSS.
}

#[test]
fn tls_cannot_reference_gaps_bss_data_reversed_ranges_or_bad_callbacks() {
    for (at, value) in [
        (0x12c, DATA + 0xf0),
        (0x12c, BASE + 0x1800),
        (0x600, DATA + 0x49),
        (0x604, DATA + 0x101),
        (0x608, 0),
        (0x608, DATA + 0x1fe),
        (0x608, BASE + 0x1800),
        (0x610, u32::MAX),
        (0x60c, DATA + 1),
        (0x1120, DATA),
        (0x1120, ENTRY + 0x80),
    ] {
        let mut bytes = fixture(Kind::Retail);
        put(&mut bytes, at, value);
        assert!(
            xbe::parse(&bytes).is_err(),
            "accepted TLS {at:x} = {value:x}"
        );
    }
}

#[test]
fn names_are_bounded_and_certificate_unicode_is_checked() {
    let mut bytes = fixture(Kind::Retail);
    bytes[0x300..0x400].fill(b'x');
    assert!(xbe::parse(&bytes).is_err());
    let mut bytes = fixture(Kind::Retail);
    bytes[0x300] = 0xff;
    assert!(xbe::parse(&bytes).is_err());
    let mut bytes = fixture(Kind::Retail);
    bytes[0x40c..0x40e].copy_from_slice(&0xd800u16.to_le_bytes());
    assert!(xbe::parse(&bytes).is_err());
}

#[test]
fn optional_metadata_empty_imports_and_bss_sections_are_supported() {
    let mut bytes = fixture(Kind::Retail);
    put(&mut bytes, 0x118, 0);
    put(&mut bytes, 0x12c, 0);
    put(&mut bytes, 0x158, RETAIL_THUNK); // Encoded NULL thunk address.
    put(&mut bytes, 0x248, 0); // A fully zero-filled data section.
    // There are no raw bytes: the raw offset has no file referent and must
    // never be sliced by the host loader, even for a zero-length copy.
    put(&mut bytes, 0x244, u32::MAX);
    let image = xbe::parse(&bytes).unwrap();
    assert!(image.certificate.is_none());
    assert!(image.tls.is_none());
    assert!(image.kernel_imports.is_empty());
    assert_eq!(image.kernel_thunk, 0);
    assert_eq!(image.sections[1].raw_offset, u32::MAX);
}

#[test]
fn parser_does_not_claim_to_authenticate_signatures_or_section_digests() {
    let original = fixture(Kind::Retail);
    let mut bytes = original.clone();
    bytes[4..0x104].fill(0xa5);
    bytes[0x224..0x238].fill(0x5a);
    assert_eq!(xbe::parse(&bytes).unwrap(), xbe::parse(&original).unwrap());
}
