use psp::host::iso;

use iso::{InputError, read_boot_program, read_program};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

#[path = "common/iso_image.rs"]
mod iso_image;
use iso_image::*;

#[test]
fn standalone_programs_pass_through_with_their_source_kind() {
    for (bytes, label) in [
        (b"\x7fELFdata".as_slice(), "ELF"),
        (b"\0PBPdata".as_slice(), "PBP"),
        (b"~PSPencrypted".as_slice(), "~PSP"),
        (b"~SCEencrypted".as_slice(), "~SCE"),
    ] {
        let result = read_program(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(result.bytes, bytes);
        assert_eq!(result.source, label);
        assert!(matches!(
            read_boot_program(&mut Cursor::new(bytes)),
            Err(InputError::Unsupported(_))
        ));
    }
}

#[test]
fn extracts_case_insensitive_versioned_psp_executable_path() {
    let payload = b"\x7fELFtiny independent fixture";
    let result = read_program(&mut Cursor::new(image(payload, None))).unwrap();
    assert_eq!(result.bytes, payload);
    assert_eq!(result.source, "PSP_GAME/SYSDIR/EBOOT.BIN");
}

#[test]
fn metadata_index_exposes_checked_assets_for_the_host_filesystem() {
    let mut input = Cursor::new(image(b"\x7fELFindex", None));
    let index = iso::IsoIndex::open(&mut input).unwrap();
    let entry = index
        .lookup(&mut input, "/psp_game/sysdir/EBOOT.BIN;1")
        .unwrap()
        .unwrap();
    assert_eq!(
        (entry.offset, entry.size, entry.is_directory),
        ((EBOOT * BLOCK) as u64, 9, false)
    );
    let list = index.list(&mut input, "/PSP_GAME/SYSDIR").unwrap().unwrap();
    assert_eq!(list[0].0, "eboot.bin");
    assert!(index.lookup(&mut input, "/../../host/path").is_err());
}

#[test]
fn raw_extents_respect_the_declared_volume_even_with_extra_host_bytes() {
    let mut bytes = image(b"\x7fELFindex", None);
    bytes.resize(80 * BLOCK, 0xa5);
    let index = iso::IsoIndex::open(&mut Cursor::new(bytes)).unwrap();
    let last = index.raw_extent(63, BLOCK as u32).unwrap();
    assert_eq!(
        (last.offset, last.size),
        ((63 * BLOCK) as u64, BLOCK as u64)
    );
    assert!(!last.is_directory);
    for (sector, size) in [
        (63, BLOCK as u32 + 1),
        (64, 1),
        (u32::MAX, 1),
        (1, u32::MAX),
    ] {
        assert!(index.raw_extent(sector, size).is_none());
    }
}

#[test]
fn psp_umd_file_structure_version_two_uses_the_same_checked_layout() {
    let mut bytes = image(b"\x7fELFsynthetic PSP UMD program", None);
    // Exact four-byte PVD metadata pattern at offsets 880..884 observed on
    // 19 of 20 real PSP ISO images, including FFII, Killzone and Patapon.
    bytes[16 * BLOCK + 880..16 * BLOCK + 884].copy_from_slice(&[0, 2, 0, b'U']);
    let result = read_program(&mut Cursor::new(bytes)).unwrap();
    assert_eq!(result.bytes, b"\x7fELFsynthetic PSP UMD program");
    assert_eq!(result.source, "PSP_GAME/SYSDIR/EBOOT.BIN");
}

#[test]
fn encrypted_eboot_stays_default_and_boot_requires_explicit_selection() {
    let bytes = image(b"~PSPencrypted EBOOT", Some(b"\x7fELFplaintext BOOT"));
    let default = read_program(&mut Cursor::new(&bytes)).unwrap();
    assert_eq!(default.bytes, b"~PSPencrypted EBOOT");
    assert_eq!(default.source, "PSP_GAME/SYSDIR/EBOOT.BIN");
    let boot = read_boot_program(&mut Cursor::new(&bytes)).unwrap();
    assert_eq!(boot.bytes, b"\x7fELFplaintext BOOT");
    assert_eq!(boot.source, "PSP_GAME/SYSDIR/BOOT.BIN");
}

#[test]
fn default_falls_back_only_when_eboot_is_absent() {
    let mut bytes = image(b"~PSPencrypted EBOOT", Some(b"\x7fELFboot"));
    directory(&mut bytes, SYSDIR, &[record(b"BOOT.BIN;1", BOOT, 8, false)]);
    let result = read_program(&mut Cursor::new(bytes)).unwrap();
    assert_eq!(result.bytes, b"\x7fELFboot");
    assert_eq!(result.source, "PSP_GAME/SYSDIR/BOOT.BIN");
    assert!(matches!(
        read_boot_program(&mut Cursor::new(image(b"~PSPonly EBOOT", None))),
        Err(InputError::Invalid(_))
    ));
}

#[test]
fn skips_boot_and_supplementary_descriptors_before_terminator() {
    let mut bytes = image(b"\x7fELFok", None);
    let pvd = bytes[16 * BLOCK..17 * BLOCK].to_vec();
    let terminator = bytes[17 * BLOCK..18 * BLOCK].to_vec();
    bytes[16 * BLOCK] = 0; // Boot descriptor with the existing CD001 header.
    bytes[17 * BLOCK..18 * BLOCK].copy_from_slice(&pvd);
    bytes[18 * BLOCK..19 * BLOCK].copy_from_slice(&pvd);
    bytes[18 * BLOCK] = 2;
    bytes[19 * BLOCK..20 * BLOCK].copy_from_slice(&terminator);
    assert_eq!(
        read_program(&mut Cursor::new(bytes)).unwrap().bytes,
        b"\x7fELFok"
    );
}

#[test]
fn validates_iso_signatures_descriptor_versions_and_termination() {
    for (offset, value) in [
        (16 * BLOCK + 1, b'X'),
        (16 * BLOCK + 6, 2),
        (17 * BLOCK + 6, 2),
        (17 * BLOCK, 4),
    ] {
        let mut bytes = image(b"\x7fELFok", None);
        bytes[offset] = value;
        assert!(
            matches!(
                read_program(&mut Cursor::new(bytes)),
                Err(InputError::Invalid(_))
            ),
            "offset {offset}"
        );
    }
    let mut bytes = image(b"\x7fELFok", None);
    bytes[16 * BLOCK] = 255;
    assert!(matches!(
        read_program(&mut Cursor::new(bytes)),
        Err(InputError::Invalid(_))
    ));
}

#[test]
fn rejects_truncated_images_and_out_of_volume_extents() {
    let original = image(b"\x7fELFok", None);
    for length in [0, 3, 16 * BLOCK, 17 * BLOCK + 20, original.len() - 1] {
        assert!(
            matches!(
                read_program(&mut Cursor::new(&original[..length])),
                Err(InputError::Invalid(_))
            ),
            "length {length}"
        );
    }
    for sector in [64, u32::MAX] {
        let mut bytes = original.clone();
        both32(&mut bytes[SYSDIR * BLOCK + 2..SYSDIR * BLOCK + 10], sector);
        assert!(matches!(
            read_program(&mut Cursor::new(bytes)),
            Err(InputError::Invalid(_))
        ));
    }
    let mut bytes = original;
    both32(
        &mut bytes[SYSDIR * BLOCK + 10..SYSDIR * BLOCK + 18],
        u32::MAX,
    );
    assert!(matches!(
        read_program(&mut Cursor::new(bytes)),
        Err(InputError::Invalid(_))
    ));
}

#[test]
fn validates_both_endian_copies_and_block_size() {
    for offset in [
        16 * BLOCK + 84,
        16 * BLOCK + 130,
        16 * BLOCK + 162,
        SYSDIR * BLOCK + 14,
        SYSDIR * BLOCK + 30,
    ] {
        let mut bytes = image(b"\x7fELFok", None);
        bytes[offset] ^= 1;
        assert!(
            matches!(
                read_program(&mut Cursor::new(bytes)),
                Err(InputError::Invalid(_))
            ),
            "offset {offset}"
        );
    }
    let mut bytes = image(b"\x7fELFok", None);
    both16(&mut bytes[16 * BLOCK + 128..16 * BLOCK + 132], 4096);
    assert!(matches!(
        read_program(&mut Cursor::new(bytes)),
        Err(InputError::Unsupported(_))
    ));
    for version in [0, 3, 255] {
        let mut bytes = image(b"\x7fELFok", None);
        bytes[16 * BLOCK + 881] = version;
        assert!(matches!(
            read_program(&mut Cursor::new(bytes)),
            Err(InputError::Unsupported(_))
        ));
    }
}

#[test]
fn rejects_malformed_directory_record_widths_names_and_padding() {
    for (offset, value) in [
        (SYSDIR * BLOCK, 1),
        (SYSDIR * BLOCK, 35),
        (SYSDIR * BLOCK + 32, 0),
        (SYSDIR * BLOCK + 32, 250),
        (16 * BLOCK + 156, 33),
        (16 * BLOCK + 181, 0),
    ] {
        let mut bytes = image(b"\x7fELFok", None);
        bytes[offset] = value;
        assert!(
            matches!(
                read_program(&mut Cursor::new(bytes)),
                Err(InputError::Invalid(_))
            ),
            "offset {offset}"
        );
    }
    let mut bytes = image(b"\x7fELFok", None);
    bytes[SYSDIR * BLOCK + 200] = 1;
    assert!(matches!(
        read_program(&mut Cursor::new(bytes)),
        Err(InputError::Invalid(_))
    ));
}

#[test]
fn rejects_records_that_cross_a_sector_boundary() {
    let mut bytes = image(b"\x7fELFok", None);
    bytes[SYSDIR * BLOCK..(SYSDIR + 1) * BLOCK].fill(0);
    let mut filler = record(&[0], ROOT, BLOCK, true);
    filler.resize(254, 0);
    filler[0] = 254;
    for index in 0..8 {
        let offset = SYSDIR * BLOCK + index * 254;
        bytes[offset..offset + 254].copy_from_slice(&filler);
    }
    let offset = SYSDIR * BLOCK + 8 * 254;
    bytes[offset..offset + 34].copy_from_slice(&record(&[0], ROOT, BLOCK, true));
    assert!(matches!(
        read_program(&mut Cursor::new(bytes)),
        Err(InputError::Invalid(_))
    ));
}

#[test]
fn explicitly_rejects_interleaved_multiextent_and_extended_attribute_files() {
    for (field, value) in [(1, 1), (25, 0x80), (26, 1), (27, 1)] {
        let mut bytes = image(b"\x7fELFok", None);
        bytes[SYSDIR * BLOCK + field] = value;
        assert!(matches!(
            read_program(&mut Cursor::new(bytes)),
            Err(InputError::Unsupported(_))
        ));
    }
}

#[test]
fn rejects_duplicate_paths_and_files_used_as_directories() {
    let mut bytes = image(b"\x7fELFok", None);
    directory(
        &mut bytes,
        SYSDIR,
        &[
            record(b"EBOOT.BIN;1", EBOOT, 6, false),
            record(b"eboot.bin;1", EBOOT, 6, false),
        ],
    );
    assert!(matches!(
        read_program(&mut Cursor::new(bytes)),
        Err(InputError::Invalid(_))
    ));
    let mut bytes = image(b"\x7fELFok", None);
    bytes[ROOT * BLOCK + 25] = 0;
    assert!(matches!(
        read_program(&mut Cursor::new(bytes)),
        Err(InputError::Invalid(_))
    ));
    let mut bytes = image(b"\x7fELFok", None);
    bytes[SYSDIR * BLOCK + 25] = 2;
    assert!(matches!(
        read_program(&mut Cursor::new(bytes)),
        Err(InputError::Invalid(_))
    ));
}

// Models a very large sparse ISO while retaining only its small metadata and
// executable fixture. Any accidental full-image read fails or exceeds the
// checked byte count, without allocating a gigabyte inside the test itself.
struct SparseInput {
    data: Cursor<Vec<u8>>,
    size: u64,
    bytes_read: usize,
}

impl Read for SparseInput {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = self.data.read(output)?;
        self.bytes_read += count;
        Ok(count)
    }
}

impl Seek for SparseInput {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match position {
            SeekFrom::End(delta) => {
                let offset = self
                    .size
                    .checked_add_signed(delta)
                    .ok_or_else(|| io::Error::other("invalid sparse seek"))?;
                self.data.set_position(offset);
                Ok(offset)
            }
            other => self.data.seek(other),
        }
    }
}

fn sparse_image() -> SparseInput {
    let mut bytes = image(b"\x7fELFsmall", None);
    both32(&mut bytes[16 * BLOCK + 80..16 * BLOCK + 88], 900_000);
    SparseInput {
        data: Cursor::new(bytes),
        size: 900_000 * BLOCK as u64,
        bytes_read: 0,
    }
}

#[test]
fn large_isos_read_only_path_metadata_and_executable_bytes() {
    let mut input = sparse_image();
    directory(
        input.data.get_mut(),
        ROOT,
        &[
            record(b"PSP_GAME", GAME, BLOCK, true),
            record(b"UNREAD_ASSET.DAT;1", 100, 1024 * 1024 * 1024, false),
        ],
    );
    let result = read_program(&mut input).unwrap();
    assert_eq!(result.bytes, b"\x7fELFsmall");
    assert!(
        input.bytes_read < 11 * 1024,
        "read {} bytes",
        input.bytes_read
    );
}

#[test]
fn rejects_oversized_programs_and_directories_before_reading_their_data() {
    let mut input = sparse_image();
    both32(
        &mut input.data.get_mut()[SYSDIR * BLOCK + 10..SYSDIR * BLOCK + 18],
        64 * 1024 * 1024 + 1,
    );
    assert!(matches!(
        read_program(&mut input),
        Err(InputError::Unsupported(_))
    ));
    assert!(input.bytes_read < 11 * 1024);
    let mut input = sparse_image();
    both32(
        &mut input.data.get_mut()[16 * BLOCK + 166..16 * BLOCK + 174],
        1024 * 1024 + 1,
    );
    assert!(matches!(
        read_program(&mut input),
        Err(InputError::Unsupported(_))
    ));
    assert!(input.bytes_read < 5 * 1024);
    let mut input = SparseInput {
        data: Cursor::new(b"\x7fELF".to_vec()),
        size: 64 * 1024 * 1024 + 1,
        bytes_read: 0,
    };
    assert!(matches!(
        read_program(&mut input),
        Err(InputError::Unsupported(_))
    ));
    assert_eq!(input.bytes_read, 4);
}

#[test]
fn compressed_images_are_explicitly_unsupported_and_io_errors_are_preserved() {
    for magic in [b"CISO", b"ZISO"] {
        assert!(matches!(
            read_program(&mut Cursor::new(magic)),
            Err(InputError::Unsupported(_))
        ));
    }
    let mut input = sparse_image();
    input.data.get_mut().truncate(4);
    let error = read_program(&mut input).unwrap_err();
    assert!(matches!(error, InputError::Io(_)));
    assert!(std::error::Error::source(&error).is_some());
    assert!(!error.to_string().is_empty());
}
