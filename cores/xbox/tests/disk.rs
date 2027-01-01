use xbox::cpu::{Cpu, EAX, ESP};
use xbox::disk::{self, DISK_SECTORS, Disk, Error, Format};
use xbox::kernel::Kernel;
use xbox::memory::Memory;

#[test]
fn partition_devices_are_named_exactly_without_a_file() {
    assert_eq!(
        disk::raw_device(b"\\Device\\Harddisk0\\partition0"),
        Some(0)
    );
    assert_eq!(
        disk::raw_device(b"\\DEVICE\\HARDDISK0\\PARTITION5"),
        Some(5)
    );
    assert_eq!(disk::raw_device(b"\\Device\\Harddisk0\\Partition5\\"), None);
    assert_eq!(
        disk::raw_device(b"\\Device\\Harddisk0\\Partition1\\TDATA"),
        None
    );
    assert_eq!(disk::raw_device(b"\\Device\\Harddisk0\\Partition6"), None);
    assert_eq!(disk::raw_device(b"\\Device\\Harddisk0\\Partition"), None);
    assert_eq!(disk::raw_device(b"\\Device\\CdRom0"), None);
}

#[test]
fn unwritten_sectors_read_zero_and_partitions_are_windows_onto_one_disk() {
    let mut disk = Disk::new();
    let mut sector = [0xa5; 512];
    disk.read(0, 0x800, &mut sector).unwrap();
    assert_eq!(sector, [0; 512]);
    // Partition3 (cache X) starts at disk sector 0x400, right after the config area.
    let data: Vec<u8> = (0..1024).map(|n| n as u8).collect();
    assert_eq!(disk.write(3, 0x200, &data), Ok(None));
    let mut whole = [0; 1024];
    disk.read(0, 0x400 * 512 + 0x200, &mut whole).unwrap();
    assert_eq!(whole[..], data[..]);
    assert_eq!(disk.resident_bytes(), 4096);
}

#[test]
fn transfers_are_whole_sectors_inside_their_partition() {
    let mut disk = Disk::new();
    let mut out = [0; 512];
    assert_eq!(disk.read(1, 3, &mut out), Err(Error::Misaligned));
    assert_eq!(disk.write(1, 0, &[0; 100]), Err(Error::Misaligned));
    let (_, size) = disk::partition(5).unwrap();
    assert_eq!(size, 0x2ee0_0000);
    assert_eq!(disk.read(5, size - 512, &mut out), Ok(()));
    assert_eq!(disk.read(5, size, &mut out), Err(Error::EndOfPartition));
    assert_eq!(
        disk.write(5, size - 512, &[0; 1024]),
        Err(Error::EndOfPartition)
    );
    assert_eq!(disk.write(6, 0, &[0; 512]), Err(Error::NoSuchPartition(6)));
    assert_eq!(disk.resident_bytes(), 0);
}

#[test]
fn the_raw_budget_is_checked_before_any_byte_changes() {
    let mut disk = Disk::new();
    let chunk = vec![1; disk::MAX_TRANSFER as usize];
    for n in 0..(disk::MAX_RAW_BYTES / chunk.len()) as u64 {
        disk.write(1, n * chunk.len() as u64, &chunk).unwrap();
    }
    let next = disk::MAX_RAW_BYTES as u64;
    assert_eq!(disk.write(1, next, &[2; 512]), Err(Error::LimitExceeded));
    // Rewriting pages already held costs nothing.
    assert_eq!(disk.write(1, 0, &[3; 512]), Ok(None));
    assert_eq!(disk.resident_bytes(), disk::MAX_RAW_BYTES);
}

#[test]
fn a_fatx_superblock_at_a_cache_partition_start_is_a_format() {
    let mut disk = Disk::new();
    let mut superblock = vec![0; 4096];
    superblock[..4].copy_from_slice(b"FATX");
    superblock[4..8].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    superblock[8..12].copy_from_slice(&32u32.to_le_bytes());
    // 750 MB in 16 KiB clusters behind a 4 KiB superblock and a 96 KiB FAT16:
    // 0xbb79 clusters, the total Ninja Gaiden Black reads back after formatting.
    assert_eq!(
        disk.write(5, 0, &superblock),
        Ok(Some(Format {
            partition: 5,
            volume_id: 0x1234_5678,
            sectors_per_cluster: 32,
            clusters: 0xbb79,
        }))
    );
    // Not at a cache partition's start, or not a superblock: plain bytes.
    assert_eq!(disk.write(5, 4096, &superblock), Ok(None));
    assert_eq!(disk.write(1, 0, &superblock), Ok(None));
    superblock[8..12].copy_from_slice(&3u32.to_le_bytes());
    assert_eq!(disk.write(4, 0, &superblock), Ok(None));
}

#[test]
fn geometry_and_partition_information_describe_the_retail_disk() {
    let geometry = disk::geometry();
    assert_eq!(
        u64::from_le_bytes(geometry[..8].try_into().unwrap()),
        DISK_SECTORS
    );
    assert_eq!(
        &geometry[8..],
        &[12, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 2, 0, 0]
    );
    let info = disk::partition_information(5).unwrap();
    assert_eq!(
        u64::from_le_bytes(info[..8].try_into().unwrap()),
        0x5dc8_0000
    );
    assert_eq!(
        u64::from_le_bytes(info[8..16].try_into().unwrap()),
        0x2ee0_0000
    );
    assert_eq!(u32::from_le_bytes(info[20..24].try_into().unwrap()), 5);
    assert_eq!(info[26], 1);
    // Partition1 (E:) is the last on the disk and ends with it.
    let (start, size) = disk::partition(1).unwrap();
    assert_eq!(start + size, DISK_SECTORS * 512);
}

// The kernel bridge, through the stdcall ABI the title uses.

const STACK_TOP: u32 = 0x0400_0000;
const CODE: u32 = 0x10000;
const OUT: u32 = 0x12000;
const HANDLE: u32 = OUT;
const STATUS: u32 = OUT + 0x10;
const ATTRIBUTES: u32 = OUT + 0x20;
const NAME: u32 = OUT + 0x30;
const NAME_BUFFER: u32 = OUT + 0x40;
const OFFSET: u32 = OUT + 0x80;
const BUFFER: u32 = OUT + 0x1000;

fn setup() -> (Kernel, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(CODE, 0x8000).unwrap();
    memory.map_zeroed(STACK_TOP - 0x10000, 0x10000).unwrap();
    let cpu = Cpu::new(CODE, STACK_TOP - 16);
    let kernel = Kernel::new(&mut memory, cpu, STACK_TOP, STACK_TOP - 0x10000).unwrap();
    (kernel, memory)
}

fn call(kernel: &mut Kernel, memory: &mut Memory, ordinal: u32, arguments: &[u32]) -> u32 {
    let before = kernel.cpu.regs[ESP];
    let at = before - (arguments.len() as u32 + 1) * 4;
    memory.write32(at, CODE + 0x400).unwrap();
    for (n, &value) in arguments.iter().enumerate() {
        memory.write32(at + (n as u32 + 1) * 4, value).unwrap();
    }
    kernel.cpu.regs[ESP] = at;
    kernel.cpu.eip = 0x8000_0000 | ordinal;
    kernel.dispatch(ordinal, memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    kernel.cpu.regs[EAX]
}

fn open(kernel: &mut Kernel, memory: &mut Memory, path: &[u8], options: u32) -> u32 {
    memory.write16(NAME, path.len() as u16).unwrap();
    memory.write16(NAME + 2, path.len() as u16).unwrap();
    memory.write32(NAME + 4, NAME_BUFFER).unwrap();
    memory.write_bytes(NAME_BUFFER, path).unwrap();
    memory.write32(ATTRIBUTES, 0).unwrap();
    memory.write32(ATTRIBUTES + 4, NAME).unwrap();
    memory.write32(ATTRIBUTES + 8, 0x40).unwrap();
    let status = call(
        kernel,
        memory,
        202,
        &[HANDLE, 0xc010_0000, ATTRIBUTES, STATUS, 3, options],
    );
    assert_eq!(status, 0, "open {}", String::from_utf8_lossy(path));
    memory.read32(HANDLE).unwrap()
}

fn transfer(
    kernel: &mut Kernel,
    memory: &mut Memory,
    write: bool,
    handle: u32,
    offset: u64,
    length: u32,
) -> u32 {
    memory.write_bytes(OFFSET, &offset.to_le_bytes()).unwrap();
    let ordinal = if write { 236 } else { 219 };
    call(
        kernel,
        memory,
        ordinal,
        &[handle, 0, 0, 0, STATUS, BUFFER, length, OFFSET],
    )
}

#[test]
fn xapi_reads_the_cache_database_sector_then_formats_and_mounts_a_cache_partition() {
    let (mut kernel, mut memory) = setup();
    // Partition0, sector 4: the cache database, empty on a fresh disk.
    let whole = open(
        &mut kernel,
        &mut memory,
        b"\\Device\\Harddisk0\\partition0",
        0x10,
    );
    memory.fill_bytes(BUFFER, 512, 0xa5).unwrap();
    assert_eq!(
        transfer(&mut kernel, &mut memory, false, whole, 0x800, 512),
        0
    );
    assert_eq!(memory.read32(STATUS + 4), Ok(512));
    assert_eq!(memory.read32(BUFFER), Ok(0));
    memory.write32(BUFFER, 0x9731_5286).unwrap();
    assert_eq!(
        transfer(&mut kernel, &mut memory, true, whole, 0x800, 512),
        0
    );
    assert_eq!(call(&mut kernel, &mut memory, 187, &[whole]), 0);

    // Partition5 has no volume until the title formats it.
    let raw = open(
        &mut kernel,
        &mut memory,
        b"\\Device\\Harddisk0\\Partition5",
        0x18,
    );
    assert!(!kernel.filesystem().has_volume(5));
    let geometry = BUFFER + 0x800;
    let status = call(
        &mut kernel,
        &mut memory,
        196,
        &[raw, 0, 0, 0, STATUS, 0x70000, 0, 0, geometry, 24],
    );
    assert_eq!(status, 0);
    assert_eq!(memory.read32(STATUS + 4), Ok(24));
    assert_eq!(memory.read32(geometry), Ok(DISK_SECTORS as u32));
    let status = call(
        &mut kernel,
        &mut memory,
        196,
        &[raw, 0, 0, 0, STATUS, 0x74004, 0, 0, geometry, 32],
    );
    assert_eq!(status, 0);
    assert_eq!(memory.read32(geometry), Ok(0x5dc8_0000));
    // A short output buffer gets nothing.
    let status = call(
        &mut kernel,
        &mut memory,
        196,
        &[raw, 0, 0, 0, STATUS, 0x74004, 0, 0, geometry, 31],
    );
    assert_eq!(status, 0xc000_0023);

    memory.fill_bytes(BUFFER, 4096, 0).unwrap();
    memory.write_bytes(BUFFER, b"FATX").unwrap();
    memory.write32(BUFFER + 8, 32).unwrap();
    assert_eq!(transfer(&mut kernel, &mut memory, true, raw, 0, 4096), 0);
    assert!(kernel.filesystem().has_volume(5));
    // FSCTL_DISMOUNT_VOLUME, then the title opens the new volume's root.
    let status = call(
        &mut kernel,
        &mut memory,
        200,
        &[raw, 0, 0, 0, STATUS, 0x90020, 0, 0, 0, 0],
    );
    assert_eq!(status, 0);
    assert_eq!(call(&mut kernel, &mut memory, 187, &[raw]), 0);
    let root = open(
        &mut kernel,
        &mut memory,
        b"\\Device\\Harddisk0\\Partition5\\",
        0x0080_0021,
    );
    let size = BUFFER + 0x800;
    assert_eq!(
        call(&mut kernel, &mut memory, 218, &[root, STATUS, size, 24, 3]),
        0
    );
    assert_eq!(memory.read32(size), Ok(0xbb79));
    // The empty root holds one unit.
    assert_eq!(memory.read32(size + 8), Ok(0xbb78));
}

#[test]
fn an_unformatted_cache_partition_has_no_volume_to_open() {
    let (mut kernel, mut memory) = setup();
    let path = b"\\Device\\Harddisk0\\Partition4\\";
    memory.write16(NAME, path.len() as u16).unwrap();
    memory.write16(NAME + 2, path.len() as u16).unwrap();
    memory.write32(NAME + 4, NAME_BUFFER).unwrap();
    memory.write_bytes(NAME_BUFFER, path).unwrap();
    memory.write32(ATTRIBUTES + 4, NAME).unwrap();
    let status = call(
        &mut kernel,
        &mut memory,
        202,
        &[HANDLE, 0x0010_0001, ATTRIBUTES, STATUS, 3, 0x21],
    );
    assert_eq!(status, 0xc000_014f);
}

#[test]
fn raw_reads_need_read_access_and_report_the_end_of_the_partition() {
    let (mut kernel, mut memory) = setup();
    let raw = open(
        &mut kernel,
        &mut memory,
        b"\\Device\\Harddisk0\\Partition3",
        0x10,
    );
    let (_, size) = disk::partition(3).unwrap();
    assert_eq!(
        transfer(&mut kernel, &mut memory, false, raw, size, 512),
        0xc000_0011
    );
    assert_eq!(memory.read32(STATUS), Ok(0xc000_0011));
    assert_eq!(
        transfer(&mut kernel, &mut memory, false, raw, 1, 512),
        0xc000_000d
    );
}
