// The game DVD through the kernel: \Device\CdRom0 and the D: link to it,
// read-only XDVDFS files and directories, synchronous reads.
use std::collections::BTreeMap;
use xbox::cpu::{Cpu, EAX, ESP};
use xbox::kernel::{Kernel, KernelError};
use xbox::memory::Memory;
use xbox::xiso::{DiscError, MAGIC, SectorReader};

/// Unwritten disc bytes read as the low byte of their address, so file
/// contents are predictable.
struct SparseDisc {
    length: u64,
    data: BTreeMap<u64, Vec<u8>>,
}

impl SectorReader for SparseDisc {
    fn len(&self) -> u64 {
        self.length
    }
    fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> Result<(), DiscError> {
        if offset + buffer.len() as u64 > self.length {
            return Err(DiscError::OutOfBounds);
        }
        for (index, byte) in buffer.iter_mut().enumerate() {
            let address = offset + index as u64;
            *byte = self
                .data
                .range(..=address)
                .next_back()
                .and_then(|(&start, data)| data.get((address - start) as usize))
                .copied()
                .unwrap_or(address as u8);
        }
        Ok(())
    }
}

fn node(buffer: &mut [u8], at: usize, right: u16, name: &[u8], sector: u32, size: u32, dir: bool) {
    buffer[at..at + 2].copy_from_slice(&0u16.to_le_bytes());
    buffer[at + 2..at + 4].copy_from_slice(&right.to_le_bytes());
    buffer[at + 4..at + 8].copy_from_slice(&sector.to_le_bytes());
    buffer[at + 8..at + 12].copy_from_slice(&size.to_le_bytes());
    buffer[at + 12] = if dir { 0x10 } else { 0x20 };
    buffer[at + 13] = name.len() as u8;
    buffer[at + 14..at + 14 + name.len()].copy_from_slice(name);
}

/// default.xbe (sector 48) and media\tex.bin (8 bytes at sector 56: 0..8).
fn disc() -> SparseDisc {
    let mut descriptor = vec![0; 2048];
    descriptor[..20].copy_from_slice(MAGIC);
    descriptor[0x7ec..].copy_from_slice(MAGIC);
    descriptor[20..24].copy_from_slice(&40u32.to_le_bytes());
    descriptor[24..28].copy_from_slice(&2048u32.to_le_bytes());
    let mut root = vec![0xff; 2048];
    node(&mut root, 0, 8, b"default.xbe", 48, 100, false);
    node(&mut root, 32, 0, b"media", 42, 2048, true);
    let mut media = vec![0xff; 2048];
    node(&mut media, 0, 0, b"tex.bin", 56, 8, false);
    SparseDisc {
        length: 64 * 2048,
        data: BTreeMap::from([(0x10000, descriptor), (40 * 2048, root), (42 * 2048, media)]),
    }
}

const STACK_TOP: u32 = 0x0400_0000;
const CODE: u32 = 0x10000;
const OUT: u32 = 0x12000;
const HANDLE: u32 = OUT;
const STATUS: u32 = OUT + 0x10;
const ATTRIBUTES: u32 = OUT + 0x20;
const NAME: u32 = OUT + 0x30;
const TARGET: u32 = OUT + 0x38;
const BUFFER: u32 = OUT + 0x100;
const STRINGS: u32 = OUT + 0x800;

fn setup(attached: bool) -> (Kernel, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(CODE, 0x8000).unwrap();
    memory.map_zeroed(STACK_TOP - 0x10000, 0x10000).unwrap();
    let cpu = Cpu::new(CODE, STACK_TOP - 16);
    let mut kernel = Kernel::new(&mut memory, cpu, STACK_TOP, STACK_TOP - 0x10000).unwrap();
    if attached {
        kernel.attach_disc(Box::new(disc()), 0).unwrap();
    }
    (kernel, memory)
}

fn call(
    kernel: &mut Kernel,
    memory: &mut Memory,
    ordinal: u32,
    arguments: &[u32],
) -> Result<u32, KernelError> {
    let before = kernel.cpu.regs[ESP];
    let at = before - (arguments.len() as u32 + 1) * 4;
    memory.write32(at, CODE + 0x400).unwrap();
    for (n, &value) in arguments.iter().enumerate() {
        memory.write32(at + (n as u32 + 1) * 4, value).unwrap();
    }
    kernel.cpu.regs[ESP] = at;
    kernel.cpu.eip = 0x8000_0000 | ordinal;
    kernel.dispatch(ordinal, memory)?;
    assert_eq!(kernel.cpu.regs[ESP], before);
    Ok(kernel.cpu.regs[EAX])
}

fn string(memory: &mut Memory, header: u32, buffer: u32, text: &[u8]) {
    memory.write16(header, text.len() as u16).unwrap();
    memory.write16(header + 2, text.len() as u16).unwrap();
    memory.write32(header + 4, buffer).unwrap();
    memory.write_bytes(buffer, text).unwrap();
}

/// NtOpenFile with read access; `root` is a directory handle or 0.
fn open(
    kernel: &mut Kernel,
    memory: &mut Memory,
    root: u32,
    path: &[u8],
    access: u32,
    options: u32,
) -> Result<u32, KernelError> {
    string(memory, NAME, STRINGS, path);
    memory.write32(ATTRIBUTES, root).unwrap();
    memory.write32(ATTRIBUTES + 4, NAME).unwrap();
    memory.write32(ATTRIBUTES + 8, 0x40).unwrap();
    call(
        kernel,
        memory,
        202,
        &[HANDLE, access, ATTRIBUTES, STATUS, 1, options],
    )
}

fn read(kernel: &mut Kernel, memory: &mut Memory, handle: u32, length: u32) -> u32 {
    call(
        kernel,
        memory,
        219,
        &[handle, 0, 0, 0, STATUS, BUFFER, length, 0],
    )
    .unwrap()
}

#[test]
fn files_open_through_the_d_link_and_read_sequentially_to_the_end() {
    let (mut kernel, mut memory) = setup(true);
    // IoCreateSymbolicLink(\??\D:, \Device\CdRom0), as XAPI's startup does.
    string(&mut memory, NAME, STRINGS, b"\\??\\D:");
    string(&mut memory, TARGET, STRINGS + 0x40, b"\\Device\\CdRom0");
    assert_eq!(call(&mut kernel, &mut memory, 67, &[NAME, TARGET]), Ok(0));
    let file = open(
        &mut kernel,
        &mut memory,
        0,
        b"\\??\\D:\\media\\tex.bin",
        0x8010_0000,
        0x60,
    )
    .unwrap();
    assert_eq!(file, 0);
    let file = memory.read32(HANDLE).unwrap();
    memory.fill_bytes(BUFFER, 16, 0xee).unwrap();
    assert_eq!(read(&mut kernel, &mut memory, file, 5), 0);
    assert_eq!(memory.read32(STATUS + 4), Ok(5));
    assert_eq!(read(&mut kernel, &mut memory, file, 16), 0);
    assert_eq!(memory.read32(STATUS + 4), Ok(3));
    let mut bytes = [0; 4];
    memory.read_bytes(BUFFER, &mut bytes).unwrap();
    // Three new bytes; the fourth is still the first read's.
    assert_eq!(bytes, [5, 6, 7, 3]);
    assert_eq!(read(&mut kernel, &mut memory, file, 4), 0xc000_0011);
    assert_eq!(call(&mut kernel, &mut memory, 187, &[file]), Ok(0));
}

#[test]
fn a_directory_handle_roots_relative_opens() {
    let (mut kernel, mut memory) = setup(true);
    assert_eq!(
        open(
            &mut kernel,
            &mut memory,
            0,
            b"\\Device\\CdRom0\\MEDIA",
            0x8010_0000,
            0x21
        ),
        Ok(0)
    );
    let directory = memory.read32(HANDLE).unwrap();
    assert_eq!(
        open(
            &mut kernel,
            &mut memory,
            directory,
            b"tex.bin",
            0x8010_0000,
            0x60
        ),
        Ok(0)
    );
    let file = memory.read32(HANDLE).unwrap();
    assert_eq!(read(&mut kernel, &mut memory, file, 8), 0);
    assert_eq!(memory.read32(BUFFER), Ok(0x0302_0100));
    // A directory cannot be read, and a file is not a directory.
    assert_eq!(read(&mut kernel, &mut memory, directory, 8), 0xc000_000d);
    assert_eq!(
        open(
            &mut kernel,
            &mut memory,
            0,
            b"\\Device\\CdRom0\\default.xbe",
            0x8010_0000,
            0x21
        ),
        Ok(0xc000_0103)
    );
}

#[test]
fn the_disc_is_read_only_and_missing_names_are_reported() {
    let (mut kernel, mut memory) = setup(true);
    assert_eq!(
        open(
            &mut kernel,
            &mut memory,
            0,
            b"\\Device\\CdRom0\\default.xbe",
            0xc010_0000,
            0x60
        ),
        Ok(0xc000_00a2)
    );
    assert_eq!(
        open(
            &mut kernel,
            &mut memory,
            0,
            b"\\Device\\CdRom0\\nothing.bin",
            0x8010_0000,
            0x60
        ),
        Ok(0xc000_0034)
    );
    assert_eq!(memory.read32(STATUS), Ok(0xc000_0034));
}

#[test]
fn without_the_disc_image_a_dvd_open_stops_the_run() {
    let (mut kernel, mut memory) = setup(false);
    assert!(matches!(
        open(
            &mut kernel,
            &mut memory,
            0,
            b"\\Device\\CdRom0\\default.xbe",
            0x8010_0000,
            0x60
        ),
        Err(KernelError::Invalid(_))
    ));
}

#[test]
fn size_position_queries_and_seeking_a_disc_file() {
    let (mut kernel, mut memory) = setup(true);
    assert_eq!(
        open(
            &mut kernel,
            &mut memory,
            0,
            b"\\Device\\CdRom0\\media\\tex.bin",
            0x8010_0000,
            0x60
        ),
        Ok(0)
    );
    let file = memory.read32(HANDLE).unwrap();
    let info = BUFFER + 0x40;
    // FileStandardInformation: allocation, end of file, links, delete pending, directory.
    assert_eq!(
        call(&mut kernel, &mut memory, 211, &[file, STATUS, info, 24, 5]),
        Ok(0)
    );
    assert_eq!(
        (memory.read32(info), memory.read32(info + 8)),
        (Ok(2048), Ok(8))
    );
    assert_eq!(
        (memory.read32(info + 16), memory.read8(info + 21)),
        (Ok(1), Ok(0))
    );
    assert_eq!(read(&mut kernel, &mut memory, file, 3), 0);
    assert_eq!(
        call(&mut kernel, &mut memory, 211, &[file, STATUS, info, 8, 14]),
        Ok(0)
    );
    assert_eq!(memory.read32(info), Ok(3));
    // FilePositionInformation back to 6, then read the last two bytes.
    memory.write32(info, 6).unwrap();
    memory.write32(info + 4, 0).unwrap();
    assert_eq!(
        call(&mut kernel, &mut memory, 226, &[file, STATUS, info, 8, 14]),
        Ok(0)
    );
    assert_eq!(read(&mut kernel, &mut memory, file, 8), 0);
    assert_eq!(
        (memory.read32(STATUS + 4), memory.read16(BUFFER)),
        (Ok(2), Ok(0x0706))
    );
    // A short buffer is refused before anything is written.
    assert_eq!(
        call(&mut kernel, &mut memory, 211, &[file, STATUS, info, 23, 5]),
        Ok(0xc000_0004)
    );
}

/// NtQueryDirectoryFile(Handle, 0, 0, 0, STATUS, BUFFER, 328, class 1, pattern, restart).
fn query_directory(
    kernel: &mut Kernel,
    memory: &mut Memory,
    handle: u32,
    pattern: Option<&[u8]>,
    restart: u32,
) -> Result<u32, KernelError> {
    let name = match pattern {
        Some(text) => {
            string(memory, NAME + 0x80, STRINGS + 0x100, text);
            NAME + 0x80
        }
        None => 0,
    };
    call(
        kernel,
        memory,
        207,
        &[handle, 0, 0, 0, STATUS, BUFFER, 328, 1, name, restart],
    )
}

/// The entry at BUFFER: name, attributes, end of file, allocation size.
fn entry(memory: &Memory) -> (Vec<u8>, u32, u64, u64) {
    let name_length = memory.read32(BUFFER + 60).unwrap() as usize;
    let mut name = vec![0; name_length];
    memory.read_bytes(BUFFER + 64, &mut name).unwrap();
    let read64 = |at| {
        u64::from(memory.read32(at).unwrap()) | u64::from(memory.read32(at + 4).unwrap()) << 32
    };
    (
        name,
        memory.read32(BUFFER + 56).unwrap(),
        read64(BUFFER + 40),
        read64(BUFFER + 48),
    )
}

#[test]
fn a_directory_lists_one_entry_per_call_then_reports_the_end() {
    let (mut kernel, mut memory) = setup(true);
    assert_eq!(
        open(
            &mut kernel,
            &mut memory,
            0,
            b"\\Device\\CdRom0",
            0x8010_0000,
            0x21
        ),
        Ok(0)
    );
    let root = memory.read32(HANDLE).unwrap();
    // The first call opens the scan with no pattern: everything, in name order.
    memory.fill_bytes(BUFFER, 0x200, 0xee).unwrap();
    assert_eq!(
        query_directory(&mut kernel, &mut memory, root, None, 0),
        Ok(0)
    );
    assert_eq!(memory.read32(STATUS), Ok(0));
    assert_eq!(memory.read32(STATUS + 4), Ok(64 + 11));
    assert_eq!(memory.read32(BUFFER), Ok(0)); // NextEntryOffset
    assert_eq!(
        entry(&memory),
        (b"default.xbe".to_vec(), 0x21, 100, 2048),
        "a file: read-only, archive"
    );
    // Four zeroed times, and nothing written past the name.
    for at in (8..40).step_by(4) {
        assert_eq!(memory.read32(BUFFER + at), Ok(0));
    }
    assert_eq!(memory.read8(BUFFER + 64 + 11), Ok(0xee));
    assert_eq!(
        query_directory(&mut kernel, &mut memory, root, None, 0),
        Ok(0)
    );
    assert_eq!(entry(&memory), (b"media".to_vec(), 0x11, 0, 2048));
    // Done: STATUS_NO_MORE_FILES, until a restart.
    assert_eq!(
        query_directory(&mut kernel, &mut memory, root, None, 0),
        Ok(0x8000_0006)
    );
    assert_eq!(memory.read32(STATUS), Ok(0x8000_0006));
    assert_eq!(
        query_directory(&mut kernel, &mut memory, root, Some(b"*.XBE"), 1),
        Ok(0)
    );
    assert_eq!(entry(&memory).0, b"default.xbe");
    assert_eq!(
        query_directory(&mut kernel, &mut memory, root, None, 0),
        Ok(0x8000_0006)
    );
    // A pattern that matches nothing is STATUS_NO_SUCH_FILE; ? is one byte.
    assert_eq!(
        query_directory(&mut kernel, &mut memory, root, Some(b"*.bin"), 1),
        Ok(0xc000_000f)
    );
    assert_eq!(
        query_directory(&mut kernel, &mut memory, root, Some(b"M?DI?"), 1),
        Ok(0)
    );
    assert_eq!(entry(&memory).0, b"media");
}

#[test]
fn directory_queries_check_their_handle_and_what_they_cannot_do_yet() {
    let (mut kernel, mut memory) = setup(true);
    open(
        &mut kernel,
        &mut memory,
        0,
        b"\\Device\\CdRom0\\default.xbe",
        0x8010_0000,
        0x60,
    )
    .unwrap();
    let file = memory.read32(HANDLE).unwrap();
    // A file is no directory; an unopened handle is invalid.
    assert_eq!(
        query_directory(&mut kernel, &mut memory, file, None, 0),
        Ok(0xc000_000d)
    );
    assert_eq!(
        query_directory(&mut kernel, &mut memory, 0x999, None, 0),
        Ok(0xc000_0008)
    );
    // Other information classes and asynchronous requests stop.
    open(
        &mut kernel,
        &mut memory,
        0,
        b"\\Device\\CdRom0",
        0x8010_0000,
        0x21,
    )
    .unwrap();
    let root = memory.read32(HANDLE).unwrap();
    assert!(
        call(
            &mut kernel,
            &mut memory,
            207,
            &[root, 0, 0, 0, STATUS, BUFFER, 328, 3, 0, 0]
        )
        .is_err()
    );
    assert!(
        call(
            &mut kernel,
            &mut memory,
            207,
            &[root, 1, 0, 0, STATUS, BUFFER, 328, 1, 0, 0]
        )
        .is_err()
    );
    // A buffer under the header is a length mismatch.
    assert_eq!(
        call(
            &mut kernel,
            &mut memory,
            207,
            &[root, 0, 0, 0, STATUS, BUFFER, 60, 1, 0, 0]
        ),
        Ok(0xc000_0004)
    );
}

#[test]
fn an_overlapped_read_names_its_offset_and_signals_its_event() {
    let (mut kernel, mut memory) = setup(true);
    // NtCreateEvent(&Event, no attributes, SynchronizationEvent, not signalled).
    let event_out = OUT + 0x600;
    assert_eq!(
        call(&mut kernel, &mut memory, 189, &[event_out, 0, 1, 0]),
        Ok(0)
    );
    let event = memory.read32(event_out).unwrap();
    // A DVD file opened without a synchronous option has no current position.
    open(
        &mut kernel,
        &mut memory,
        0,
        b"\\Device\\CdRom0\\media\\tex.bin",
        0x8010_0000,
        0x40,
    )
    .unwrap();
    let file = memory.read32(HANDLE).unwrap();
    let offset = OUT + 0x610;
    let never = OUT + 0x700; // A zero timeout: poll.
    memory.write32(offset, 2).unwrap();
    memory.fill_bytes(BUFFER, 16, 0xee).unwrap();
    let request = |kernel: &mut Kernel, memory: &mut Memory, event, apc, offset| {
        call(
            kernel,
            memory,
            219,
            &[file, event, apc, STATUS, STATUS, BUFFER, 4, offset],
        )
    };
    assert_eq!(request(&mut kernel, &mut memory, event, 0, offset), Ok(0));
    assert_eq!(memory.read32(STATUS), Ok(0));
    assert_eq!(memory.read32(STATUS + 4), Ok(4));
    let mut bytes = [0; 5];
    memory.read_bytes(BUFFER, &mut bytes).unwrap();
    assert_eq!(bytes, [2, 3, 4, 5, 0xee]);
    // The request's event is signalled: one wait takes it.
    assert_eq!(
        call(&mut kernel, &mut memory, 233, &[event, 0, never]),
        Ok(0)
    );
    assert_eq!(
        call(&mut kernel, &mut memory, 233, &[event, 0, never]),
        Ok(0x102)
    );
    // Another request from the same place gives the same bytes: no position moved.
    assert_eq!(request(&mut kernel, &mut memory, 0, 0, offset), Ok(0));
    memory.read_bytes(BUFFER, &mut bytes).unwrap();
    assert_eq!(bytes, [2, 3, 4, 5, 0xee]);
    // A read past the end completes with END_OF_FILE and signals the event too:
    // the title waits on it. tex.bin is 8 bytes long.
    memory.write32(offset, 8).unwrap();
    assert_eq!(
        request(&mut kernel, &mut memory, event, 0, offset),
        Ok(0xc000_0011)
    );
    assert_eq!(memory.read32(STATUS), Ok(0xc000_0011));
    assert_eq!(
        call(&mut kernel, &mut memory, 233, &[event, 0, never]),
        Ok(0)
    );
    memory.write32(offset, 2).unwrap();
    // Without an offset an overlapped request is invalid; an event that is no
    // handle is reported; an APC routine stops the run.
    assert_eq!(request(&mut kernel, &mut memory, 0, 0, 0), Ok(0xc000_000d));
    assert_eq!(
        request(&mut kernel, &mut memory, 0x999, 0, offset),
        Ok(0xc000_0008)
    );
    assert!(request(&mut kernel, &mut memory, 0, 0x1234, offset).is_err());
    // An argument error built no request, so it signals nothing.
    assert_eq!(
        request(&mut kernel, &mut memory, event, 0, 0),
        Ok(0xc000_000d)
    );
    assert_eq!(
        call(&mut kernel, &mut memory, 233, &[event, 0, never]),
        Ok(0x102)
    );
}

mod common;

/// XDVDFS around the same tiny, synthetic executable used in machine tests.
fn xiso() -> std::io::Cursor<Vec<u8>> {
    let mut disc = disc();
    let xbe = common::executable(&[0xeb, 0xfe], &[]);
    let size = (xbe.len() as u32).to_le_bytes();
    disc.data.get_mut(&(40 * 2048)).unwrap()[8..12].copy_from_slice(&size);
    disc.data.insert(48 * 2048, xbe);
    let mut bytes = vec![0; disc.length as usize];
    disc.read_at(0, &mut bytes).unwrap();
    std::io::Cursor::new(bytes)
}

#[test]
fn quick_resume_reconnects_the_dvd_and_keeps_guest_file_positions() {
    let mut machine = xbox::image::open(xiso()).unwrap();
    machine.memory.map_zeroed(OUT, 4096).unwrap();
    assert_eq!(
        open(&mut machine.kernel, &mut machine.memory, 0, br"\Device\CdRom0\media\tex.bin", 0x8010_0000, 0x60),
        Ok(0)
    );
    let file = machine.memory.read32(HANDLE).unwrap();
    assert_eq!(read(&mut machine.kernel, &mut machine.memory, file, 3), 0);
    let snapshot = machine.save_state();
    drop(machine);

    let mut absent = xbox::image::open(std::io::Cursor::new(common::executable(&[0xeb, 0xfe], &[]))).unwrap();
    assert!(absent.load_state(&snapshot).is_err());

    let mut resumed = xbox::image::open(xiso()).unwrap();
    resumed.load_state(&snapshot).unwrap();
    assert!(resumed.kernel.disc_attached());
    assert_eq!(read(&mut resumed.kernel, &mut resumed.memory, file, 4), 0);
    assert_eq!(resumed.memory.read32(BUFFER), Ok(0x0605_0403));
}
