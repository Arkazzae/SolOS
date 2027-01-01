//! The cdvdman exports that need no disc: sceCdInit (Maximo's sound driver calls it while it
//! loads), the conversions between a BCD minute/second/sector position and a sector number, and
//! the slots the SDK's table fills with a function that answers 0.
#[path = "support/irx.rs"]
mod irx;

use irx::{Import, imm, jal, li, load, mov, ptr, save};
use ps2::{Memory, iop_bios::ModuleState, iop_hle::IopHle};

const POSITION: u32 = 0x700;
const OUTPUT: u32 = 0x710;
const R_INIT: u32 = 0x1000;
const R_LSN: u32 = 0x1004;
const R_BACK: u32 = 0x1008;
const R_ZERO: u32 = 0x100c;
const R_ZERO_HIGH: u32 = 0x1010;
const R_TRAY: u32 = 0x1014;
const R_TRAY_ASK: u32 = 0x1018;
const R_CHANGED: u32 = 0x101c;
const R_CHANGED_AGAIN: u32 = 0x1020;
const R_TRAY_BAD: u32 = 0x1024;
const COUNT: u32 = 0x1030;

fn module() -> Vec<u8> {
    let cd = Import::new(0x500, b"cdvdman", 0x101, &[4, 14, 16, 17, 19, 194]);
    let call_tray = jal(cd.stub(14));
    let mut entry = vec![mov(23, 31)];
    let mut step = |words: &[u32]| entry.extend_from_slice(words);
    step(&[imm(9, 0, 4, 0), jal(cd.stub(4)), 0, save(2, R_INIT)]);
    step(&[ptr(4, POSITION), jal(cd.stub(16)), 0, save(2, R_LSN)]);
    step(&li(4, 6645));
    step(&[ptr(5, OUTPUT), jal(cd.stub(17)), 0, save(2, R_BACK)]);
    // A slot the table fills with _retzero, called with v0 holding something else.
    step(&[imm(9, 0, 2, 0x55), jal(cd.stub(19)), 0, save(2, R_ZERO)]);
    step(&[
        imm(9, 0, 2, 0x55),
        jal(cd.stub(194)),
        0,
        save(2, R_ZERO_HIGH),
    ]);
    // sceCdTrayReq: open the tray, close it (the disc changed), ask twice (once changed, then not),
    // and a mode that is none of them.
    step(&[
        imm(9, 0, 4, 0),
        imm(9, 0, 5, 0),
        call_tray,
        0,
        save(2, R_TRAY),
    ]);
    step(&[
        imm(9, 0, 4, 1),
        imm(9, 0, 5, 0),
        call_tray,
        0,
        save(2, R_TRAY_ASK),
    ]);
    step(&[
        imm(9, 0, 4, 2),
        ptr(5, COUNT),
        call_tray,
        0,
        save(2, R_CHANGED),
    ]);
    step(&[load(8, COUNT), 0, save(8, R_CHANGED)]);
    step(&[
        imm(9, 0, 4, 2),
        ptr(5, COUNT),
        call_tray,
        0,
        save(2, R_TRAY_BAD),
    ]);
    step(&[load(8, COUNT), 0, save(8, R_CHANGED_AGAIN)]);
    step(&[
        imm(9, 0, 4, 7),
        imm(9, 0, 5, 0),
        call_tray,
        0,
        save(2, R_TRAY_BAD),
    ]);
    step(&[imm(9, 0, 2, 0), irx::RETURN[0], irx::RETURN[1]]);
    // minute 01, second 30, sector 45 (BCD); the fourth byte is the track, which stays as it is.
    irx::build(
        &[(0, entry)],
        &[cd],
        &[(POSITION, 0x0045_3001), (OUTPUT, 0x9900_0000)],
    )
}

#[test]
fn cd_init_position_conversions_and_the_zero_slots() {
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
    assert_eq!(get(R_INIT), 1);
    // (1 * 60 + 30) * 75 + 45 - 150
    assert_eq!(get(R_LSN), 6645);
    assert_eq!(get(R_BACK), base + OUTPUT);
    assert_eq!(get(OUTPUT), 0x9945_3001);
    assert_eq!(get(R_ZERO), 0);
    assert_eq!(get(R_ZERO_HIGH), 0);
    // Open and close both answer 1; the disc then counts as changed, once; a bad mode answers 0.
    assert_eq!((get(R_TRAY), get(R_TRAY_ASK)), (1, 1));
    assert_eq!(get(R_CHANGED), 1, "the tray was opened and closed");
    assert_eq!(get(R_CHANGED_AGAIN), 0, "asking cleared it");
    assert_eq!(get(R_TRAY_BAD), 0);
}
