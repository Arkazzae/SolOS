use ps2::host::iso::{InputError, read_program};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

const BLOCK: usize = 2048;
const ROOT: usize = 20;
const CONFIG: usize = 21;
const GAME: usize = 22;
const PROGRAM: usize = 23;
const CNF: &[u8] = b"BOOT2 = cdrom0:\\GAME\\SLUS_123.45;1\r\nVER = 1.00\r\nVMODE = NTSC\r\n";

fn both16(bytes: &mut [u8], value: u16) {
    bytes[..2].copy_from_slice(&value.to_le_bytes());
    bytes[2..4].copy_from_slice(&value.to_be_bytes());
}

fn both32(bytes: &mut [u8], value: u32) {
    bytes[..4].copy_from_slice(&value.to_le_bytes());
    bytes[4..8].copy_from_slice(&value.to_be_bytes());
}

fn record(name: &[u8], sector: usize, size: usize, directory: bool) -> Vec<u8> {
    let mut record = vec![0; 33 + name.len() + usize::from(name.len().is_multiple_of(2))];
    record[0] = record.len() as u8;
    both32(&mut record[2..10], sector as u32);
    both32(&mut record[10..18], size as u32);
    record[25] = if directory { 2 } else { 0 };
    both16(&mut record[28..32], 1);
    record[32] = name.len() as u8;
    record[33..33 + name.len()].copy_from_slice(name);
    record
}

fn directory(image: &mut [u8], sector: usize, entries: &[Vec<u8>]) {
    let mut offset = sector * BLOCK;
    image[offset..offset + BLOCK].fill(0);
    for entry in entries {
        image[offset..offset + entry.len()].copy_from_slice(entry);
        offset += entry.len();
    }
}

fn image(config: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut image = vec![0; 64 * BLOCK];
    let pvd = &mut image[16 * BLOCK..17 * BLOCK];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[6] = 1;
    pvd[881] = 1;
    both32(&mut pvd[80..88], 64);
    both16(&mut pvd[120..124], 1);
    both16(&mut pvd[124..128], 1);
    both16(&mut pvd[128..132], BLOCK as u16);
    pvd[156..190].copy_from_slice(&record(&[0], ROOT, BLOCK, true));
    image[17 * BLOCK] = 255;
    image[17 * BLOCK + 1..17 * BLOCK + 6].copy_from_slice(b"CD001");
    image[17 * BLOCK + 6] = 1;
    directory(
        &mut image,
        ROOT,
        &[
            record(b"system.cnf;1", CONFIG, config.len(), false),
            record(b"game", GAME, BLOCK, true),
        ],
    );
    directory(
        &mut image,
        GAME,
        &[record(b"slus_123.45;1", PROGRAM, payload.len(), false)],
    );
    image[CONFIG * BLOCK..CONFIG * BLOCK + config.len()].copy_from_slice(config);
    image[PROGRAM * BLOCK..PROGRAM * BLOCK + payload.len()].copy_from_slice(payload);
    image
}

#[test]
fn loads_standalone_elf_and_versioned_boot2_from_iso() {
    let payload = b"\x7fELFsynthetic standalone program";
    let result = read_program(&mut Cursor::new(payload)).unwrap();
    assert_eq!(result.bytes, payload);
    assert_eq!(result.source, "ELF");
    let result = read_program(&mut Cursor::new(image(CNF, payload))).unwrap();
    assert_eq!(result.bytes, payload);
    assert_eq!(result.source, "GAME/SLUS_123.45;1");
}

#[test]
fn boot2_accepts_common_device_case_and_line_endings() {
    for config in [
        b"boot2=CDROM:\\game\\SLUS_123.45;1\n".as_slice(),
        b"BOOT2 = cdrom0:/game/SLUS_123.45;1\r\n\0\0".as_slice(),
    ] {
        assert_eq!(
            read_program(&mut Cursor::new(image(config, b"\x7fELFx")))
                .unwrap()
                .bytes,
            b"\x7fELFx"
        );
    }
}

#[test]
fn rejects_missing_ambiguous_or_unsafe_boot_configuration() {
    for config in [
        b"BOOT = cdrom0:\\GAME\\SLUS_123.45;1".as_slice(),
        b"BOOT2 = host:/etc/passwd".as_slice(),
        b"BOOT2 = cdrom0:../SLUS_123.45;1".as_slice(),
        b"BOOT2 = cdrom0:\\GAME\\..\\SLUS_123.45;1".as_slice(),
        b"BOOT2 = cdrom0:\\GAME\\\\SLUS_123.45;1".as_slice(),
        b"BOOT2 = cdrom0:\\GAME\\SLUS_123.45;1\nBOOT2 = cdrom0:\\OTHER.ELF".as_slice(),
        b"BOOT2 = cdrom0:\\GAME\\SLUS_123.45;1\0BAD".as_slice(),
        b"BOOT2 = cdrom0:\\GAME\\SLUS_123.45;1\xff".as_slice(),
    ] {
        assert!(
            read_program(&mut Cursor::new(image(config, b"\x7fELFx"))).is_err(),
            "{config:?}"
        );
    }
}

#[test]
fn rejects_missing_non_elf_and_directory_executables() {
    assert!(
        read_program(&mut Cursor::new(image(
            b"BOOT2 = cdrom0:\\MISSING.ELF",
            b"\x7fELFx"
        )))
        .is_err()
    );
    assert!(matches!(
        read_program(&mut Cursor::new(image(CNF, b"not an ELF"))),
        Err(InputError::Unsupported(_))
    ));
    let mut bytes = image(CNF, b"\x7fELFx");
    bytes[GAME * BLOCK + 25] = 2;
    assert!(read_program(&mut Cursor::new(bytes)).is_err());
}

#[test]
fn validates_descriptors_endian_copies_and_extent_bounds() {
    let original = image(CNF, b"\x7fELFx");
    for offset in [
        16 * BLOCK + 1,
        16 * BLOCK + 6,
        17 * BLOCK + 6,
        16 * BLOCK + 84,
        16 * BLOCK + 130,
        GAME * BLOCK + 14,
        GAME * BLOCK + 30,
    ] {
        let mut bytes = original.clone();
        bytes[offset] ^= 1;
        assert!(
            read_program(&mut Cursor::new(bytes)).is_err(),
            "offset {offset}"
        );
    }
    for length in [0, 3, 16 * BLOCK, 17 * BLOCK + 20, original.len() - 1] {
        assert!(read_program(&mut Cursor::new(&original[..length])).is_err());
    }
    let mut bytes = original.clone();
    both32(&mut bytes[GAME * BLOCK + 2..GAME * BLOCK + 10], 64);
    assert!(read_program(&mut Cursor::new(bytes)).is_err());
    let mut bytes = original;
    both32(&mut bytes[GAME * BLOCK + 10..GAME * BLOCK + 18], u32::MAX);
    assert!(read_program(&mut Cursor::new(bytes)).is_err());
}

#[test]
fn rejects_ambiguous_or_unsupported_directory_records() {
    for (field, value) in [
        (0, 1),
        (0, 35),
        (1, 1),
        (25, 0x80),
        (26, 1),
        (27, 1),
        (32, 0),
        (32, 250),
    ] {
        let mut bytes = image(CNF, b"\x7fELFx");
        bytes[GAME * BLOCK + field] = value;
        assert!(
            read_program(&mut Cursor::new(bytes)).is_err(),
            "field {field}"
        );
    }
    let mut bytes = image(CNF, b"\x7fELFx");
    directory(
        &mut bytes,
        GAME,
        &[
            record(b"SLUS_123.45;1", PROGRAM, 5, false),
            record(b"slus_123.45;1", PROGRAM, 5, false),
        ],
    );
    assert!(read_program(&mut Cursor::new(bytes)).is_err());
}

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
    let mut bytes = image(CNF, b"\x7fELFsmall");
    both32(&mut bytes[16 * BLOCK + 80..16 * BLOCK + 88], 3_000_000);
    SparseInput {
        data: Cursor::new(bytes),
        size: 3_000_000 * BLOCK as u64,
        bytes_read: 0,
    }
}

#[test]
fn multi_gigabyte_image_reads_only_metadata_config_and_program() {
    let mut input = sparse_image();
    let result = read_program(&mut input).unwrap();
    assert_eq!(result.bytes, b"\x7fELFsmall");
    assert!(
        input.bytes_read < 11 * 1024,
        "read {} bytes",
        input.bytes_read
    );
}

#[test]
fn rejects_oversized_program_directory_and_configuration_before_reading() {
    for (offset, length) in [
        (GAME * BLOCK + 10, 64 * 1024 * 1024 + 1),
        (16 * BLOCK + 166, 1024 * 1024 + 1),
        (ROOT * BLOCK + 10, 64 * 1024 + 1),
    ] {
        let mut input = sparse_image();
        both32(&mut input.data.get_mut()[offset..offset + 8], length);
        assert!(read_program(&mut input).is_err());
        assert!(input.bytes_read < 11 * 1024);
    }
}
