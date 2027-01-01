//! cdvdman's own commands, called by a guest IRX the way Jak and Daxter's sound driver does:
//! sceCdCallback, sceCdRead, sceCdSync, sceCdGetError, sceCdStatus and sceCdBreak on the drive
//! the EE's RPC services share.
#[path = "support/hle_disc.rs"]
mod hle_disc;
#[path = "support/irx.rs"]
mod irx;

use irx::{GP, Import, imm, jal, li, load, mov, ptr, save};
use ps2::{
    Memory,
    cdvd_hle::{DISC_PS2_DVD, DriveProfile},
    iop_bios::ModuleState,
    iop_hle::IopHle,
};

const CALLBACK: u32 = 0x300;
const MODE: u32 = 0x900;
const BUFFER: u32 = 0x18_0000;
const R_CALLBACK: u32 = 0x1000;
const R_READ: u32 = 0x1004;
const R_BUSY: u32 = 0x1008;
const R_DOUBLE: u32 = 0x100c;
const R_SWAP: u32 = 0x1010;
const R_SYNC: u32 = 0x1014;
const R_IDLE: u32 = 0x1018;
const R_ERROR: u32 = 0x101c;
const R_STATUS: u32 = 0x1020;
const R_BAD_READ: u32 = 0x1024;
const R_BAD_ERROR: u32 = 0x1028;
const R_BREAK: u32 = 0x102c;
const R_BREAK_ERROR: u32 = 0x1030;
const R_DISK_TYPE: u32 = 0x1034;
const R_READY: u32 = 0x1038;
const R_REGISTER: u32 = 0x103c;
const R_MODE: u32 = 0x1040;
const CALLS: u32 = 0x1050;
const CALL_LOG: u32 = 0x1060;
const CALL_GP: u32 = 0x1058;
const R_FOUND: u32 = 0x1044;
const R_MISSING: u32 = 0x1048;
const R_ERROR_AFTER: u32 = 0x104c;
const RECORD: u32 = 0x1100;
const NAME_OK: u32 = 0x700;
const NAME_MISSING: u32 = 0x720;

fn module() -> Vec<u8> {
    let cd = Import::new(
        0x500,
        b"cdvdman",
        0x101,
        &[6, 8, 10, 11, 12, 13, 28, 37, 39, 75],
    );
    let call = |ordinal| jal(cd.stub(ordinal));
    let (read, error, sync, disk_type, disk_ready, status, callback, brk, mmode) =
        (6, 8, 11, 12, 13, 28, 37, 39, 75);
    let mut entry = vec![mov(23, 31)];
    let mut step = |words: &[u32]| entry.extend_from_slice(words);
    // The callback is registered while the drive is idle: nothing was registered before.
    step(&[ptr(4, CALLBACK), call(callback), 0, save(2, R_CALLBACK)]);
    step(&li(4, 0x1234));
    step(&[call(mmode), 0, save(2, R_MODE)]);
    step(&[call(disk_type), 0, save(2, R_DISK_TYPE)]);
    step(&[imm(9, 0, 4, 1), call(disk_ready), 0, save(2, R_READY)]);
    // Read the two sectors of DATA.BIN: accepted, and the drive is busy until they are in.
    step(&li(4, 22));
    step(&[imm(9, 0, 5, 2)]);
    step(&li(6, BUFFER));
    step(&[ptr(7, MODE), call(read), 0, save(2, R_READ)]);
    step(&[imm(9, 0, 4, 1), call(sync), 0, save(2, R_BUSY)]);
    // A second read while one runs is cdvdman's "double booking": refused.
    step(&li(4, 22));
    step(&[imm(9, 0, 5, 1)]);
    step(&li(6, BUFFER));
    step(&[ptr(7, MODE), call(read), 0, save(2, R_DOUBLE)]);
    // So is a new callback while a command runs; the old one stays.
    step(&[imm(9, 0, 4, 0), call(callback), 0, save(2, R_SWAP)]);
    // Wait for the drive.
    step(&[imm(9, 0, 4, 0), call(sync), 0, save(2, R_SYNC)]);
    step(&[imm(9, 0, 4, 1), call(sync), 0, save(2, R_IDLE)]);
    step(&[call(error), 0, save(2, R_ERROR)]);
    step(&[call(status), 0, save(2, R_STATUS)]);
    // A read past the end of the 32-sector fixture fails with the drive's position error.
    step(&li(4, 40));
    step(&[imm(9, 0, 5, 1)]);
    step(&li(6, BUFFER));
    step(&[ptr(7, MODE), call(read), 0, save(2, R_BAD_READ)]);
    step(&[call(error), 0, save(2, R_BAD_ERROR)]);
    // A break always ends with its own command: the error says ABRT, the callback hears 8.
    step(&[call(brk), 0, save(2, R_BREAK)]);
    step(&[imm(9, 0, 4, 0), call(sync), 0, save(2, R_REGISTER)]);
    step(&[call(error), 0, save(2, R_BREAK_ERROR)]);
    // sceCdSearchFile: the record of a file on the disc, and a miss that leaves the error alone.
    step(&[
        ptr(4, RECORD),
        ptr(5, NAME_OK),
        call(10),
        0,
        save(2, R_FOUND),
    ]);
    step(&[
        ptr(4, RECORD + 0x40),
        ptr(5, NAME_MISSING),
        call(10),
        0,
        save(2, R_MISSING),
    ]);
    step(&[call(error), 0, save(2, R_ERROR_AFTER)]);
    step(&[imm(9, 0, 2, 0), irx::RETURN[0], irx::RETURN[1]]);
    assert!(entry.len() * 4 < CALLBACK as usize);
    // The callback: log its argument and its GP, count the call.
    let callback_code = vec![
        load(8, CALLS),
        0,
        8 << 16 | 9 << 11 | 2 << 6,          // sll t1, t0, 2
        9 << 21 | 28 << 16 | 9 << 11 | 0x21, // addu t1, t1, gp
        imm(0x2b, 9, 4, CALL_LOG as i32 - GP as i32),
        save(28, CALL_GP),
        imm(9, 8, 8, 1),
        save(8, CALLS),
        0x03e0_0008,
        imm(9, 0, 2, 0xff), // v0 nonzero: a one-shot callback must not be called again
    ];
    let words = |at: u32, text: &[u8]| {
        text.chunks(4)
            .enumerate()
            .map(|(i, chunk)| {
                let mut word = [0; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                (at + i as u32 * 4, u32::from_le_bytes(word))
            })
            .collect::<Vec<_>>()
    };
    let mut data = words(NAME_OK, b"DATA.BIN\0\0\0\0");
    data.extend(words(NAME_MISSING, b"MISSING.BIN\0"));
    irx::build(&[(0, entry), (CALLBACK, callback_code)], &[cd], &data)
}

#[test]
fn a_guest_reads_syncs_and_breaks_on_the_shared_drive() {
    let mut memory = Memory::new();
    let profile = DriveProfile {
        disc_type: Some(DISC_PS2_DVD),
        ..DriveProfile::default()
    };
    let mut hle = IopHle::boot_console(&mut memory, profile).unwrap();
    hle.attach_disc(Box::new(hle_disc::Image::new())).unwrap();
    let id = hle.load_module(&mut memory, &module()).unwrap();
    let base = hle.bios().module_status(id).unwrap().base;
    hle.start_module(&mut memory, id, &[]).unwrap();
    let get =
        |memory: &Memory, offset: u32| memory.read_u32(0x1c00_0000 | (base + offset)).unwrap();
    let mut finished = false;
    for _ in 0..400_000 {
        memory.advance(8);
        assert_eq!(memory.device_error, None);
        hle.advance_bios(&mut memory, 1).unwrap();
        if hle.bios().module_status(id).unwrap().state == ModuleState::Returned(0) {
            finished = true;
            break;
        }
    }
    assert!(finished, "the module did not finish; log {:#x?}", {
        [
            R_CALLBACK, R_READ, R_BUSY, R_DOUBLE, R_SWAP, R_SYNC, R_IDLE, CALLS,
        ]
        .map(|offset| get(&memory, offset))
    });
    assert_eq!(get(&memory, R_CALLBACK), 0, "no callback before ours");
    assert_eq!(get(&memory, R_MODE), 1);
    assert_eq!(get(&memory, R_DISK_TYPE), u32::from(DISC_PS2_DVD));
    assert_eq!(get(&memory, R_READY), 2);
    assert_eq!(get(&memory, R_READ), 1);
    assert_eq!(get(&memory, R_BUSY), 1);
    assert_eq!(get(&memory, R_DOUBLE), 0);
    assert_eq!(get(&memory, R_SWAP), 0);
    assert_eq!(get(&memory, R_SYNC), 0);
    assert_eq!(get(&memory, R_IDLE), 0);
    assert_eq!(get(&memory, R_ERROR), 0);
    assert_eq!(get(&memory, R_STATUS), 0x0a, "paused on the last sector");
    assert_eq!(
        memory.read(0x1c00_0000 | BUFFER, 3000).unwrap(),
        hle_disc::payload().as_slice()
    );
    assert_eq!(get(&memory, R_BAD_READ), 0);
    assert_eq!(get(&memory, R_BAD_ERROR), 0x20, "position outside the disc");
    assert_eq!(get(&memory, R_BREAK), 1);
    assert_eq!(get(&memory, R_BREAK_ERROR), 1, "ABRT");
    // The callback heard the read finish (1) and the break (8), with the registering module's GP.
    assert_eq!(get(&memory, CALLS), 2);
    assert_eq!(get(&memory, CALL_LOG), 1);
    assert_eq!(get(&memory, CALL_LOG + 4), 8);
    assert_eq!(get(&memory, CALL_GP), base + GP);
    // DATA.BIN: sector 22, 3000 bytes, its name as the table holds it (without the version).
    assert_eq!(get(&memory, R_FOUND), 1);
    assert_eq!(get(&memory, RECORD), 22);
    assert_eq!(get(&memory, RECORD + 4), 3000);
    assert_eq!(
        memory.read(0x1c00_0000 | (base + RECORD + 8), 8).unwrap(),
        b"DATA.BIN"
    );
    assert_eq!(get(&memory, R_MISSING), 0);
    assert_eq!(get(&memory, RECORD + 0x40), 0, "nothing written for a miss");
    assert_eq!(
        get(&memory, R_ERROR_AFTER),
        0,
        "a hit clears the drive's error and a miss leaves it alone"
    );
    // The EE's view of the drive is the same one: the read moved it and nothing is left pending.
    let snapshot = hle.cdvd_drive().unwrap().snapshot();
    assert!(!snapshot.pending);
    assert_eq!(snapshot.read_bytes, 4096);
    assert_eq!(snapshot.error, 0, "the search cleared the break's ABRT");
}
