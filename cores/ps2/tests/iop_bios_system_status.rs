//! ReferSystemStatus (thbase export 44), ReferThreadRunStatus (45), GetThreadStackFreeSize (46),
//! GetThreadmanIdList (47) and sceSifInitCmd (sifcmd export 4), which sound drivers call while
//! they start: Katamari Damacy asks for the first four, Gradius V for the last.
#[path = "support/irx.rs"]
mod irx;

use irx::{Import, imm, jal, li, mov, ptr, save};
use ps2::{Memory, iop_bios::ModuleState, iop_hle::IopHle};

const STATUS: u32 = 0x1100; // 16 words
const STATE: u32 = 0x1000;
const R_PLAIN: u32 = 0x1004;
const R_DISABLED: u32 = 0x1008;
const R_SMALL: u32 = 0x100c;
const R_INIT: u32 = 0x1010;
const R_RUN: u32 = 0x1014;
const R_RUN_SMALL: u32 = 0x1018;
const R_FREE: u32 = 0x101c;
const R_LIST: u32 = 0x1020;
const RUN_STATUS: u32 = 0x1200; // 12 words
const ID_LIST: u32 = 0x1240; // 4 words
const ID_COUNT: u32 = 0x1260;
const DISABLED_STATUS: u32 = 0x1180; // 16 words

fn module() -> Vec<u8> {
    let intrman = Import::new(0x500, b"intrman", 0x102, &[17, 18]);
    let thbase = Import::new(0x580, b"thbase", 0x102, &[44, 45, 46, 47]);
    let sifcmd = Import::new(0x600, b"sifcmd", 0x101, &[4]);
    let status = |out, size, result| {
        let mut code = vec![ptr(4, out)];
        code.extend(li(5, size));
        code.extend([jal(thbase.stub(44)), 0, save(2, result)]);
        code
    };
    let mut entry = vec![mov(23, 31)];
    // A sentinel word right after the 64-byte structure: the call must not write past `size`.
    entry.extend(li(8, 0x5eed_5eed));
    entry.push(save(8, STATUS + 64));
    entry.extend(status(STATUS, 64, R_PLAIN));
    // Too small a buffer is refused.
    entry.extend(status(STATUS + 0x40, 32, R_SMALL));
    // With interrupts disabled the call says so.
    entry.extend([ptr(4, STATE), jal(intrman.stub(17)), 0]);
    entry.extend(status(DISABLED_STATUS, 64, R_DISABLED));
    entry.extend([irx::load(4, STATE), jal(intrman.stub(18)), 0]);
    entry.extend([jal(sifcmd.stub(4)), 0, save(2, R_INIT)]);
    // The running thread's own status (thread 0 is the caller), with a buffer too small once.
    entry.extend(li(4, 0));
    entry.extend([ptr(5, RUN_STATUS)]);
    entry.extend(li(6, 44));
    entry.extend([jal(thbase.stub(45)), 0, save(2, R_RUN)]);
    entry.extend(li(4, 0));
    entry.extend([ptr(5, RUN_STATUS)]);
    entry.extend(li(6, 20));
    entry.extend([jal(thbase.stub(45)), 0, save(2, R_RUN_SMALL)]);
    entry.extend(li(4, 0));
    entry.extend([jal(thbase.stub(46)), 0, save(2, R_FREE)]);
    // Up to four thread ids, and how many there are.
    entry.extend(li(4, 1));
    entry.extend([ptr(5, ID_LIST)]);
    entry.extend(li(6, 4));
    entry.extend([ptr(7, ID_COUNT), jal(thbase.stub(47)), 0, save(2, R_LIST)]);
    entry.extend([imm(9, 0, 2, 0), irx::RETURN[0], irx::RETURN[1]]);
    irx::build(&[(0, entry)], &[intrman, thbase, sifcmd], &[])
}

#[test]
fn refer_system_status_reports_the_thread_state_and_init_cmd_finds_the_layer_ready() {
    let mut memory = Memory::new();
    let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
    let id = hle.load_module(&mut memory, &module()).unwrap();
    let base = hle.bios().module_status(id).unwrap().base;
    hle.start_module(&mut memory, id, &[]).unwrap();
    for _ in 0..5_000 {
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
    assert_eq!(get(R_PLAIN), 0);
    assert_eq!(get(STATUS), 0, "TSS_THREAD");
    assert_eq!(get(STATUS + 4), 32, "the low timer is 32 bits wide");
    assert_ne!(get(STATUS + 28), 0, "threads have been switched in");
    assert_eq!(
        get(STATUS + 64),
        0x5eed_5eed,
        "nothing past `size` is written"
    );
    assert_eq!(
        get(R_SMALL) as i32,
        -1,
        "KE_ERROR for a buffer under 64 bytes"
    );
    assert_eq!(get(R_DISABLED), 0);
    assert_eq!(get(DISABLED_STATUS), 3, "TSS_DISABLEINTR");
    assert_eq!(get(R_INIT), 0);
    assert_eq!(get(R_RUN), 0);
    assert_eq!(
        get(RUN_STATUS + 4),
        32,
        "a module's start thread's priority"
    );
    assert_eq!(get(R_RUN_SMALL) as i32, -432, "KE_ILLEGAL_SIZE");
    let stack_free = get(R_FREE);
    assert!(stack_free > 0 && stack_free < 0x10000, "{stack_free:#x}");
    assert_eq!(get(R_LIST), get(ID_COUNT).min(4));
    assert!(get(ID_COUNT) >= 1 && get(ID_LIST) != 0);
}
