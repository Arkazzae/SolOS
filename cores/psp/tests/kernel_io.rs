use psp::io::{FileInfo, FileSystem, NOT_FOUND};
use psp::kernel::{CALLBACK_RETURN, Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory, StepOutcome};

const ENTRY: u32 = 0x0880_4000;
const CALLBACK: u32 = ENTRY + 0x100;
const PATH: u32 = ENTRY + 0x1000;
const NAME: u32 = ENTRY + 0x1100;
const RESULT: u32 = ENTRY + 0x1200;
const FLAG: u32 = ENTRY + 0x1300;
const DATA: u32 = ENTRY + 0x1400;
const FILE: &str = "disc0:/PSP_GAME/USRDIR/DATA_CMN.BND";

#[derive(Debug)]
struct Files;
impl FileSystem for Files {
    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        if path == FILE {
            Ok(FileInfo {
                size: 6,
                is_directory: false,
            })
        } else {
            Err(NOT_FOUND)
        }
    }
    fn read(&mut self, path: &str, offset: u64, output: &mut [u8]) -> Result<usize, u32> {
        self.stat(path)?;
        let offset = offset.min(6) as usize;
        let size = output.len().min(6 - offset);
        output[..size].copy_from_slice(&b"assets"[offset..offset + size]);
        Ok(size)
    }
}

fn setup() -> (Kernel, Cpu, Memory) {
    let mut memory = Memory::new();
    let mut cpu = Cpu::new(ENTRY);
    for (index, word) in [
        0x3c08_0880,
        0x3508_5300,
        0x2409_0001,
        0xad09_0000,
        0x2402_0000,
        0x03e0_0008,
        0,
    ]
    .into_iter()
    .enumerate()
    {
        memory.write_u32(CALLBACK + index as u32 * 4, word).unwrap();
    }
    memory.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    memory.load(NAME, b"file callback\0").unwrap();
    memory.fill(RESULT, 8, 0xa5).unwrap();
    let mut kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x4000,
            flags: 7,
        }],
        ENTRY + 0x2000,
    )
    .unwrap();
    kernel.io.attach(Box::new(Files));
    kernel.io.set_async_latency_us(50);
    (kernel, cpu, memory)
}

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, library: &str, nid: u32, args: &[u32]) -> u32 {
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: library.into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import));
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

fn registered_open(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) -> u32 {
    let cb = call(
        k,
        c,
        m,
        "ThreadManForUser",
        0xe81c_af8f,
        &[NAME, CALLBACK, 123],
    );
    let fd = call(k, c, m, "IoFileMgrForUser", 0x89aa_9906, &[PATH, 0x4001, 0]);
    assert_eq!(fd, 3);
    assert_eq!(
        call(k, c, m, "IoFileMgrForUser", 0xa12a_0514, &[fd, cb, 456]),
        0
    );
    assert_eq!(k.io.next_async_deadline(), Some(50));
    assert_eq!(k.clock_us, 0);
    fd
}

fn execute_callback(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) {
    assert_eq!(c.pc, CALLBACK);
    for _ in 0..16 {
        if c.pc == CALLBACK_RETURN {
            k.handle_callback_return(c, m).unwrap();
            assert_eq!(m.read_u32(FLAG).unwrap(), 1);
            return;
        }
        assert_eq!(c.step(m).unwrap(), StepOutcome::Executed);
    }
    panic!("guest I/O callback did not return");
}

#[test]
fn sleeping_callback_owner_advances_idle_time_to_the_io_completion_once() {
    let (mut k, mut c, mut m) = setup();
    let fd = registered_open(&mut k, &mut c, &mut m);
    c.jump(ENTRY + 0x300);
    c.r[16] = 0xfeed_beef;
    call(&mut k, &mut c, &mut m, "ThreadManForUser", 0x8282_6f70, &[]);
    assert_eq!(k.clock_us, 50);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(
        *k.threads().next().unwrap().effective_wait_state(),
        ThreadState::Sleeping
    );
    assert_eq!(m.read(RESULT, 8).unwrap(), [0xa5; 8]);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(&c.r[4..7], &[1, 456, 123]);
    // The callback can consume this completed result without blocking.
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "IoFileMgrForUser",
            0xe23e_ec33,
            &[fd, RESULT]
        ),
        0
    );
    assert_eq!(m.read_u32(RESULT).unwrap(), fd);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0xd59e_ad2f,
            &[1],
        ),
        0x8002_0197
    );
    // Preserve the idle completion jump, then start a real worker to wake the
    // owner after the callback returns to its still-pending SleepThreadCB.
    let worker = call(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0x446d_8de6,
        &[NAME, ENTRY + 0x200, 0x30, 0x1000, 0, 0],
    );
    assert!((0x100..0x8000_0000).contains(&worker));
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0xf475_845d,
            &[worker, 0, 0]
        ),
        0
    );
    assert_eq!(k.current_thread(), 1);
    assert_eq!(k.clock_us, 50);
    execute_callback(&mut k, &mut c, &mut m);
    assert_eq!(k.current_thread(), worker);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Sleeping
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0xd59e_ad2f,
            &[1]
        ),
        0
    );
    assert_eq!(k.current_thread(), 1);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
    assert_eq!(c.pc, ENTRY + 0x300);
    assert_eq!(c.r[16], 0xfeed_beef);
    k.advance_cycles(100_000);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(
        call(&mut k, &mut c, &mut m, "ThreadManForUser", 0x349d_6d6c, &[]),
        0
    );
    assert_ne!(c.pc, CALLBACK);
}

#[test]
fn wait_async_cb_retries_after_completion_and_executes_the_registered_guest_callback() {
    let (mut k, mut c, mut m) = setup();
    let fd = registered_open(&mut k, &mut c, &mut m);
    call(
        &mut k,
        &mut c,
        &mut m,
        "IoFileMgrForUser",
        0x35db_d746,
        &[fd, RESULT],
    );
    assert_eq!(k.clock_us, 50);
    assert_eq!(c.pc, ENTRY); // The host retries the original import stub.
    assert_eq!(m.read(RESULT, 8).unwrap(), [0xa5; 8]);
    call(
        &mut k,
        &mut c,
        &mut m,
        "IoFileMgrForUser",
        0x35db_d746,
        &[fd, RESULT],
    );
    assert_eq!(m.read_u32(RESULT).unwrap(), fd);
    assert_eq!(&c.r[4..7], &[1, 456, 123]);
    execute_callback(&mut k, &mut c, &mut m);
    assert_eq!(c.r[2], 0);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "IoFileMgrForUser",
            0x6a63_8d83,
            &[fd, DATA, 6]
        ),
        6
    );
    assert_eq!(m.read(DATA, 6).unwrap(), b"assets");
    assert_eq!(
        call(&mut k, &mut c, &mut m, "ThreadManForUser", 0x349d_6d6c, &[]),
        0
    );
    assert_ne!(c.pc, CALLBACK);
}

#[test]
fn unrelated_io_completion_does_not_hide_a_later_delay_deadline() {
    let (mut k, mut c, mut m) = setup();
    let fd = call(
        &mut k,
        &mut c,
        &mut m,
        "IoFileMgrForUser",
        0x89aa_9906,
        &[PATH, 1, 0],
    );
    assert_eq!(k.io.next_async_deadline(), Some(50));
    c.jump(ENTRY + 0x300);
    c.r[16] = 0xfeed_beef;
    call(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0xcead_eb47,
        &[181],
    );
    assert_eq!(k.clock_us, 181);
    assert_eq!(k.io.next_async_deadline(), None);
    assert_eq!(k.current_thread(), 1);
    assert!(k.running());
    assert_eq!(c.pc, ENTRY + 0x300);
    assert_eq!(c.r[16], 0xfeed_beef);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "IoFileMgrForUser",
            0x3251_ea56,
            &[fd, RESULT]
        ),
        0
    );
    assert_eq!(m.read_u32(RESULT).unwrap(), fd);
}

#[test]
fn wait_async_passes_an_unrelated_earlier_completion_before_retrying_its_own_import() {
    let (mut k, mut c, mut m) = setup();
    let earlier = call(
        &mut k,
        &mut c,
        &mut m,
        "IoFileMgrForUser",
        0x89aa_9906,
        &[PATH, 1, 0],
    );
    k.io.set_async_latency_us(181);
    let awaited = call(
        &mut k,
        &mut c,
        &mut m,
        "IoFileMgrForUser",
        0x89aa_9906,
        &[PATH, 1, 0],
    );
    assert_ne!(earlier, awaited);
    call(
        &mut k,
        &mut c,
        &mut m,
        "IoFileMgrForUser",
        0xe23e_ec33,
        &[awaited, RESULT],
    );
    assert_eq!(k.clock_us, 181);
    assert!(k.running());
    assert_eq!(c.pc, ENTRY);
    assert_eq!(m.read(RESULT, 8).unwrap(), [0xa5; 8]);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "IoFileMgrForUser",
            0xe23e_ec33,
            &[awaited, RESULT]
        ),
        0
    );
    assert_eq!(m.read_u32(RESULT).unwrap(), awaited);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "IoFileMgrForUser",
            0x3251_ea56,
            &[earlier, RESULT]
        ),
        0
    );
    assert_eq!(m.read_u32(RESULT).unwrap(), earlier);
}

#[test]
fn a_semaphore_without_a_deadline_remains_waiting_after_unobserved_io_is_drained() {
    for pending_io in [false, true] {
        let (mut k, mut c, mut m) = setup();
        let sem = call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0xd6da_4ba1,
            &[NAME, 0, 0, 1, 0],
        );
        if pending_io {
            call(
                &mut k,
                &mut c,
                &mut m,
                "IoFileMgrForUser",
                0x89aa_9906,
                &[PATH, 1, 0],
            );
        }
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0x4e3a_1105,
            &[sem, 1, 0],
        );
        assert!(!k.running());
        assert_eq!(k.clock_us, if pending_io { 50 } else { 0 });
        assert_eq!(k.io.next_async_deadline(), None);
        assert_eq!(
            *k.threads().next().unwrap().effective_wait_state(),
            ThreadState::WaitingSema { id: sem, count: 1 }
        );
    }
}

#[test]
fn already_due_delay_is_drained_without_advancing_to_later_io_and_exited_threads_do_not_fast_forward()
 {
    let (mut k, mut c, mut m) = setup();
    call(
        &mut k,
        &mut c,
        &mut m,
        "IoFileMgrForUser",
        0x89aa_9906,
        &[PATH, 1, 0],
    );
    call(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0xcead_eb47,
        &[0],
    );
    assert_eq!(k.clock_us, 0);
    assert!(k.running());
    assert_eq!(k.io.next_async_deadline(), Some(50));
    c.r[2] = 0;
    k.handle_return(&mut c, &mut m).unwrap();
    assert_eq!(k.exit_status, Some(0));
    assert_eq!(k.clock_us, 0);
    assert_eq!(k.io.next_async_deadline(), Some(50));
}
