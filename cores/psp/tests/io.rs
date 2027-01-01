use io::{
    ASYNC_BUSY, BAD_FD, DirectoryEntry, FileInfo, FileSystem, INVALID, Io, NO_ASYNC, NOT_FOUND,
    READ_ONLY, TOO_BIG, normalize_path,
};
use psp::io;
use psp::{Cpu, Import, Memory};
use std::{cell::RefCell, rc::Rc};

#[test]
fn devctl_stores_memory_stick_subscriptions_and_removes_one_registration() {
    let (mut io, mut cpu, mut memory, _) = setup();
    memory.load(PATH, b"fatms0:\0").unwrap();
    memory.write_u32(DATA, 0x100).unwrap();
    for _ in 0..2 {
        assert_eq!(
            call(
                &mut io,
                &mut cpu,
                &mut memory,
                0x54f5_fb11,
                &[PATH, 0x0241_5821, DATA, 4, 0, 0]
            ),
            0
        );
    }
    assert!(io.take_callback_notifications().is_empty()); // The slot is empty.
    for _ in 0..2 {
        assert_eq!(
            call(
                &mut io,
                &mut cpu,
                &mut memory,
                0x54f5_fb11,
                &[PATH, 0x0241_5822, DATA, 4, 0, 0]
            ),
            0
        );
    }
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x54f5_fb11,
            &[PATH, 0x0241_5822, DATA, 4, 0, 0]
        ),
        INVALID
    );
    for _ in 0..32 {
        assert_eq!(
            call(
                &mut io,
                &mut cpu,
                &mut memory,
                0x54f5_fb11,
                &[PATH, 0x0241_5821, DATA, 4, 0, 0]
            ),
            0
        );
    }
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x54f5_fb11,
            &[PATH, 0x0241_5821, DATA, 4, 0, 0]
        ),
        INVALID
    );
}

#[test]
fn devctl_reports_an_empty_memory_stick_slot_without_invented_capacity() {
    let (mut io, mut cpu, mut memory, _) = setup();
    memory.load(PATH, b"mscmhc0:\0").unwrap();
    for (command, expected) in [(0x0202_5801, 1), (0x0202_5806, 2)] {
        assert_eq!(
            call(
                &mut io,
                &mut cpu,
                &mut memory,
                0x54f5_fb11,
                &[PATH, command, 0, 0, RESULT, 4]
            ),
            0
        );
        assert_eq!(memory.read_u32(RESULT).unwrap(), expected);
    }
    memory.load(PATH, b"fatms0:\0").unwrap();
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x54f5_fb11,
            &[PATH, 0x0242_5823, 0, 0, RESULT, 0]
        ),
        0
    ); // This query ignores outLen.
    assert_eq!(memory.read_u32(RESULT).unwrap(), 0);
    for command in [0x0242_5818, 0x0242_5824] {
        memory.write_u32(RESULT, 0xfeed_beef).unwrap();
        assert_eq!(
            call(
                &mut io,
                &mut cpu,
                &mut memory,
                0x54f5_fb11,
                &[PATH, command, 0, 0, RESULT, 4]
            ),
            io::NO_DEVICE
        );
        assert_eq!(memory.read_u32(RESULT).unwrap(), 0xfeed_beef);
    }
}

#[test]
fn devctl_validates_buffers_and_unknown_commands_do_not_touch_host_files() {
    let (mut io, mut cpu, mut memory, state) = setup();
    memory.load(PATH, b"fatms0:\0").unwrap();
    memory.write_u32(DATA, 0x100).unwrap();
    for (input, length, output) in [(0, 4, 0), (DATA + 1, 4, 0), (DATA, 3, 0), (DATA, 4, RESULT)] {
        assert_eq!(
            call(
                &mut io,
                &mut cpu,
                &mut memory,
                0x54f5_fb11,
                &[PATH, 0x0241_5821, input, length, output, 0]
            ),
            0x8022_0081
        );
    }
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x54f5_fb11,
            &[PATH, 0x0242_5823, 0, 0, 0x7fff_fffc, 8]
        ),
        0x8002_00d3
    );
    memory.write_u32(RESULT, 0xfeed_beef).unwrap();
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x54f5_fb11,
            &[PATH, 0xdead_beef, DATA, 4, RESULT, 4]
        ),
        io::NOT_SUPPORTED
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), 0xfeed_beef);
    memory.load(PATH, b"/Users/guest-controlled:\0").unwrap();
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x54f5_fb11,
            &[PATH, 0x0242_5823, 0, 0, RESULT, 4]
        ),
        io::NO_DEVICE
    );
    assert!(state.borrow().reads.is_empty());
}
use psp::host::disc_fs;
use psp::host::iso;
const PATH: u32 = 0x0880_1000;
const DATA: u32 = 0x0880_2000;
const RESULT: u32 = 0x0880_3000;
const FILE: &str = "disc0:/PSP_GAME/USRDIR/DATA.BIN";
#[test]
fn ioctl_reports_real_iso_extent_sector_and_size_without_moving_file_cursor() {
    let fixture = iso_fixture();
    let mut io = Io::new();
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    memory.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    let fd = open(&mut io, &mut cpu, &mut memory);
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x6363_2449,
            &[fd, 0x0102_0006, 0, 0, RESULT, 4]
        ),
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), 23);
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x6363_2449,
            &[fd, 0x0102_0007, 0, 0, RESULT + 8, 8]
        ),
        0
    );
    assert_eq!(memory.read(RESULT + 8, 8).unwrap(), &6u64.to_le_bytes());
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a63_8d83, &[fd, DATA, 2]),
        2
    );
    assert_eq!(memory.read(DATA, 2).unwrap(), b"ab");
    for (output, length) in [(RESULT + 1, 4), (RESULT, 3), (0, 4), (0x09ff_fffc, 8)] {
        assert_eq!(
            call(
                &mut io,
                &mut cpu,
                &mut memory,
                0x6363_2449,
                &[
                    fd,
                    if length == 8 {
                        0x0102_0007
                    } else {
                        0x0102_0006
                    },
                    0,
                    0,
                    output,
                    length
                ]
            ),
            INVALID
        );
    }
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x6363_2449,
            &[fd, 0xdead_beef, 0, 0, RESULT, 4]
        ),
        io::NOT_SUPPORTED
    );
}

#[test]
fn async_ioctl_preserves_actual_completion_errors_and_busy_lifetime() {
    let fixture = iso_fixture();
    let mut io = Io::new();
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    memory.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    let fd = open(&mut io, &mut cpu, &mut memory);
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xe95a_012b,
            &[fd, 0x0102_0006, 0, 0, RESULT, 4]
        ),
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), 23);
    memory.write_u32(RESULT + 4, 0xfeed_beef).unwrap();
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xe95a_012b,
            &[fd, 0x0102_0006, 0, 0, RESULT + 4, 4]
        ),
        ASYNC_BUSY
    );
    assert_eq!(memory.read_u32(RESULT + 4).unwrap(), 0xfeed_beef);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x3251_ea56, &[fd, DATA]),
        0
    );
    assert_eq!(memory.read(DATA, 8).unwrap(), &[0; 8]);
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xe95a_012b,
            &[fd, 0xdead_beef, 0, 0, RESULT, 4]
        ),
        0
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x3251_ea56, &[fd, DATA]),
        0
    );
    assert_eq!(
        memory.read(DATA, 8).unwrap(),
        &i64::from(io::NOT_SUPPORTED as i32).to_le_bytes()
    );
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xe95a_012b,
            &[0x777, 0x0102_0006, 0, 0, RESULT, 4]
        ),
        BAD_FD
    );
}

#[test]
fn asynchronous_priority_configuration_is_validated_and_scoped_per_descriptor() {
    let (mut io, mut cpu, mut memory, _) = setup();
    assert_eq!(io.async_priority(u32::MAX), Ok(-1));
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xb293_727f,
            &[u32::MAX, 0x38]
        ),
        0
    );
    let first = open(&mut io, &mut cpu, &mut memory);
    assert_eq!(io.async_priority(first), Ok(0x38));
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xb293_727f,
            &[first, u32::MAX]
        ),
        0
    );
    assert_eq!(io.async_priority(first), Ok(-1));
    let second = open(&mut io, &mut cpu, &mut memory);
    assert_eq!(io.async_priority(second), Ok(0x38));
    for priority in [0, 7, 120, u32::MAX - 1] {
        assert_eq!(
            call(
                &mut io,
                &mut cpu,
                &mut memory,
                0xb293_727f,
                &[first, priority]
            ),
            0x8002_0193
        );
    }
    assert_eq!(io.async_priority(first), Ok(-1));
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xb293_727f, &[0x777, 0x38]),
        BAD_FD
    );
}
#[derive(Debug, Default)]
struct State {
    reads: Vec<(String, u64, usize)>,
    chunk: Option<usize>,
}
#[derive(Debug)]
struct FakeFs(Rc<RefCell<State>>);
impl FileSystem for FakeFs {
    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        if path.eq_ignore_ascii_case(FILE) {
            Ok(FileInfo {
                size: 6,
                is_directory: false,
            })
        } else if ["disc0:/", "disc0:/PSP_GAME", "disc0:/PSP_GAME/USRDIR"]
            .iter()
            .any(|p| path.eq_ignore_ascii_case(p))
        {
            Ok(FileInfo {
                size: 2048,
                is_directory: true,
            })
        } else {
            Err(NOT_FOUND)
        }
    }
    fn read(&mut self, path: &str, offset: u64, data: &mut [u8]) -> Result<usize, u32> {
        self.stat(path)?;
        let mut state = self.0.borrow_mut();
        state.reads.push((path.into(), offset, data.len()));
        let n = data
            .len()
            .min(6usize.saturating_sub(offset as usize))
            .min(state.chunk.unwrap_or(usize::MAX));
        data[..n].copy_from_slice(&b"abcdef"[offset as usize..offset as usize + n]);
        Ok(n)
    }
    fn list(&mut self, path: &str) -> Result<Vec<DirectoryEntry>, u32> {
        self.stat(path)?;
        Ok(vec![DirectoryEntry {
            name: "DATA.BIN".into(),
            info: FileInfo {
                size: 6,
                is_directory: false,
            },
        }])
    }
    fn sync(&mut self, _: &str) -> Result<(), u32> {
        Ok(())
    }
}
fn setup() -> (Io, Cpu, Memory, Rc<RefCell<State>>) {
    let state = Rc::new(RefCell::new(State::default()));
    let mut io = Io::new();
    io.attach(Box::new(FakeFs(state.clone())));
    let mut memory = Memory::new();
    memory.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    (io, Cpu::new(0x0880_4000), memory, state)
}
fn call(io: &mut Io, cpu: &mut Cpu, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: "IoFileMgrForUser".into(),
        nid,
        stub: 0x0880_4000,
    };
    assert!(Io::supports(&import));
    io.invoke(&import, cpu, memory).unwrap();
    cpu.r[2]
}
fn open(io: &mut Io, cpu: &mut Cpu, memory: &mut Memory) -> u32 {
    call(io, cpu, memory, 0x109f50bc, &[PATH, 1, 0])
}
#[test]
fn read_seek_eof_and_recycled_handles_have_real_state() {
    let (mut io, mut cpu, mut memory, state) = setup();
    let fd = open(&mut io, &mut cpu, &mut memory);
    assert_eq!(fd, 3);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[fd, DATA, 4]),
        4
    );
    assert_eq!(memory.read(DATA, 4).unwrap(), b"abcd");
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x68963324,
            &[fd, (-1_i32) as u32, 1]
        ),
        3
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[fd, DATA, 8]),
        3
    );
    assert_eq!(memory.read(DATA, 3).unwrap(), b"def");
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[fd, DATA, 8]),
        0
    );
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x68963324,
            &[fd, (-7_i32) as u32, 2]
        ),
        INVALID
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x68963324, &[fd, 0, 1]),
        6
    );
    assert_eq!(state.borrow().reads.len(), 2);
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x810c4bc3, &[fd]), 0);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[fd, DATA, 1]),
        BAD_FD
    );
    assert_eq!(open(&mut io, &mut cpu, &mut memory), fd);
}
#[test]
fn seek64_uses_aligned_mips_abi_and_returns_both_registers() {
    let (mut io, mut cpu, mut memory, _) = setup();
    let fd = open(&mut io, &mut cpu, &mut memory);
    call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x27eb27b8,
        &[fd, 0xdeadbeef, 7, 1, 0],
    );
    assert_eq!((cpu.r[2], cpu.r[3]), (7, 1));
    call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x27eb27b8,
        &[fd, 0, u32::MAX, u32::MAX, 1],
    );
    assert_eq!((cpu.r[2], cpu.r[3]), (6, 1));
    call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x27eb27b8,
        &[fd, 0, (-8_i32) as u32, u32::MAX, 2],
    );
    assert_eq!((cpu.r[2], cpu.r[3]), (INVALID, u32::MAX));
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[fd, DATA, 1]),
        0
    );
}
#[test]
fn async_results_remain_busy_until_collected_and_close_really_removes_handle() {
    let (mut io, mut cpu, mut memory, _) = setup();
    let fd = open(&mut io, &mut cpu, &mut memory);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xa0b5a7c2, &[fd, DATA, 3]),
        0
    );
    assert_eq!(memory.read(DATA, 3).unwrap(), b"abc");
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[fd, DATA, 1]),
        ASYNC_BUSY
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x810c4bc3, &[fd]),
        ASYNC_BUSY
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x3251ea56, &[fd, RESULT]),
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), 3);
    assert_eq!(memory.read_u32(RESULT + 4).unwrap(), 0);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xe23eec33, &[fd, RESULT]),
        NO_ASYNC
    );
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0xff5940b6, &[fd]), 0);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xcb05f8d6, &[fd, 1, RESULT]),
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), 0);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[fd, DATA, 1]),
        BAD_FD
    );
}
#[test]
fn async_open_reports_real_failure_and_callback_completion() {
    let (mut io, mut cpu, mut memory, _) = setup();
    memory.load(PATH, b"disc0:/missing\0").unwrap();
    let fd = call(&mut io, &mut cpu, &mut memory, 0x89aa9906, &[PATH, 1, 0]);
    assert_eq!(fd, 3);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xe23eec33, &[fd, RESULT]),
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), NOT_FOUND);
    assert_eq!(memory.read_u32(RESULT + 4).unwrap(), u32::MAX);
    call(&mut io, &mut cpu, &mut memory, 0x810c4bc3, &[fd]);
    memory.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    let fd = open(&mut io, &mut cpu, &mut memory);
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xa12a0514,
            &[fd, 42, 0x1234]
        ),
        0
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xa0b5a7c2, &[fd, DATA, 2]),
        0
    );
    assert_eq!(io.take_callback_notifications(), [(42, 0x1234)]);
    assert!(io.take_callback_notifications().is_empty());
}

fn timed_call(
    io: &mut Io,
    cpu: &mut Cpu,
    memory: &mut Memory,
    nid: u32,
    args: &[u32],
    now: u64,
    allowed: bool,
) -> io::IoCall {
    cpu.r[4..10].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    io.invoke_at(
        &Import {
            library: "IoFileMgrForUser".into(),
            nid,
            stub: 0,
        },
        cpu,
        memory,
        now,
        allowed,
    )
    .unwrap()
}

#[test]
fn timed_open_callback_and_poll_wait_share_one_real_completion() {
    let (mut io, mut cpu, mut memory, _) = setup();
    let fd = timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x89aa_9906,
        &[PATH, 0x4001, 0],
        100,
        true,
    )
    .value;
    assert_eq!(fd, 3);
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xa12a_0514,
            &[fd, 42, 0x1234],
            101,
            true
        )
        .value,
        0
    );
    memory.fill(RESULT, 8, 0xa5).unwrap();
    for (nid, args) in [
        (0x3251_ea56, vec![fd, RESULT]),
        (0xcb05_f8d6, vec![fd, 1, RESULT]),
    ] {
        assert_eq!(
            timed_call(&mut io, &mut cpu, &mut memory, nid, &args, 4099, true),
            io::IoCall {
                value: 1,
                wait_until: None
            }
        );
    }
    for (nid, args) in [
        (0xe23e_ec33, vec![fd, RESULT]),
        (0x35db_d746, vec![fd, RESULT]),
        (0xcb05_f8d6, vec![fd, 0, RESULT]),
    ] {
        assert_eq!(
            timed_call(&mut io, &mut cpu, &mut memory, nid, &args, 4099, true),
            io::IoCall {
                value: 0,
                wait_until: Some(4100)
            }
        );
        assert_eq!(
            timed_call(&mut io, &mut cpu, &mut memory, nid, &args, 4099, false).value,
            0x8002_01a7
        );
    }
    assert_eq!(memory.read(RESULT, 8).unwrap(), [0xa5; 8]);
    assert!(io.take_callback_notifications().is_empty());
    io.advance(4100);
    assert_eq!(io.take_callback_notifications(), [(42, 0x1234)]);
    io.advance(4100);
    io.advance(9000);
    assert!(io.take_callback_notifications().is_empty());
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x6a63_8d83,
            &[fd, DATA, 6],
            9000,
            true
        )
        .value,
        ASYNC_BUSY
    );
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xe23e_ec33,
            &[fd, RESULT],
            9000,
            true
        )
        .value,
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), fd);
    assert_eq!(memory.read_u32(RESULT + 4).unwrap(), 0);
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xa0b5_a7c2,
            &[fd, DATA, 6],
            9000,
            true
        )
        .value,
        0
    );
    memory.fill(RESULT, 8, 0xcc).unwrap();
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x3251_ea56,
            &[fd, RESULT],
            12999,
            true
        )
        .value,
        1
    );
    assert_eq!(memory.read(RESULT, 8).unwrap(), [0xcc; 8]);
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xe23e_ec33,
            &[fd, RESULT],
            13000,
            true
        )
        .value,
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), 6);
    assert_eq!(memory.read(DATA, 6).unwrap(), b"abcdef");
    assert_eq!(io.take_callback_notifications(), [(42, 0x1234)]);
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x3251_ea56,
            &[fd, RESULT],
            13000,
            true
        )
        .value,
        NO_ASYNC
    );
}

#[test]
fn timed_completion_uses_current_registration_without_replaying_old_events() {
    let (mut io, mut cpu, mut memory, _) = setup();
    io.set_async_latency_us(10);
    let fd = timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x89aa_9906,
        &[PATH, 1, 0],
        100,
        true,
    )
    .value;
    assert_eq!(io.next_async_deadline(), Some(110));
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xa12a_0514,
        &[fd, 42, 1],
        101,
        true,
    );
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xa12a_0514,
        &[fd, 43, 2],
        109,
        true,
    );
    io.advance(110);
    assert_eq!(io.next_async_deadline(), None);
    assert_eq!(io.take_callback_notifications(), [(43, 2)]);
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xa12a_0514,
        &[fd, 44, 3],
        111,
        true,
    );
    io.advance(1000);
    assert!(io.take_callback_notifications().is_empty());
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xe23e_ec33,
        &[fd, RESULT],
        1000,
        true,
    );
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xa0b5_a7c2,
        &[fd, DATA, 1],
        1000,
        true,
    );
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xa12a_0514,
        &[fd, 0, 0],
        1001,
        true,
    );
    io.advance(1010);
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xa12a_0514,
        &[fd, 45, 4],
        1011,
        true,
    );
    assert!(io.take_callback_notifications().is_empty());
}

#[test]
fn timed_failure_and_close_retire_the_descriptor_before_reuse() {
    let (mut io, mut cpu, mut memory, _) = setup();
    io.set_async_latency_us(10);
    memory.load(PATH, b"disc0:/missing\0").unwrap();
    let fd = timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x89aa_9906,
        &[PATH, 1, 0],
        100,
        true,
    )
    .value;
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xa12a_0514,
        &[fd, 42, 1],
        101,
        true,
    );
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x810c_4bc3,
            &[fd],
            109,
            true
        )
        .value,
        ASYNC_BUSY
    );
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xe23e_ec33,
            &[fd, RESULT],
            110,
            true
        )
        .value,
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), NOT_FOUND);
    assert_eq!(memory.read_u32(RESULT + 4).unwrap(), u32::MAX);
    assert_eq!(io.take_callback_notifications(), [(42, 1)]);
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x810c_4bc3,
            &[fd],
            110,
            true
        )
        .value,
        BAD_FD
    );
    memory.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x109f_50bc,
            &[PATH, 1, 0],
            111,
            true
        )
        .value,
        fd
    );
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xa12a_0514,
        &[fd, 43, 2],
        112,
        true,
    );
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xff59_40b6,
        &[fd],
        113,
        true,
    );
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x3251_ea56,
            &[fd, RESULT],
            122,
            true
        )
        .value,
        1
    );
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x3251_ea56,
            &[fd, RESULT],
            123,
            true
        )
        .value,
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), 0);
    assert_eq!(io.take_callback_notifications(), [(43, 2)]);
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x109f_50bc,
            &[PATH, 1, 0],
            124,
            true
        )
        .value,
        fd
    );
    io.advance(10000);
    assert!(io.take_callback_notifications().is_empty());
}

#[test]
fn replacing_filesystem_discards_old_completion_and_notification_state() {
    let (mut io, mut cpu, mut memory, _) = setup();
    let fd = timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x89aa_9906,
        &[PATH, 1, 0],
        100,
        true,
    )
    .value;
    timed_call(
        &mut io,
        &mut cpu,
        &mut memory,
        0xa12a_0514,
        &[fd, 42, 1],
        101,
        true,
    );
    io.attach(Box::new(FakeFs(Rc::new(RefCell::new(State::default())))));
    assert_eq!(io.next_async_deadline(), None);
    io.advance(10000);
    assert!(io.take_callback_notifications().is_empty());
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut memory,
            0xe23e_ec33,
            &[fd, RESULT],
            10000,
            true
        )
        .value,
        BAD_FD
    );
}

#[test]
fn standard_output_reads_a_logical_buffer_across_a_vram_mirror() {
    let (mut io, mut cpu, mut memory, _) = setup();
    let address = 0x041f_fffe;
    memory.load(address, b"buffer").unwrap();
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x42ec_03ac,
            &[1, address, 6]
        ),
        6
    );
    assert_eq!(io.tty(), b"buffer");
}
#[test]
fn invalid_memory_does_not_consume_file_cursor_or_pending_result() {
    let (mut io, mut cpu, mut memory, state) = setup();
    let fd = open(&mut io, &mut cpu, &mut memory);
    let import = Import {
        library: "IoFileMgrForUser".into(),
        nid: 0x6a638d83,
        stub: 0,
    };
    cpu.r[4..7].copy_from_slice(&[fd, 0, 4]);
    assert!(io.invoke(&import, &mut cpu, &mut memory).is_err());
    assert!(state.borrow().reads.is_empty());
    call(&mut io, &mut cpu, &mut memory, 0xa0b5a7c2, &[fd, DATA, 2]);
    let import = Import {
        nid: 0x3251ea56,
        ..import
    };
    cpu.r[4..6].copy_from_slice(&[fd, 0x0a00_0000]);
    assert!(io.invoke(&import, &mut cpu, &mut memory).is_err());
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x3251ea56, &[fd, RESULT]),
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), 2);
    assert_eq!(memory.read(DATA, 2).unwrap(), b"ab");
}
#[test]
fn stat_writes_psp_layout_and_preserves_private_words() {
    let (mut io, mut cpu, mut memory, _) = setup();
    memory.fill(RESULT, 88, 0xa5).unwrap();
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xace946e8, &[PATH, RESULT]),
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap() & 0xf000, 0x2000);
    assert_eq!(memory.read_u32(RESULT + 4).unwrap(), 0x20);
    assert_eq!(memory.read_u32(RESULT + 8).unwrap(), 6);
    assert_eq!(memory.read_u32(RESULT + 12).unwrap(), 0);
    assert_eq!(memory.read(RESULT + 64, 24).unwrap(), [0xa5; 24]);
    memory.load(PATH, b"disc0:/\0").unwrap();
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xace946e8, &[PATH, RESULT]),
        INVALID
    );
}
#[test]
fn current_directory_resolves_relative_paths_and_rejects_root_escapes() {
    let (mut io, mut cpu, mut memory, _) = setup();
    memory.load(PATH, b"umd0:/PSP_GAME/USRDIR\0").unwrap();
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x55f4717d, &[PATH]), 0);
    assert_eq!(io.current_directory(), "disc0:/PSP_GAME/USRDIR");
    memory.load(PATH, b"./DATA.BIN\0").unwrap();
    let fd = open(&mut io, &mut cpu, &mut memory);
    assert!(fd < 64);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[fd, DATA, 6]),
        6
    );
    assert_eq!(normalize_path("disc0:/", "../../etc/passwd"), Err(INVALID));
    assert!(normalize_path("disc0:/", "host0:/etc/passwd").is_err());
    assert!(normalize_path("disc0:/", "disc0:\\etc").is_err());
    assert_eq!(
        normalize_path("disc0:/PSP_GAME/USRDIR", "../USRDIR/DATA.BIN").unwrap(),
        FILE
    );
}
#[test]
fn readonly_disc_rejects_write_modes_and_mutations() {
    let (mut io, mut cpu, mut memory, _) = setup();
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x109f50bc, &[PATH, 2, 0]),
        READ_ONLY
    );
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x109f50bc,
            &[PATH, 0x401, 0]
        ),
        READ_ONLY
    );
    for nid in [0xf27a9c51, 0x06a70004, 0x1117c65f, 0xb8a740f4, 0x779103a0] {
        let second = if nid == 0x779103a0 { PATH } else { 0 };
        assert_eq!(
            call(&mut io, &mut cpu, &mut memory, nid, &[PATH, second, 0]),
            READ_ONLY
        );
    }
    let fd = open(&mut io, &mut cpu, &mut memory);
    memory.load(DATA, b"write").unwrap();
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x42ec03ac, &[fd, DATA, 5]),
        BAD_FD
    );
}
#[test]
fn standard_streams_capture_real_bytes_and_stdin_consumption() {
    let (mut io, mut cpu, mut memory, _) = setup();
    memory.load(DATA, b"hello PSP").unwrap();
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x42ec03ac, &[1, DATA, 9]),
        9
    );
    assert_eq!(io.tty(), b"hello PSP");
    io.feed_stdin(b"input");
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[0, DATA, 3]),
        3
    );
    assert_eq!(memory.read(DATA, 3).unwrap(), b"inp");
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[0, DATA, 3]),
        2
    );
    assert_eq!(memory.read(DATA, 2).unwrap(), b"ut");
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[0, DATA, 3]),
        0
    );
    let import = Import {
        library: "StdioForUser".into(),
        nid: 0xa6bab2e9,
        stub: 0,
    };
    assert!(Io::supports(&import));
    io.invoke(&import, &mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.r[2], 1);
}
#[test]
fn bounded_read_file_handles_short_backend_reads_and_limits() {
    let (mut io, _, _, state) = setup();
    state.borrow_mut().chunk = Some(1);
    assert_eq!(io.read_file(FILE, 6).unwrap(), b"abcdef");
    assert_eq!(state.borrow().reads.len(), 6);
    assert_eq!(io.read_file(FILE, 5), Err(TOO_BIG));
    assert!(io.read_file("disc0:/", 100).is_err());
}

#[test]
fn module_descriptor_read_bounds_remaining_bytes_and_handles_short_reads() {
    let (mut io, mut cpu, mut memory, state) = setup();
    state.borrow_mut().chunk = Some(1);
    let fd = open(&mut io, &mut cpu, &mut memory);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6896_3324, &[fd, 2, 0]),
        2
    );
    assert_eq!(io.read_module_fd(fd, 3), Err(TOO_BIG));
    assert!(state.borrow().reads.is_empty());
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6896_3324, &[fd, 0, 1]),
        2
    );
    assert_eq!(io.read_module_fd(fd, 4).unwrap(), b"cdef");
    assert_eq!(state.borrow().reads.len(), 4);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6896_3324, &[fd, 0, 1]),
        6
    );
    assert_eq!(io.read_module_fd(fd, 4).unwrap(), []);
    assert_eq!(io.read_module_fd(0, 4), Err(BAD_FD));
    call(&mut io, &mut cpu, &mut memory, 0x810c_4bc3, &[fd]);
    assert_eq!(io.read_module_fd(fd, 4), Err(BAD_FD));
}
#[test]
fn directory_descriptors_advance_and_reject_file_operations() {
    let (mut io, mut cpu, mut memory, _) = setup();
    memory.load(PATH, b"disc0:/PSP_GAME/USRDIR\0").unwrap();
    let fd = call(&mut io, &mut cpu, &mut memory, 0xb29ddf9c, &[PATH]);
    assert_eq!(fd, 3);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xe3eb004c, &[fd, RESULT]),
        1
    );
    assert_eq!(memory.read(RESULT + 88, 9).unwrap(), b"DATA.BIN\0");
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xe3eb004c, &[fd, RESULT]),
        0
    );
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0xeb092469, &[fd]), 0);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xe3eb004c, &[fd, RESULT]),
        BAD_FD
    );
}

fn iso_both16(bytes: &mut [u8], value: u16) {
    bytes[..2].copy_from_slice(&value.to_le_bytes());
    bytes[2..4].copy_from_slice(&value.to_be_bytes());
}

fn iso_both32(bytes: &mut [u8], value: u32) {
    bytes[..4].copy_from_slice(&value.to_le_bytes());
    bytes[4..8].copy_from_slice(&value.to_be_bytes());
}

fn iso_record(name: &[u8], sector: u32, size: u32, directory: bool) -> Vec<u8> {
    let mut record = vec![0; 33 + name.len() + usize::from(name.len().is_multiple_of(2))];
    record[0] = record.len() as u8;
    iso_both32(&mut record[2..10], sector);
    iso_both32(&mut record[10..18], size);
    record[25] = if directory { 2 } else { 0 };
    iso_both16(&mut record[28..32], 1);
    record[32] = name.len() as u8;
    record[33..33 + name.len()].copy_from_slice(name);
    record
}

struct IsoFixture(std::path::PathBuf);
impl Drop for IsoFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn iso_fixture() -> IsoFixture {
    const BLOCK: usize = 2048;
    let mut bytes = vec![0; 64 * BLOCK];
    let pvd = &mut bytes[16 * BLOCK..17 * BLOCK];
    pvd[..7].copy_from_slice(b"\x01CD001\x01");
    pvd[881] = 2;
    iso_both32(&mut pvd[80..88], 64);
    iso_both16(&mut pvd[120..124], 1);
    iso_both16(&mut pvd[124..128], 1);
    iso_both16(&mut pvd[128..132], BLOCK as u16);
    pvd[156..190].copy_from_slice(&iso_record(&[0], 20, BLOCK as u32, true));
    bytes[17 * BLOCK..17 * BLOCK + 7].copy_from_slice(b"\xffCD001\x01");
    for (sector, entries) in [
        (20, vec![iso_record(b"PSP_GAME", 21, BLOCK as u32, true)]),
        (
            21,
            vec![
                iso_record(b"USRDIR", 22, BLOCK as u32, true),
                iso_record(b"SYSDIR", 24, BLOCK as u32, true),
            ],
        ),
        (22, vec![iso_record(b"DATA.BIN;1", 23, 6, false)]),
        (
            24,
            vec![
                iso_record(b"EBOOT.BIN;1", 25, 8, false),
                iso_record(b"BOOT.BIN;1", 26, 8, false),
            ],
        ),
    ] {
        let mut offset = sector * BLOCK;
        for record in entries {
            bytes[offset..offset + record.len()].copy_from_slice(&record);
            offset += record.len();
        }
    }
    bytes[23 * BLOCK..23 * BLOCK + 6].copy_from_slice(b"abcdef");
    bytes[25 * BLOCK..25 * BLOCK + 8].copy_from_slice(b"~PSPdata");
    bytes[26 * BLOCK..26 * BLOCK + 8].copy_from_slice(b"\x7fELFdata");
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let path = std::env::temp_dir().join(format!(
        "sol-psp-disc-{}-{}.iso",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&path, bytes).unwrap();
    IsoFixture(path)
}

#[test]
fn host_disc_adapter_reads_bounded_assets_and_never_maps_guest_host_paths() {
    let fixture = iso_fixture();
    let mut fs = disc_fs::DiscFs::open(&fixture.0).unwrap();
    assert_eq!(
        fs.stat(FILE).unwrap(),
        FileInfo {
            size: 6,
            is_directory: false
        }
    );
    let mut data = [0xcc; 16];
    assert_eq!(
        fs.read("umd0:/PSP_GAME/USRDIR/DATA.BIN", 2, &mut data)
            .unwrap(),
        4
    );
    assert_eq!(&data[..4], b"cdef");
    assert_eq!(&data[4..], &[0xcc; 12]);
    assert_eq!(fs.read(FILE, 50, &mut data).unwrap(), 0);
    assert_eq!(fs.write(FILE, 0, b"denied"), Err(READ_ONLY));
    assert_eq!(fs.truncate(FILE, 0), Err(READ_ONLY));
    assert!(fs.stat("host0:/etc/passwd").is_err());
    assert!(fs.stat("disc0:/../../etc/passwd").is_err());
    assert!(fs.stat("disc0:\\PSP_GAME\\USRDIR\\DATA.BIN").is_err());
    let entries = fs.list("disc0:/PSP_GAME/USRDIR").unwrap();
    assert_eq!(
        entries,
        [DirectoryEntry {
            name: "DATA.BIN".into(),
            info: FileInfo {
                size: 6,
                is_directory: false
            }
        }]
    );
    let mut io = Io::new();
    io.attach(Box::new(fs));
    assert_eq!(io.read_file(FILE, 6).unwrap(), b"abcdef");
}

#[test]
fn nobuf_disc_open_preserves_real_async_results_and_asset_bytes() {
    // Patapon's file thread opens assets with SCE_O_RDONLY | SCE_O_NOBUF.
    let fixture = iso_fixture();
    let mut io = Io::new();
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut cpu = Cpu::new(0);
    let mut memory = Memory::new();
    memory.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    for open_nid in [0x109f_50bc, 0x89aa_9906] {
        let fd = call(&mut io, &mut cpu, &mut memory, open_nid, &[PATH, 0x4001, 0]);
        assert_eq!(fd, 3);
        if open_nid == 0x89aa_9906 {
            assert_eq!(
                call(&mut io, &mut cpu, &mut memory, 0xa0b5_a7c2, &[fd, DATA, 6]),
                ASYNC_BUSY
            );
            assert_eq!(
                call(&mut io, &mut cpu, &mut memory, 0xe23e_ec33, &[fd, RESULT]),
                0
            );
            assert_eq!(memory.read_u32(RESULT).unwrap(), fd);
            assert_eq!(memory.read_u32(RESULT + 4).unwrap(), 0);
        }
        assert_eq!(
            call(&mut io, &mut cpu, &mut memory, 0xa0b5_a7c2, &[fd, DATA, 16]),
            0
        );
        assert_eq!(
            call(&mut io, &mut cpu, &mut memory, 0xe23e_ec33, &[fd, RESULT]),
            0
        );
        assert_eq!(memory.read_u32(RESULT).unwrap(), 6);
        assert_eq!(memory.read(DATA, 6).unwrap(), b"abcdef");
        assert_eq!(
            call(&mut io, &mut cpu, &mut memory, 0x6a63_8d83, &[fd, DATA, 1]),
            0
        );
        assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x810c_4bc3, &[fd]), 0);
    }
    // Supporting the buffer hint does not accept encryption or other flags
    // whose content semantics this backend cannot implement.
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x89aa_9906,
            &[PATH, 0x0400_4001, 0]
        ),
        INVALID
    );
    memory
        .load(PATH, b"disc0:/PSP_GAME/USRDIR/MISSING.BND\0")
        .unwrap();
    let fd = call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x89aa_9906,
        &[PATH, 0x4001, 0],
    );
    assert_eq!(fd, 3);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xe23e_ec33, &[fd, RESULT]),
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), NOT_FOUND);
    assert_eq!(memory.read_u32(RESULT + 4).unwrap(), u32::MAX);
}

#[test]
fn reusable_iso_metadata_keeps_program_selection_and_asset_lookup_consistent() {
    let fixture = iso_fixture();
    let mut file = std::fs::File::open(&fixture.0).unwrap();
    let executable = iso::read_program(&mut file).unwrap();
    assert_eq!(executable.bytes, b"~PSPdata");
    assert_eq!(executable.source, "PSP_GAME/SYSDIR/EBOOT.BIN");
    let boot = iso::read_boot_program(&mut file).unwrap();
    assert_eq!(boot.bytes, b"\x7fELFdata");
    let index = iso::IsoIndex::open(&mut file).unwrap();
    let entry = index
        .lookup(&mut file, "/PSP_GAME/USRDIR/DATA.BIN")
        .unwrap()
        .unwrap();
    assert_eq!(
        (entry.offset, entry.size, entry.is_directory),
        (23 * 2048, 6, false)
    );
    assert!(index.lookup(&mut file, "/../../etc/passwd").is_err());
    assert!(
        index
            .lookup(&mut file, "/PSP_GAME/missing")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        index.list(&mut file, "/PSP_GAME/USRDIR").unwrap().unwrap()[0].0,
        "DATA.BIN"
    );
}

use psp::host::storage_fs;

#[test]
fn raw_umd_identity_does_not_turn_iso_directories_into_files() {
    assert_eq!(normalize_path("disc0:/", "UMD0:").unwrap(), "umd0:");
    assert_eq!(normalize_path("disc0:/", "umd0:/").unwrap(), "disc0:/");
    let fixture = iso_fixture();
    let stick = fixture.0.with_extension("stick");
    let fs = storage_fs::GameFs::open(&fixture.0, &stick).unwrap();
    let mut io = Io::new();
    io.attach(Box::new(fs));
    let mut cpu = Cpu::new(0);
    let mut m = Memory::new();
    for path in ["disc0:/", "umd0:/", "disc0:/PSP_GAME"] {
        m.load(PATH, format!("{path}\0").as_bytes()).unwrap();
        assert_eq!(open(&mut io, &mut cpu, &mut m), io::IS_DIRECTORY);
    }
    m.load(PATH, b"umd0:\0").unwrap();
    assert_eq!(open(&mut io, &mut cpu, &mut m), 3);
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6a63_8d83, &[3, DATA, 1]),
        1
    );
    assert_eq!(
        m.read(DATA, 2048).unwrap(),
        &std::fs::read(&fixture.0).unwrap()[..2048]
    );
    std::fs::remove_dir_all(stick).unwrap();
}

#[test]
fn raw_umd_read_and_all_seek_origins_use_sectors_with_real_image_bytes() {
    let fixture = iso_fixture();
    let original = std::fs::read(&fixture.0).unwrap();
    let mut io = Io::new();
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut cpu = Cpu::new(0);
    let mut m = Memory::new();
    m.load(PATH, b"umd0:\0").unwrap();
    let fd = open(&mut io, &mut cpu, &mut m);
    assert_eq!(fd, 3);
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, 16, 0]),
        16
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6a63_8d83, &[fd, DATA, 2]),
        2
    );
    assert_eq!(m.read(DATA, 4096).unwrap(), &original[16 * 2048..18 * 2048]);
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, u32::MAX, 1]),
        17
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, u32::MAX, 2]),
        63
    );
    m.fill(DATA, 4096, 0xa5).unwrap();
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6a63_8d83, &[fd, DATA, 2]),
        1
    );
    assert_eq!(m.read(DATA, 2048).unwrap(), &original[63 * 2048..]);
    assert_eq!(m.read(DATA + 2048, 2048).unwrap(), [0xa5; 2048]);
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6a63_8d83, &[fd, DATA, 1]),
        0
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, 0, 1]),
        64
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, 10, 1]),
        74
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6a63_8d83, &[fd, DATA, 1]),
        0
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, u32::MAX, 0]),
        INVALID
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, 0, 1]),
        74
    );
    assert_eq!(io.read_module_fd(fd, 64 * 1024 * 1024), Err(0x8002_0146));
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0xace9_46e8, &[PATH, RESULT]),
        0
    );
    assert_eq!(m.read(RESULT + 8, 8).unwrap(), 64u64.to_le_bytes());
}

#[test]
fn raw_umd_validates_the_full_sector_buffer_before_any_cursor_or_guest_write() {
    let fixture = iso_fixture();
    let mut io = Io::new();
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut cpu = Cpu::new(0);
    let mut m = Memory::new();
    m.load(PATH, b"umd0:\0").unwrap();
    let fd = open(&mut io, &mut cpu, &mut m);
    let import = Import {
        library: "IoFileMgrForUser".into(),
        nid: 0x6a63_8d83,
        stub: 0,
    };
    m.fill(0x09ff_fc00, 1024, 0xa5).unwrap();
    cpu.r[4..7].copy_from_slice(&[fd, 0x09ff_fc00, 1]);
    assert!(io.invoke(&import, &mut cpu, &mut m).is_err());
    assert_eq!(m.read(0x09ff_fc00, 1024).unwrap(), [0xa5; 1024]);
    assert_eq!(call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, 0, 1]), 0);
    cpu.r[4..7].copy_from_slice(&[fd, DATA, 0x20_0000]); // 4 GiB on both hosts.
    assert!(io.invoke(&import, &mut cpu, &mut m).is_err() || cpu.r[2] == INVALID);
    assert_eq!(call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, 0, 1]), 0);
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut m,
            0x6a63_8d83,
            &[fd, DATA, u32::MAX]
        ),
        INVALID
    );
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut m,
            0x6a63_8d83,
            &[fd, 0xffff_ffff, 0]
        ),
        0
    );
    assert_eq!(call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, 0, 1]), 0);
}

#[test]
fn raw_umd_async_uses_sector_results_and_one_deferred_callback() {
    let fixture = iso_fixture();
    let original = std::fs::read(&fixture.0).unwrap();
    let mut io = Io::new();
    io.set_async_latency_us(10);
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut cpu = Cpu::new(0);
    let mut m = Memory::new();
    m.load(PATH, b"umd0:\0").unwrap();
    let fd = open(&mut io, &mut cpu, &mut m);
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, 16, 0]),
        16
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0xa12a_0514, &[fd, 42, 99]),
        0
    );
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut m,
            0xa0b5_a7c2,
            &[fd, DATA, 2],
            100,
            true
        )
        .value,
        0
    );
    m.fill(RESULT, 8, 0xa5).unwrap();
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut m,
            0x3251_ea56,
            &[fd, RESULT],
            109,
            true
        )
        .value,
        1
    );
    assert_eq!(m.read(RESULT, 8).unwrap(), [0xa5; 8]);
    assert!(io.take_callback_notifications().is_empty());
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut m,
            0xe23e_ec33,
            &[fd, RESULT],
            109,
            true
        )
        .wait_until,
        Some(110)
    );
    assert_eq!(
        timed_call(
            &mut io,
            &mut cpu,
            &mut m,
            0xe23e_ec33,
            &[fd, RESULT],
            110,
            true
        )
        .value,
        0
    );
    assert_eq!(m.read(RESULT, 8).unwrap(), 2i64.to_le_bytes());
    assert_eq!(m.read(DATA, 4096).unwrap(), &original[16 * 2048..18 * 2048]);
    assert_eq!(io.take_callback_notifications(), [(42, 99)]);
    io.advance(1000);
    assert!(io.take_callback_notifications().is_empty());
    assert_eq!(
        call(&mut io, &mut cpu, &mut m, 0x6896_3324, &[fd, 0, 1]),
        18
    );
    assert_eq!(call(&mut io, &mut cpu, &mut m, 0x810c_4bc3, &[fd]), 0);
    for flags in [2, 3, 0x201, 0x401] {
        assert_eq!(
            call(&mut io, &mut cpu, &mut m, 0x109f_50bc, &[PATH, flags, 0]),
            READ_ONLY
        );
    }
    assert_eq!(std::fs::read(&fixture.0).unwrap(), original);
}

#[test]
fn iso_stat_and_directory_private_words_report_real_lbn_and_clear_other_words() {
    let fixture = iso_fixture();
    let mut io = Io::new();
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut c = Cpu::new(0);
    let mut m = Memory::new();
    m.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    m.fill(RESULT, 352, 0xff).unwrap();
    assert_eq!(
        call(&mut io, &mut c, &mut m, 0xace9_46e8, &[PATH, RESULT]),
        0
    );
    assert_eq!(m.read_u32(RESULT + 64).unwrap(), 23);
    assert_eq!(m.read(RESULT + 68, 20).unwrap(), [0; 20]);
    assert_eq!(m.read(RESULT + 88, 4).unwrap(), [0xff; 4]);
    m.load(PATH, b"disc0:/PSP_GAME\0").unwrap();
    let fd = call(&mut io, &mut c, &mut m, 0xb29d_df9c, &[PATH]);
    assert_eq!(fd, 3);
    m.fill(RESULT, 352, 0xff).unwrap();
    assert_eq!(call(&mut io, &mut c, &mut m, 0xe3eb_004c, &[fd, RESULT]), 1);
    assert_eq!(m.read_u32(RESULT + 64).unwrap(), 22);
    assert_eq!(m.read(RESULT + 68, 20).unwrap(), [0; 20]);
    assert_eq!(m.read(RESULT + 88, 7).unwrap(), b"USRDIR\0");
    call(&mut io, &mut c, &mut m, 0xeb09_2469, &[fd]);
    m.load(PATH, b"disc0:/PSP_GAME/USRDIR\0").unwrap();
    let fd = call(&mut io, &mut c, &mut m, 0xb29d_df9c, &[PATH]);
    m.fill(RESULT, 352, 0xff).unwrap();
    assert_eq!(call(&mut io, &mut c, &mut m, 0xe3eb_004c, &[fd, RESULT]), 1);
    assert_eq!(m.read_u32(RESULT + 64).unwrap(), 23);
    assert_eq!(m.read(RESULT + 68, 20).unwrap(), [0; 20]);
    assert_eq!(m.read(RESULT + 88, 9).unwrap(), b"DATA.BIN\0");
}

#[test]
fn iso_lbn_virtual_files_read_exact_byte_extents_and_seek_without_loading_the_archive() {
    let fixture = iso_fixture();
    let mut io = Io::new();
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut c = Cpu::new(0);
    let mut m = Memory::new();
    for name in ["disc0:/sce_lbn0x17_size0x6", "disc0:/sce_lbn17_size6"] {
        m.load(PATH, format!("{name}\0").as_bytes()).unwrap();
        let fd = open(&mut io, &mut c, &mut m);
        assert_eq!(fd, 3);
        m.fill(DATA, 16, 0xcc).unwrap();
        assert_eq!(
            call(&mut io, &mut c, &mut m, 0x6a63_8d83, &[fd, DATA, 16]),
            6
        );
        assert_eq!(m.read(DATA, 6).unwrap(), b"abcdef");
        assert_eq!(m.read(DATA + 6, 10).unwrap(), [0xcc; 10]);
        assert_eq!(call(&mut io, &mut c, &mut m, 0x6896_3324, &[fd, 2, 0]), 2);
        assert_eq!(
            call(&mut io, &mut c, &mut m, 0x6a63_8d83, &[fd, DATA, 2]),
            2
        );
        assert_eq!(m.read(DATA, 2).unwrap(), b"cd");
        assert_eq!(call(&mut io, &mut c, &mut m, 0x810c_4bc3, &[fd]), 0);
    }
}

#[test]
fn iso_lbn_extent_overflow_invalid_names_and_stat_buffers_fail_before_mutation() {
    let fixture = iso_fixture();
    let mut fs = disc_fs::DiscFs::open(&fixture.0).unwrap();
    for name in [
        "disc0:/sce_lbn0x40_size1",
        "disc0:/sce_lbn0x3f_size0x801",
        "disc0:/sce_lbn0xffffffff_size1",
        "disc0:/sce_lbn1_size0xffffffff",
    ] {
        assert!(fs.stat(name).is_err(), "{name}");
    }
    for name in [
        "disc0:/sce_lbn_size1",
        "disc0:/sce_lbnxyz_size1",
        "disc0:/sce_lbn1_size",
        "disc0:/sce_lbn1_size1/trailing",
        "disc0:/sce_lbn0000000001_size1",
    ] {
        assert!(fs.stat(name).is_err(), "{name}");
    }
    let mut io = Io::new();
    io.attach(Box::new(fs));
    let mut c = Cpu::new(0);
    let mut m = Memory::new();
    m.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    let address = 0x09ff_ffb0;
    m.fill(address, 80, 0xa5).unwrap();
    c.r[4..6].copy_from_slice(&[PATH, address]);
    assert!(
        io.invoke(
            &Import {
                library: "IoFileMgrForUser".into(),
                nid: 0xace9_46e8,
                stub: 0
            },
            &mut c,
            &mut m
        )
        .is_err()
    );
    assert_eq!(m.read(address, 80).unwrap(), [0xa5; 80]);
}

#[test]
fn game_data_disc_open_preserves_real_bytes_seek_async_and_unknown_flag_errors() {
    // Actual Ghost of Sparta opens ATT_000_STARTSCREEN.BIN with0x40000001.
    // uOFW SCE_FGAMEDATA does not change ISOFS read units or request decryption.
    let (mut io, mut cpu, mut memory, state) = setup();
    let fd = call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x109f50bc,
        &[PATH, 0x40000001, 0],
    );
    assert_eq!(fd, 3);
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6a638d83, &[fd, DATA, 4]),
        4
    );
    assert_eq!(memory.read(DATA, 4).unwrap(), b"abcd");
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x68963324, &[fd, 1, 0]),
        1
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0xa0b5a7c2, &[fd, DATA, 9]),
        0
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x3251ea56, &[fd, RESULT]),
        0
    );
    assert_eq!(memory.read_u32(RESULT).unwrap(), 5);
    assert_eq!(memory.read(DATA, 5).unwrap(), b"bcdef");
    assert_eq!(
        state.borrow().reads.iter().map(|r| r.1).collect::<Vec<_>>(),
        [0, 1]
    );
    for flags in [0x04000001, 0x20000001, 0x80000001, 0x40000000] {
        assert_eq!(
            call(
                &mut io,
                &mut cpu,
                &mut memory,
                0x109f50bc,
                &[PATH, flags, 0]
            ),
            INVALID
        );
    }
}

#[test]
fn ioctl_seeks_a_disc_file_and_reports_the_sector_size_and_position() {
    let fixture = iso_fixture();
    let mut io = Io::new();
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    memory.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    let fd = open(&mut io, &mut cpu, &mut memory);
    let seek = |io: &mut Io, cpu: &mut Cpu, memory: &mut Memory, offset: i64, whence: u32, length: u32| {
        memory.load(DATA + 0x100, &offset.to_le_bytes()).unwrap();
        memory.write_u32(DATA + 0x108, 0).unwrap();
        memory.write_u32(DATA + 0x10c, whence).unwrap();
        call(io, cpu, memory, 0x6363_2449, &[fd, 0x0101_0005, DATA + 0x100, length, 0, 0])
    };
    // Four bytes are enough as a length: the whole 16-byte record is read anyway (PPSSPP).
    assert_eq!(seek(&mut io, &mut cpu, &mut memory, 4, 0, 4), 0);
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x6363_2449, &[fd, 0x0102_0004, 0, 0, RESULT, 4]), 0);
    assert_eq!(memory.read_u32(RESULT).unwrap(), 4);
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x6a63_8d83, &[fd, DATA, 2]), 2);
    assert_eq!(memory.read(DATA, 2).unwrap(), b"ef");
    assert_eq!(seek(&mut io, &mut cpu, &mut memory, -1, 2, 16), 0);
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x6a63_8d83, &[fd, DATA, 4]), 1);
    // To the very end is allowed, beyond either end is an I/O error, a short record is invalid.
    assert_eq!(seek(&mut io, &mut cpu, &mut memory, 0, 2, 16), 0);
    assert_eq!(seek(&mut io, &mut cpu, &mut memory, 1, 2, 16), io::IO_ERROR);
    assert_eq!(seek(&mut io, &mut cpu, &mut memory, -1, 0, 16), io::IO_ERROR);
    assert_eq!(seek(&mut io, &mut cpu, &mut memory, 0, 0, 3), INVALID);
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x6363_2449, &[fd, 0x0102_0003, 0, 0, RESULT, 4]), 0);
    assert_eq!(memory.read_u32(RESULT).unwrap(), 2048);
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x6363_2449, &[fd, 0x0102_0004, 0, 0, RESULT, 3]), INVALID);
}

#[test]
fn the_umd_drive_answers_its_type_sectors_and_read_ahead_on_each_of_its_names() {
    let fixture = iso_fixture();
    let mut io = Io::new();
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    let sectors = (std::fs::metadata(&fixture.0).unwrap().len() / 2048) as u32;
    for name in ["umd0:", "umd1:", "umd:"] {
        memory.load(PATH, format!("{name}\0").as_bytes()).unwrap();
        let devctl = |io: &mut Io, cpu: &mut Cpu, memory: &mut Memory, command: u32, input: u32, output: u32| {
            call(io, cpu, memory, 0x54f5_fb11, &[PATH, command, DATA, input, RESULT, output])
        };
        memory.load(RESULT, &[0xff; 8]).unwrap();
        assert_eq!(devctl(&mut io, &mut cpu, &mut memory, 0x01f2_0001, 0, 8), 0);
        assert_eq!(memory.read_u32(RESULT + 4).unwrap(), 0x10, "a game disc");
        assert_eq!(devctl(&mut io, &mut cpu, &mut memory, 0x01f2_0002, 0, 4), 0);
        assert_eq!(memory.read_u32(RESULT).unwrap(), 0x10);
        assert_eq!(devctl(&mut io, &mut cpu, &mut memory, 0x01f2_0003, 4, 4), 0);
        assert_eq!(memory.read_u32(RESULT).unwrap(), sectors - 1);
        // Patapon's read-ahead before it reads its data: {0, sector, 0, sectors}.
        memory.load(DATA, &[0, 0, 0, 0, 0x1b, 0x5c, 0, 0, 0, 0, 0, 0, 0xc0, 2, 0, 0]).unwrap();
        for command in [0x01f1_00a3, 0x01f1_00a4, 0x01f3_00a7, 0x01f3_00a8, 0x01f3_00a9] {
            assert_eq!(devctl(&mut io, &mut cpu, &mut memory, command, 16, 0), 0, "{command:#x}");
            assert_eq!(devctl(&mut io, &mut cpu, &mut memory, command, 3, 0), 0x8022_0081, "{command:#x}");
        }
        memory.write_u32(RESULT, 0).unwrap();
        assert_eq!(devctl(&mut io, &mut cpu, &mut memory, 0x01f3_00a5, 16, 4), 0);
        assert_eq!(memory.read_u32(RESULT).unwrap(), 1);
        assert_eq!(devctl(&mut io, &mut cpu, &mut memory, 0x01f2_0001, 0, 4), 0x8022_0081);
        assert_eq!(devctl(&mut io, &mut cpu, &mut memory, 0xdead_beef, 16, 4), io::NOT_SUPPORTED);
    }
}

#[test]
fn disc_reads_open_with_bits_16_to_19_set_and_other_unknown_bits_stay_invalid() {
    let fixture = iso_fixture();
    let mut io = Io::new();
    io.attach(Box::new(disc_fs::DiscFs::open(&fixture.0).unwrap()));
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    memory.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    // Star Wars: Battlefront II opens its sce_lbn files with 0x000f0001.
    for open in [0x109f_50bc, 0x89aa_9906] {
        let fd = call(&mut io, &mut cpu, &mut memory, open, &[PATH, 0x000f_0001, 0]);
        assert!(fd < 0x8000_0000, "{open:#x}: {fd:#x}");
        if open == 0x89aa_9906 {
            assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x3251_ea56, &[fd, DATA]), 0);
            assert!(memory.read_u32(DATA).unwrap() < 0x8000_0000, "the asynchronous open succeeded");
        }
        assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x810c_4bc3, &[fd]), 0);
    }
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x109f_50bc, &[PATH, 0x0010_0001, 0]), INVALID);
}
