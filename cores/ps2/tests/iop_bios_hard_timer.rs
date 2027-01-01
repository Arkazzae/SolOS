//! timrman's callback layer through a guest IRX: SetTimerHandler, SetupHardTimer, StartHardTimer
//! and StopHardTimer drive a real IOP counter whose IRQ runs the guest handler through Intrman.
#[path = "support/irx.rs"]
mod irx;

use irx::{GP, Import, imm, jal, li, load, mov, ptr, save};
use ps2::{
    Memory,
    iop_bios::ModuleState,
    iop_hle::IopHle,
    iop_timrman::{KE_ILLEGAL_MODE, KE_TIMER_NOT_INUSE, KE_TIMER_NOT_SETUP, timer_id},
};

const HANDLER: u32 = 0x300;
const TIMER: u32 = 0x1000;
const R_SET: u32 = 0x1004;
const R_START_EARLY: u32 = 0x1008;
const R_BAD_MODE: u32 = 0x100c;
const R_SETUP: u32 = 0x1010;
const R_START: u32 = 0x1014;
const COUNT: u32 = 0x1018;
const ARG: u32 = 0x101c;
const HANDLER_GP: u32 = 0x1020;
const R_STOP: u32 = 0x1024;
const R_FREE: u32 = 0x1028;
const R_BUSY: u32 = 0x102c;

fn module() -> Vec<u8> {
    let timrman = Import::new(0x500, b"timrman", 0x103, &[4, 6, 20, 22, 23, 24]);
    let call = |ordinal| jal(timrman.stub(ordinal));
    let mut entry = vec![mov(23, 31)];
    // AllocHardTimer(source 1, 16 bits, prescale 1): timer 2.
    entry.extend(li(4, 1));
    entry.extend(li(5, 16));
    entry.extend(li(6, 1));
    entry.extend([call(4), 0, mov(16, 2), save(2, TIMER)]);
    // StartHardTimer before SetupHardTimer: not set up.
    entry.extend([mov(4, 16), call(23), 0, save(2, R_START_EARLY)]);
    // SetTimerHandler(timer, compare 3, handler, argument).
    entry.extend([mov(4, 16)]);
    entry.extend(li(5, 3));
    entry.extend([ptr(6, HANDLER)]);
    entry.extend(li(7, 0x1234));
    entry.extend([call(20), 0, save(2, R_SET)]);
    // SetupHardTimer with a mode the SDK refuses, then the real one: system clock, mode 0, /8.
    entry.extend([mov(4, 16)]);
    entry.extend(li(5, 1));
    entry.extend(li(6, 2));
    entry.extend(li(7, 8));
    entry.extend([call(22), 0, save(2, R_BAD_MODE)]);
    entry.extend([mov(4, 16)]);
    entry.extend(li(5, 1));
    entry.extend(li(6, 0));
    entry.extend(li(7, 8));
    entry.extend([call(22), 0, save(2, R_SETUP)]);
    entry.extend([mov(4, 16), call(23), 0, save(2, R_START)]);
    // A running timer takes no new handler.
    entry.extend([mov(4, 16)]);
    entry.extend(li(5, 9));
    entry.extend([ptr(6, HANDLER)]);
    entry.extend(li(7, 0));
    entry.extend([call(20), 0, save(2, R_BUSY)]);
    // Wait for the handler to have run three times.
    entry.extend([load(8, COUNT), 0, imm(0xa, 8, 9, 3), imm(5, 9, 0, -4), 0]);
    // The third handler returned zero, which stopped the timer by itself.
    entry.extend([mov(4, 16), call(24), 0, save(2, R_STOP)]);
    entry.extend([mov(4, 16), call(6), 0, save(2, R_FREE)]);
    entry.extend([imm(9, 0, 2, 0), irx::RETURN[0], irx::RETURN[1]]);
    assert!(entry.len() * 4 < HANDLER as usize);
    // The handler: count the call, keep its argument and GP, answer 0x100 (the next compare
    // value, far enough ahead of the counter) for the first two calls and 0 for the third.
    let handler = vec![
        load(8, COUNT),
        0,
        imm(9, 8, 8, 1),
        save(8, COUNT),
        save(4, ARG),
        save(28, HANDLER_GP),
        imm(0xa, 8, 9, 3),
        0x03e0_0008,
        9 << 16 | 2 << 11 | 8 << 6, // sll v0, t1, 8
    ];
    irx::build(&[(0, entry), (HANDLER, handler)], &[timrman], &[])
}

#[test]
fn a_hard_timer_runs_its_guest_handler_until_the_handler_answers_zero() {
    let mut memory = Memory::new();
    let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
    let id = hle.load_module(&mut memory, &module()).unwrap();
    let base = hle.bios().module_status(id).unwrap().base;
    hle.start_module(&mut memory, id, &[]).unwrap();
    let get =
        |memory: &Memory, offset: u32| memory.read_u32(0x1c00_0000 | (base + offset)).unwrap();
    let mut finished = false;
    for _ in 0..20_000 {
        memory.advance(64);
        assert_eq!(memory.device_error, None);
        hle.advance_bios(&mut memory, 1).unwrap();
        if hle.bios().module_status(id).unwrap().state == ModuleState::Returned(0) {
            finished = true;
            break;
        }
    }
    assert!(
        finished,
        "the module did not finish; handler ran {} times; timer {:?}; I_STAT {:#x} I_MASK {:#x}; in interrupt {}",
        get(&memory, COUNT),
        memory.iop_hardware.timers.snapshot(2).unwrap(),
        memory.iop_hardware.interrupt_status,
        memory.iop_hardware.interrupt_mask,
        hle.bios().in_interrupt()
    );
    assert_eq!(get(&memory, TIMER), timer_id(2).unwrap());
    assert_eq!(get(&memory, R_START_EARLY) as i32, KE_TIMER_NOT_SETUP);
    assert_eq!(get(&memory, R_SET), 0);
    assert_eq!(get(&memory, R_BAD_MODE) as i32, KE_ILLEGAL_MODE);
    assert_eq!(get(&memory, R_SETUP), 0);
    assert_eq!(get(&memory, R_START), 0);
    assert_eq!(get(&memory, R_BUSY) as i32, KE_TIMER_NOT_INUSE);
    assert_eq!(get(&memory, COUNT), 3);
    assert_eq!(get(&memory, ARG), 0x1234);
    assert_eq!(get(&memory, HANDLER_GP), base + GP);
    // The handler's nonzero answers were the next compare value; its zero stopped the timer.
    let timer = memory.iop_hardware.timers.snapshot(2).unwrap();
    assert_eq!(timer.target, 0x100);
    assert_eq!(timer.mode & 0x10, 0);
    assert_eq!(get(&memory, R_STOP) as i32, KE_TIMER_NOT_INUSE);
    assert_eq!(get(&memory, R_FREE), 0);
    assert_eq!(memory.iop_hardware.interrupt_mask & (1 << 6), 0);
}

/// Sony's own dvripl and Maximo's sound module set a timer up as (system clock, no gate, no
/// division) and give up on the timer when that is refused.
#[test]
fn a_hard_timer_can_be_set_up_without_division() {
    let timrman = Import::new(0x500, b"timrman", 0x103, &[4, 22, 23]);
    let call = |ordinal| jal(timrman.stub(ordinal));
    let mut entry = vec![mov(23, 31)];
    // AllocHardTimer(source 1, 32 bits, prescale 1).
    entry.extend(li(4, 1));
    entry.extend(li(5, 32));
    entry.extend(li(6, 1));
    entry.extend([call(4), 0, mov(16, 2), save(2, TIMER)]);
    // SetupHardTimer(timer, 1, 0, 1), then StartHardTimer.
    entry.extend([mov(4, 16)]);
    entry.extend(li(5, 1));
    entry.extend(li(6, 0));
    entry.extend(li(7, 1));
    entry.extend([call(22), 0, save(2, R_SETUP)]);
    entry.extend([mov(4, 16), call(23), 0, save(2, R_START)]);
    entry.extend([imm(9, 0, 2, 0), irx::RETURN[0], irx::RETURN[1]]);
    let image = irx::build(&[(0, entry)], &[timrman], &[]);

    let mut memory = Memory::new();
    let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
    let id = hle.load_module(&mut memory, &image).unwrap();
    let base = hle.bios().module_status(id).unwrap().base;
    hle.start_module(&mut memory, id, &[]).unwrap();
    for _ in 0..2_000 {
        memory.advance(64);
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
    assert!(
        (get(TIMER) as i32) > 0,
        "allocation failed {:08x}",
        get(TIMER)
    );
    assert_eq!(get(R_SETUP), 0);
    assert_eq!(get(R_START), 0);
}
