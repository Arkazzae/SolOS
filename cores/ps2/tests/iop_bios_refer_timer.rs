//! ReferHardTimer (timrman export 5) finds a reserved timer that is running with a given mode,
//! source and width: Maximo's sound driver looks for the timer another module started.
#[path = "support/irx.rs"]
mod irx;

use irx::{Import, jal, li, mov, save};
use ps2::{
    Memory,
    iop_bios::ModuleState,
    iop_hle::IopHle,
    iop_timrman::{KE_ILLEGAL_TIMERID, KE_NO_TIMER, timer_id},
};

const TIMER: u32 = 0x1000;
const R_BEFORE: u32 = 0x1004;
const R_FOUND: u32 = 0x1008;
const R_WIDTH: u32 = 0x100c;
const R_MODE: u32 = 0x1010;
const R_SOURCE: u32 = 0x1014;
const R_STOPPED: u32 = 0x1018;
const R_COUNTER: u32 = 0x101c;
const R_COMPARE: u32 = 0x1020;
const R_MODE_BACK: u32 = 0x1024;
const R_STATUS: u32 = 0x1028;
const R_BAD_ID: u32 = 0x102c;
const R_RETNEG: u32 = 0x1030;

fn module() -> Vec<u8> {
    let timrman = Import::new(
        0x500,
        b"timrman",
        0x103,
        &[4, 5, 7, 8, 9, 10, 11, 12, 17, 19],
    );
    let refer = |source, size, mode, mask, result| {
        let mut code = Vec::new();
        code.extend(li(4, source));
        code.extend(li(5, size));
        code.extend(li(6, mode));
        code.extend(li(7, mask));
        code.extend([jal(timrman.stub(5)), 0, save(2, result)]);
        code
    };
    let set_mode = |mode| {
        let mut code = vec![mov(4, 16)];
        code.extend(li(5, mode));
        code.extend([jal(timrman.stub(7)), 0]);
        code
    };
    // ordinal(timer, value) saved to `result`; the timer is in s0.
    let with_value = |ordinal, value, result| {
        let mut code = vec![mov(4, 16)];
        code.extend(li(5, value));
        code.extend([jal(timrman.stub(ordinal)), 0, save(2, result)]);
        code
    };
    let get = |ordinal, result| vec![mov(4, 16), jal(timrman.stub(ordinal)), 0, save(2, result)];
    let mut entry = vec![mov(23, 31)];
    // AllocHardTimer(source 1, 16 bits, prescale 1): timer 2.
    entry.extend(li(4, 1));
    entry.extend(li(5, 16));
    entry.extend(li(6, 1));
    entry.extend([jal(timrman.stub(4)), 0, mov(16, 2), save(2, TIMER)]);
    // Reserved but not running: nothing to find.
    entry.extend(refer(1, 16, 0x80, 0x80, R_BEFORE));
    entry.extend(set_mode(0x180));
    entry.extend(refer(1, 16, 0x80, 0x80, R_FOUND));
    entry.extend(refer(1, 32, 0x80, 0x80, R_WIDTH));
    entry.extend(refer(1, 16, 0, 0x80, R_MODE));
    entry.extend(refer(2, 16, 0x80, 0x80, R_SOURCE));
    // The getters: the compare value and mode that were set, the counter near the one that was
    // set, the status register carrying the mode bits.
    entry.extend(with_value(11, 0x4321, R_COMPARE));
    entry.extend(get(12, R_COMPARE));
    entry.extend(with_value(9, 0x1234, R_COUNTER));
    entry.extend(get(10, R_COUNTER));
    entry.extend(get(17, R_MODE_BACK));
    entry.extend(get(8, R_STATUS));
    let mut bad = li(4, 0x0bad_0000).to_vec();
    bad.extend([jal(timrman.stub(17)), 0, save(2, R_BAD_ID)]);
    entry.extend(bad);
    entry.extend([jal(timrman.stub(19)), 0, save(2, R_RETNEG)]);
    entry.extend(set_mode(0));
    entry.extend(refer(1, 16, 0, 0, R_STOPPED));
    entry.extend([irx::imm(9, 0, 2, 0), irx::RETURN[0], irx::RETURN[1]]);
    irx::build(&[(0, entry)], &[timrman], &[])
}

#[test]
fn refer_hard_timer_finds_the_running_timer_that_matches_and_no_other() {
    let mut memory = Memory::new();
    let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
    let id = hle.load_module(&mut memory, &module()).unwrap();
    let base = hle.bios().module_status(id).unwrap().base;
    hle.start_module(&mut memory, id, &[]).unwrap();
    for _ in 0..2_000 {
        hle.advance_bios(&mut memory, 1).unwrap();
        if hle.bios().module_status(id).unwrap().state == ModuleState::Returned(0) {
            break;
        }
    }
    assert_eq!(
        hle.bios().module_status(id).unwrap().state,
        ModuleState::Returned(0)
    );
    let get = |offset: u32| memory.read_u32(0x1c00_0000 | (base + offset)).unwrap();
    let timer = timer_id(2).unwrap();
    assert_eq!(get(TIMER), timer);
    assert_eq!(get(R_BEFORE) as i32, KE_NO_TIMER);
    assert_eq!(get(R_FOUND), timer);
    assert_eq!(
        get(R_WIDTH) as i32,
        KE_NO_TIMER,
        "a 32-bit timer was asked for"
    );
    assert_eq!(get(R_MODE) as i32, KE_NO_TIMER, "the mode bits differ");
    assert_eq!(get(R_SOURCE) as i32, KE_NO_TIMER, "another clock source");
    assert_eq!(get(R_COMPARE), 0x4321);
    assert!((0x1234..0x1234 + 0x400).contains(&get(R_COUNTER)));
    assert_eq!(get(R_MODE_BACK), 0x180);
    assert_eq!(get(R_STATUS) & 0x180, 0x180);
    assert_eq!(get(R_BAD_ID) as i32, KE_ILLEGAL_TIMERID);
    assert_eq!(get(R_RETNEG) as i32, -1);
    assert_eq!(
        get(R_STOPPED) as i32,
        KE_NO_TIMER,
        "a stopped timer is not found"
    );
}
