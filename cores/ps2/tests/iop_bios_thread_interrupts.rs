//! The interrupt controller's enable travels with the thread. Jak and Daxter's sound driver
//! disables interrupts in its start thread, starts threads of its own, and ends without enabling
//! them again: the threads it started inherit the disabled state while they run, and when it is
//! over every other thread (and the EE's SIF transport) runs with interrupts on.
#[path = "support/irx.rs"]
mod irx;

use irx::{Import, imm, jal, li, load, mov, ptr, save};
use ps2::{Memory, iop_bios::ModuleState, iop_hle::IopHle};

const CHILD: u32 = 0x300;
const THREAD_PARAM: u32 = 0x1000;
const STATE: u32 = 0x1020;
const CHILD_STATE: u32 = 0x1024;
const R_DISABLE: u32 = 0x1028;
const R_CHILD: u32 = 0x102c;
const R_MAIN: u32 = 0x1030;
const R_THREAD: u32 = 0x1034;

fn module() -> Vec<u8> {
    let intrman = Import::new(0x500, b"intrman", 0x102, &[8, 17, 18]);
    let thbase = Import::new(0x580, b"thbase", 0x102, &[4, 6, 24]);
    let mut entry = vec![mov(23, 31)];
    let mut step = |words: &[u32]| entry.extend_from_slice(words);
    // A thread of better priority than this one, entered at CHILD.
    step(&li(8, 0x0200_0000));
    step(&[save(8, THREAD_PARAM), save(0, THREAD_PARAM + 4)]);
    step(&[ptr(8, CHILD), save(8, THREAD_PARAM + 8)]);
    step(&[imm(9, 0, 8, 0x800), save(8, THREAD_PARAM + 12)]);
    step(&[imm(9, 0, 8, 2), save(8, THREAD_PARAM + 16)]);
    step(&[
        ptr(4, THREAD_PARAM),
        jal(thbase.stub(4)),
        0,
        save(2, R_THREAD),
    ]);
    // Disable interrupts and start it: it runs at once and goes to sleep, and this thread, still
    // inside its own disabled section, is switched back in.
    step(&[jal(intrman.stub(8)), 0, save(2, R_DISABLE)]);
    step(&[load(4, R_THREAD), imm(9, 0, 5, 0), jal(thbase.stub(6)), 0]);
    // Still disabled here: CpuSuspendIntr says so.
    step(&[ptr(4, STATE), jal(intrman.stub(17)), 0, save(2, R_MAIN)]);
    // And leave without ever enabling them.
    step(&[imm(9, 0, 2, 0), irx::RETURN[0], irx::RETURN[1]]);
    assert!(entry.len() * 4 < CHILD as usize);
    let child = vec![
        mov(23, 31),
        ptr(4, CHILD_STATE),
        jal(intrman.stub(17)),
        0,
        save(2, R_CHILD),
        load(4, CHILD_STATE),
        jal(intrman.stub(18)),
        0,
        jal(thbase.stub(24)),
        0,
        irx::RETURN[0],
        irx::RETURN[1],
    ];
    irx::build(&[(0, entry), (CHILD, child)], &[intrman, thbase], &[])
}

#[test]
fn a_thread_that_leaves_interrupts_disabled_does_not_disable_them_for_the_others() {
    let mut memory = Memory::new();
    let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
    let id = hle.load_module(&mut memory, &module()).unwrap();
    let base = hle.bios().module_status(id).unwrap().base;
    hle.start_module(&mut memory, id, &[]).unwrap();
    let get =
        |memory: &Memory, offset: u32| memory.read_u32(0x1c00_0000 | (base + offset)).unwrap();
    let mut finished = false;
    for _ in 0..20_000 {
        hle.advance_bios(&mut memory, 1).unwrap();
        if hle.bios().module_status(id).unwrap().state == ModuleState::Returned(0) {
            finished = true;
            break;
        }
    }
    assert!(finished, "the module did not finish");
    assert_eq!(get(&memory, R_DISABLE), 0, "interrupts were on before");
    assert_ne!(
        get(&memory, R_CHILD),
        0,
        "the new thread starts with what its starter left"
    );
    assert_ne!(
        get(&memory, R_MAIN),
        0,
        "the first thread finds its own disabled section"
    );
    // The module's thread is gone and the rest of the system runs with interrupts on.
    for _ in 0..200 {
        hle.advance_bios(&mut memory, 1).unwrap();
    }
    assert_eq!(memory.iop_hardware.interrupt_control & 1, 1);
}
