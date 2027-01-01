use xbox::xiso::{DiscError, Entry, MAGIC, MAX_DIRECTORY_BYTES, SECTOR_SIZE, SectorReader, Volume};

const ROOT: u32 = 40;
const FILE_SECTOR: u32 = 48;

struct Image {
    bytes: Vec<u8>,
    reads: usize,
}

impl SectorReader for Image {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&mut self, offset: u64, data: &mut [u8]) -> Result<(), DiscError> {
        self.reads += 1;
        let start = usize::try_from(offset).map_err(|_| DiscError::OutOfBounds)?;
        let end = start
            .checked_add(data.len())
            .ok_or(DiscError::OutOfBounds)?;
        data.copy_from_slice(self.bytes.get(start..end).ok_or(DiscError::OutOfBounds)?);
        Ok(())
    }
}

fn put_u16(data: &mut [u8], offset: usize, value: u16) {
    data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn image(base: usize) -> Image {
    let mut bytes = vec![0; base + 64 * SECTOR_SIZE as usize];
    let descriptor = &mut bytes[base + 0x10000..base + 0x10800];
    descriptor[..20].copy_from_slice(MAGIC);
    descriptor[0x7ec..].copy_from_slice(MAGIC);
    put_u32(descriptor, 20, ROOT);
    put_u32(descriptor, 24, 2048);
    bytes[base + ROOT as usize * 2048..base + (ROOT as usize + 1) * 2048].fill(0xff);
    Image { bytes, reads: 0 }
}

#[allow(clippy::too_many_arguments)]
fn node(
    image: &mut Image,
    base: usize,
    table_sector: u32,
    offset: usize,
    left: u16,
    right: u16,
    name: &[u8],
    sector: u32,
    size: u32,
    attributes: u8,
) {
    let start = base + table_sector as usize * 2048 + offset;
    let data = &mut image.bytes[start..start + 14 + name.len()];
    put_u16(data, 0, left);
    put_u16(data, 2, right);
    put_u32(data, 4, sector);
    put_u32(data, 8, size);
    data[12] = attributes;
    data[13] = name.len() as u8;
    data[14..].copy_from_slice(name);
}

fn single_file(base: usize) -> Image {
    let mut disc = image(base);
    node(
        &mut disc,
        base,
        ROOT,
        0,
        0,
        0,
        b"default.xbe",
        FILE_SECTOR,
        4,
        0x20,
    );
    let offset = base + FILE_SECTOR as usize * 2048;
    disc.bytes[offset..offset + 4].copy_from_slice(b"XBEH");
    disc
}

#[test]
fn reads_default_xbe_with_case_insensitive_lookup() {
    let mut disc = single_file(0);
    let volume = Volume::open(&mut disc, 0).unwrap();
    let file = volume.lookup(&mut disc, "DEFAULT.XBE").unwrap();
    assert_eq!(
        (file.sector, file.size, file.attributes),
        (FILE_SECTOR, 4, 0x20)
    );
    assert_eq!(volume.read_file(&mut disc, &file, 4).unwrap(), b"XBEH");
}

#[test]
fn partition_base_applies_to_descriptor_directories_and_file_data() {
    let base = 3 * 2048;
    let mut disc = single_file(base);
    assert!(Volume::open(&mut disc, 0).is_err());
    let volume = Volume::open(&mut disc, base as u64).unwrap();
    let file = volume.lookup(&mut disc, "\\default.xbe").unwrap();
    assert_eq!(volume.read_file(&mut disc, &file, 4).unwrap(), b"XBEH");
}

#[test]
fn follows_dword_child_links_and_nested_directories() {
    let mut disc = image(0);
    node(&mut disc, 0, ROOT, 0, 8, 16, b"media", 42, 2048, 0x10);
    node(
        &mut disc,
        0,
        ROOT,
        32,
        0,
        0,
        b"default.xbe",
        FILE_SECTOR,
        4,
        0x20,
    );
    node(&mut disc, 0, ROOT, 64, 0, 0, b"z.bin", 50, 2, 0x20);
    disc.bytes[42 * 2048..43 * 2048].fill(0xff);
    node(&mut disc, 0, 42, 0, 0, 0, b"texture.bin", 51, 3, 0x20);
    disc.bytes[51 * 2048..51 * 2048 + 3].copy_from_slice(&[9, 8, 7]);
    let volume = Volume::open(&mut disc, 0).unwrap();
    let entries = volume.read_dir(&mut disc, &volume.root()).unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["default.xbe", "media", "z.bin"]
    );
    let file = volume.lookup(&mut disc, "MEDIA\\TEXTURE.BIN").unwrap();
    assert_eq!(volume.read_file(&mut disc, &file, 3).unwrap(), [9, 8, 7]);
}

#[test]
fn accepts_used_directory_size_without_sector_rounding() {
    let mut disc = single_file(0);
    put_u32(&mut disc.bytes, 0x10000 + 24, 25);
    let volume = Volume::open(&mut disc, 0).unwrap();
    assert_eq!(volume.lookup(&mut disc, "default.xbe").unwrap().size, 4);
}

#[test]
fn descriptor_requires_both_magic_strings() {
    for position in [0x10000, 0x10000 + 0x7ec] {
        let mut disc = image(0);
        disc.bytes[position] ^= 1;
        assert!(matches!(
            Volume::open(&mut disc, 0),
            Err(DiscError::Invalid(_))
        ));
    }
}

#[test]
fn rejects_truncated_descriptor_and_overflowing_partition() {
    let mut disc = image(0);
    disc.bytes.truncate(0x107ff);
    assert_eq!(Volume::open(&mut disc, 0), Err(DiscError::OutOfBounds));
    assert_eq!(
        Volume::open(&mut disc, u64::MAX - 2047),
        Err(DiscError::OutOfBounds)
    );
}

#[test]
fn checks_root_extent_and_allocation_cap_before_reading_it() {
    let mut disc = image(0);
    put_u32(&mut disc.bytes, 0x10000 + 20, 63);
    put_u32(&mut disc.bytes, 0x10000 + 24, 2049);
    assert_eq!(Volume::open(&mut disc, 0), Err(DiscError::OutOfBounds));
    put_u32(&mut disc.bytes, 0x10000 + 24, MAX_DIRECTORY_BYTES + 1);
    assert_eq!(Volume::open(&mut disc, 0), Err(DiscError::LimitExceeded));
    assert_eq!(disc.reads, 2);
}

#[test]
fn empty_directory_and_empty_file_do_not_read_data() {
    let mut disc = image(0);
    put_u32(&mut disc.bytes, 0x10000 + 20, 0);
    put_u32(&mut disc.bytes, 0x10000 + 24, 0);
    let volume = Volume::open(&mut disc, 0).unwrap();
    assert!(
        volume
            .read_dir(&mut disc, &volume.root())
            .unwrap()
            .is_empty()
    );
    let entry = Entry {
        name: "empty".into(),
        sector: 0,
        size: 0,
        attributes: 0x20,
    };
    assert!(volume.read_file(&mut disc, &entry, 0).unwrap().is_empty());
    assert_eq!(disc.reads, 1);
}

#[test]
fn recognizes_ff_padded_empty_table() {
    let mut disc = image(0);
    let volume = Volume::open(&mut disc, 0).unwrap();
    assert!(
        volume
            .read_dir(&mut disc, &volume.root())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn rejects_directory_tree_cycles_and_aliased_children() {
    for (left, right) in [(0, 8), (8, 8)] {
        let mut disc = image(0);
        node(&mut disc, 0, ROOT, 0, left, right, b"a", 48, 0, 0x20);
        let child = if left == 0 { 8 } else { 0 };
        node(&mut disc, 0, ROOT, 32, 0, child, b"b", 48, 0, 0x20);
        let volume = Volume::open(&mut disc, 0).unwrap();
        assert!(matches!(
            volume.read_dir(&mut disc, &volume.root()),
            Err(DiscError::Invalid(_))
        ));
    }
}

#[test]
fn rejects_duplicate_names_differing_only_in_case() {
    let mut disc = image(0);
    node(
        &mut disc,
        0,
        ROOT,
        0,
        0,
        8,
        b"default.xbe",
        FILE_SECTOR,
        4,
        0x20,
    );
    node(
        &mut disc,
        0,
        ROOT,
        32,
        0,
        0,
        b"DEFAULT.XBE",
        FILE_SECTOR,
        4,
        0x20,
    );
    let volume = Volume::open(&mut disc, 0).unwrap();
    assert!(matches!(
        volume.lookup(&mut disc, "default.xbe"),
        Err(DiscError::Invalid(_))
    ));
}

#[test]
fn rejects_child_links_and_names_past_directory_end() {
    let mut disc = single_file(0);
    put_u16(&mut disc.bytes, ROOT as usize * 2048, 512);
    let volume = Volume::open(&mut disc, 0).unwrap();
    assert!(matches!(
        volume.lookup(&mut disc, "default.xbe"),
        Err(DiscError::Invalid(_))
    ));
    put_u16(&mut disc.bytes, ROOT as usize * 2048, 0);
    put_u32(&mut disc.bytes, 0x10000 + 24, 20);
    let volume = Volume::open(&mut disc, 0).unwrap();
    assert!(matches!(
        volume.lookup(&mut disc, "default.xbe"),
        Err(DiscError::Invalid(_))
    ));
}

#[test]
fn rejects_out_of_image_file_extent_and_read_size_limit() {
    let mut disc = single_file(0);
    let volume = Volume::open(&mut disc, 0).unwrap();
    let file = volume.lookup(&mut disc, "default.xbe").unwrap();
    let reads = disc.reads;
    assert_eq!(
        volume.read_file(&mut disc, &file, 3),
        Err(DiscError::LimitExceeded)
    );
    assert_eq!(disc.reads, reads);
    put_u32(&mut disc.bytes, ROOT as usize * 2048 + 4, u32::MAX);
    assert_eq!(
        volume.lookup(&mut disc, "default.xbe"),
        Err(DiscError::OutOfBounds)
    );
}

#[test]
fn rejects_path_traversal_and_directory_as_file() {
    let mut disc = single_file(0);
    let volume = Volume::open(&mut disc, 0).unwrap();
    for path in [
        "",
        "/",
        "../default.xbe",
        "./default.xbe",
        "C:\\default.xbe",
        "a\0b",
    ] {
        assert!(
            matches!(volume.lookup(&mut disc, path), Err(DiscError::Invalid(_))),
            "{path:?}"
        );
    }
    assert!(matches!(
        volume.read_file(&mut disc, &volume.root(), 4096),
        Err(DiscError::Invalid(_))
    ));
    assert!(matches!(
        volume.lookup(&mut disc, "default.xbe/file"),
        Err(DiscError::Invalid(_))
    ));
    assert_eq!(
        volume.lookup(&mut disc, "missing.xbe"),
        Err(DiscError::NotFound)
    );
}

#[test]
fn rejects_directory_path_cycles_and_excessive_paths() {
    let mut disc = image(0);
    node(&mut disc, 0, ROOT, 0, 0, 0, b"loop", ROOT, 2048, 0x10);
    let volume = Volume::open(&mut disc, 0).unwrap();
    assert!(matches!(
        volume.lookup(&mut disc, "loop/loop"),
        Err(DiscError::Invalid(_))
    ));
    assert_eq!(
        volume.lookup(&mut disc, &"a".repeat(4097)),
        Err(DiscError::LimitExceeded)
    );
    assert_eq!(
        volume.lookup(&mut disc, &vec!["a"; 65].join("/")),
        Err(DiscError::LimitExceeded)
    );
}

#[test]
fn rejects_embedded_path_names_on_disc() {
    for name in [b"../bad".as_slice(), b"..", b"a\\b", b"a\0b"] {
        let mut disc = image(0);
        node(&mut disc, 0, ROOT, 0, 0, 0, name, FILE_SECTOR, 0, 0x20);
        let volume = Volume::open(&mut disc, 0).unwrap();
        assert!(matches!(
            volume.read_dir(&mut disc, &volume.root()),
            Err(DiscError::Invalid(_))
        ));
    }
}

#[test]
fn propagates_host_errors() {
    struct Fails;
    impl SectorReader for Fails {
        fn len(&self) -> u64 {
            0x20000
        }
        fn read_at(&mut self, _: u64, _: &mut [u8]) -> Result<(), DiscError> {
            Err(DiscError::Io("injected".into()))
        }
    }
    assert_eq!(
        Volume::open(&mut Fails, 0),
        Err(DiscError::Io("injected".into()))
    );
}
