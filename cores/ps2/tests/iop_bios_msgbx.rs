//! thmsgbx through a guest IRX: messages queue by their priority byte, a polled box answers
//! KE_MBOX_NOMSG when empty, a receiver blocks until another thread sends, and a deleted box is
//! unknown. Jak and Daxter's OVERLORD.IRX creates, sends to and polls such a box.
#[path = "support/irx.rs"]
mod irx;

use irx::{Import, imm, jal, li, load, mov, ptr, save};
use ps2::{Memory, iop_bios::ModuleState, iop_hle::IopHle};

const CHILD: u32 = 0x300;
const MBX_PARAM: u32 = 0x1000;
const THREAD_PARAM: u32 = 0x1010;
const MBX: u32 = 0x1030;
const SLOT: u32 = 0x1034;
const R_CREATE: u32 = 0x1038;
const R_EMPTY: u32 = 0x103c;
const STATUS: u32 = 0x1040; // seven words
const R_FIRST: u32 = 0x1060;
const R_SECOND: u32 = 0x1064;
const R_THIRD: u32 = 0x1068;
const R_RECEIVE: u32 = 0x106c;
const R_SENT: u32 = 0x1070;
const R_STATUS: u32 = 0x1074;
const R_DELETE: u32 = 0x1078;
const R_GONE: u32 = 0x107c;
const R_WAITING: u32 = 0x1080;
const R_THREAD: u32 = 0x1084;
const MESSAGES: [u32; 4] = [0x700, 0x710, 0x720, 0x730];

#[test]
fn a_guest_sends_polls_and_blocks_on_a_message_box() {
    let mut memory = Memory::new();
    let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
    let id = hle.load_module(&mut memory, &module()).unwrap();
    let base = hle.bios().module_status(id).unwrap().base;
    hle.start_module(&mut memory, id, &[]).unwrap();
    let get =
        |memory: &Memory, offset: u32| memory.read_u32(0x1c00_0000 | (base + offset)).unwrap();
    let mut finished = false;
    for _ in 0..50_000 {
        hle.advance_bios(&mut memory, 1).unwrap();
        if hle.bios().module_status(id).unwrap().state == ModuleState::Returned(0) {
            finished = true;
            break;
        }
    }
    assert!(
        finished,
        "the module did not finish; create {:#x} thread {:#x} waiting {:#x}",
        get(&memory, R_CREATE),
        get(&memory, R_THREAD),
        get(&memory, R_WAITING)
    );
    assert!((get(&memory, R_CREATE) as i32) > 0);
    assert_eq!(get(&memory, R_EMPTY) as i32, -424, "KE_MBOX_NOMSG");
    // Three queued messages, B (priority 2) in front.
    assert_eq!(get(&memory, R_STATUS), 0);
    let status: Vec<u32> = (0..7).map(|i| get(&memory, STATUS + 4 * i)).collect();
    assert_eq!(status[0], 5, "attr");
    assert_eq!(status[2], 0, "waiting threads");
    assert_eq!(status[3], 3, "queued messages");
    assert_eq!(status[4], base + MESSAGES[1], "the next one is B");
    assert_eq!(get(&memory, R_FIRST), base + MESSAGES[1]);
    assert_eq!(get(&memory, R_SECOND), base + MESSAGES[0]);
    assert_eq!(get(&memory, R_THIRD), base + MESSAGES[2]);
    // The receiver blocked, the sender woke it, and the message landed where it asked.
    assert_eq!(get(&memory, R_SENT), 0);
    assert_eq!(get(&memory, R_WAITING), 0);
    assert_eq!(get(&memory, R_RECEIVE), base + MESSAGES[3]);
    assert_eq!(get(&memory, R_DELETE), 0);
    assert_eq!(get(&memory, R_GONE) as i32, -410, "KE_UNKNOWN_MBXID");
}

/// The module. Its parameter blocks live in bss, so its first instructions store them; the
/// messages' priority bytes are data.
fn module() -> Vec<u8> {
    let mbx = Import::new(0x500, b"thmsgbx", 0x101, &[4, 5, 6, 8, 9, 11]);
    let thbase = Import::new(0x580, b"thbase", 0x102, &[4, 6]);
    let (create, delete, send, receive, poll, refer) = (4, 5, 6, 8, 9, 11);
    let [a, b, c, d] = MESSAGES;
    let mut entry = vec![mov(23, 31)];
    let mut step = |words: &[u32]| entry.extend_from_slice(words);
    // MBX_PARAM {MBA_THPRI | MBA_MSPRI, 0}; THREAD_PARAM {TH_C, 0, (entry), 0x800, priority 100}.
    step(&[imm(9, 0, 8, 5), save(8, MBX_PARAM), save(0, MBX_PARAM + 4)]);
    step(&li(8, 0x0200_0000));
    step(&[save(8, THREAD_PARAM), save(0, THREAD_PARAM + 4)]);
    step(&[imm(9, 0, 8, 0x800), save(8, THREAD_PARAM + 12)]);
    step(&[imm(9, 0, 8, 100), save(8, THREAD_PARAM + 16)]);
    step(&[
        ptr(4, MBX_PARAM),
        jal(mbx.stub(create)),
        0,
        save(2, MBX),
        save(2, R_CREATE),
    ]);
    step(&[
        ptr(4, SLOT),
        load(5, MBX),
        jal(mbx.stub(poll)),
        0,
        save(2, R_EMPTY),
    ]);
    for message in [a, b, c] {
        step(&[load(4, MBX), ptr(5, message), jal(mbx.stub(send)), 0]);
    }
    step(&[
        load(4, MBX),
        ptr(5, STATUS),
        jal(mbx.stub(refer)),
        0,
        save(2, R_STATUS),
    ]);
    for result in [R_FIRST, R_SECOND, R_THIRD] {
        step(&[
            ptr(4, SLOT),
            load(5, MBX),
            jal(mbx.stub(poll)),
            0,
            load(8, SLOT),
            0,
            save(8, result),
        ]);
    }
    step(&[
        ptr(8, CHILD),
        save(8, THREAD_PARAM + 8),
        ptr(4, THREAD_PARAM),
        jal(thbase.stub(4)),
        0,
        save(2, R_THREAD),
        mov(4, 2),
        imm(9, 0, 5, 0),
        jal(thbase.stub(6)),
        0,
        ptr(4, SLOT),
        load(5, MBX),
        jal(mbx.stub(receive)),
        0,
        save(2, R_WAITING),
        load(8, SLOT),
        0,
        save(8, R_RECEIVE),
    ]);
    step(&[load(4, MBX), jal(mbx.stub(delete)), 0, save(2, R_DELETE)]);
    step(&[
        ptr(4, SLOT),
        load(5, MBX),
        jal(mbx.stub(poll)),
        0,
        save(2, R_GONE),
    ]);
    step(&[imm(9, 0, 2, 0), irx::RETURN[0], irx::RETURN[1]]);
    assert!(entry.len() * 4 < CHILD as usize);
    let child = vec![
        mov(23, 31),
        load(4, MBX),
        ptr(5, d),
        jal(mbx.stub(send)),
        0,
        save(2, R_SENT),
        irx::RETURN[0],
        irx::RETURN[1],
    ];
    let data = [(a + 4, 5), (b + 4, 2), (c + 4, 5), (d + 4, 0)];
    irx::build(&[(0, entry), (CHILD, child)], &[mbx, thbase], &data)
}
