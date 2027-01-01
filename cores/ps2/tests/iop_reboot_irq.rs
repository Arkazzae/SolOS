//! RESET arrives through actual EE DMA6/IOP DMA10 while an R3000A Vblank
//! child is running. The empty EI pass must not switch to DI inside that IRQ.
use ps2::{
    Memory,
    iop_bios::ModuleState,
    iop_hle::{COMMAND_BUFFER, IopHle, RebootPhase},
    sif_rpc::{CMD_RESET, CommandHeader},
};

const LOAD: usize = 0x100;
const GP: u32 = 0x700;
const EXPORT: u32 = 0x600;
const OUT: u32 = 0x5000;
const EE_SOURCE: u32 = 0x50000;

fn word(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn half(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn imm(op: u32, rs: u32, rt: u32, value: i32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(value as u16)
}
fn call(pc: u32, target: u32) -> u32 {
    // BGEZAL zero,target is relative, so it needs no IRX jump relocation.
    0x0411_0000 | u32::from(((target as i32 - pc as i32 - 4) / 4) as i16 as u16)
}
fn fixture() -> Vec<u8> {
    const INFO: usize = 0x900;
    const SECTIONS: usize = 0x940;
    const RELOCATIONS: usize = 0x9c0;
    let mut bytes = vec![0; RELOCATIONS + 24];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 0xff80);
    half(&mut bytes, 18, 8);
    word(&mut bytes, 20, 1);
    word(&mut bytes, 28, 52);
    word(&mut bytes, 32, SECTIONS as u32);
    for (at, value) in [(40, 52), (42, 32), (44, 2), (46, 40), (48, 2)] {
        half(&mut bytes, at, value);
    }
    for (i, value) in [
        0x70000080,
        INFO as u32,
        0,
        0,
        24,
        24,
        4,
        4,
        1,
        LOAD as u32,
        0,
        0,
        0x800,
        0x1000,
        7,
        16,
    ]
    .into_iter()
    .enumerate()
    {
        word(&mut bytes, 52 + i * 4, value);
    }
    for (i, value) in [u32::MAX, 0x40, GP, 0x700, 0x100, 0x800]
        .into_iter()
        .enumerate()
    {
        word(&mut bytes, INFO + i * 4, value);
    }
    let entry = [
        31 << 21 | 16 << 11 | 0x21, // s0=module return address.
        imm(9, 28, 4, EXPORT as i32 - GP as i32),
        call(0x48, 0x414),
        0,
        imm(0x2b, 0, 2, OUT as i32 + 24), // RegisterLibraryEntries result.
        imm(9, 0, 4, 0),                  // Start edge.
        imm(9, 0, 5, 16),
        imm(9, 28, 6, 0x200 - GP as i32),
        imm(9, 0, 7, 0),
        call(0x64, 0x494),
        0,
        imm(0x2b, 0, 2, OUT as i32 + 28), // RegisterVblankHandler result.
        16 << 21 | 8,
        imm(9, 0, 2, 0), // Resident module.
    ];
    let child = [
        imm(9, 0, 8, 1),
        imm(0x2b, 0, 8, OUT as i32),     // Entered.
        imm(0x23, 0, 9, OUT as i32 + 4), // Wait for the external gate.
        0,
        imm(4, 9, 0, -3),
        0,
        imm(0x2b, 0, 8, OUT as i32 + 8), // Finished actual guest body.
        0x03e00008,
        imm(9, 0, 2, 1), // Retain the Vblank registration.
    ];
    let exit = [
        imm(0x23, 0, 8, OUT as i32 + 8),
        0,
        imm(0x2b, 0, 8, OUT as i32 + 12), // Exit observes child body completed.
        imm(15, 0, 9, 0xbf80),
        imm(13, 9, 9, 0x1078),
        imm(0x23, 9, 10, 0),
        0,
        imm(0x2b, 9, 10, 0), // Restore I_CTRL's read-disable side effect.
        imm(0x2b, 0, 10, OUT as i32 + 16),
        imm(9, 0, 8, 1),
        imm(0x2b, 0, 8, OUT as i32 + 20), // Exit was really executed.
        0x03e00008,
        imm(9, 0, 2, 0),
    ];
    for (start, code) in [(0x40, &entry[..]), (0x100, &exit[..]), (0x200, &child[..])] {
        for (i, &instruction) in code.iter().enumerate() {
            word(&mut bytes, LOAD + start + i * 4, instruction);
        }
    }
    word(&mut bytes, LOAD + 0x300, 0x03e00008); // Nonzero verified export1.
    for (at, name, ordinal) in [(0x400, *b"loadcore", 6), (0x480, *b"vblank\0\0", 8)] {
        word(&mut bytes, LOAD + at, 0x41e00000);
        half(&mut bytes, LOAD + at + 8, 0x101);
        bytes[LOAD + at + 12..LOAD + at + 20].copy_from_slice(&name);
        word(&mut bytes, LOAD + at + 20, 0x03e00008);
        word(&mut bytes, LOAD + at + 24, 0x24000000 | ordinal);
    }
    word(&mut bytes, LOAD + EXPORT as usize, 0x41c00000);
    half(&mut bytes, LOAD + EXPORT as usize + 8, 0x101);
    // The automatic-registration flag is cleared by RegisterLibraryEntries,
    // leaving mode0: this library's exit belongs only to the DI pass.
    half(&mut bytes, LOAD + EXPORT as usize + 10, 1);
    bytes[LOAD + EXPORT as usize + 12..LOAD + EXPORT as usize + 20].copy_from_slice(b"irqreset");
    for (i, target) in [0x40, 0x300, 0x100].into_iter().enumerate() {
        word(&mut bytes, LOAD + EXPORT as usize + 20 + i * 4, target);
        word(&mut bytes, RELOCATIONS + i * 8, EXPORT + 20 + i as u32 * 4);
        word(&mut bytes, RELOCATIONS + i * 8 + 4, 2); // R_MIPS_32.
    }
    word(&mut bytes, SECTIONS + 44, 9); // SHT_REL.
    word(&mut bytes, SECTIONS + 56, RELOCATIONS as u32);
    word(&mut bytes, SECTIONS + 60, 24);
    word(&mut bytes, SECTIONS + 76, 8);
    bytes
}
fn get(memory: &Memory, offset: u32) -> u32 {
    memory.read_u32(0x1c000000 | (OUT + offset)).unwrap()
}
fn tick(memory: &mut Memory, hle: &mut IopHle) {
    memory.advance(8);
    assert_eq!(memory.device_error, None);
    hle.pump(memory, 16).unwrap();
    hle.advance_bios(memory, 1).unwrap();
}
fn send_reset(memory: &mut Memory) {
    let mut packet = [0; 104];
    CommandHeader {
        packet_size: 104,
        data_size: 0,
        destination: 0,
        command: CMD_RESET,
        option: 0,
    }
    .encode_into(&mut packet)
    .unwrap();
    let mut source = vec![0; 16 + packet.len().div_ceil(16) * 16];
    word(&mut source, 0, COMMAND_BUFFER | 0xc0000000);
    word(&mut source, 4, (packet.len().div_ceil(16) * 4) as u32);
    source[16..16 + packet.len()].copy_from_slice(&packet);
    memory.load(EE_SOURCE, &source).unwrap();
    for (address, value) in [
        (0x1000c410, EE_SOURCE),
        (0x1000c420, (source.len() / 16) as u32),
        (0x1000c400, 0x100),
    ] {
        memory.write_u32(address, value).unwrap();
    }
}

#[test]
fn di_only_reboot_exit_waits_for_active_vblank_child_and_outer_irq_return() {
    let mut memory = Memory::new();
    let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
    memory.write_u32(0x1000e000, 1).unwrap();
    memory.load(0x1c000000 | OUT, &[0; 32]).unwrap();
    let id = hle.load_module(&mut memory, &fixture()).unwrap();
    hle.start_module(&mut memory, id, &[]).unwrap();
    for _ in 0..300 {
        if hle.bios().module_status(id).unwrap().state == ModuleState::Returned(0) {
            break;
        }
        tick(&mut memory, &mut hle);
    }
    assert_eq!(
        hle.bios().module_status(id).unwrap().state,
        ModuleState::Returned(0)
    );
    assert_eq!((get(&memory, 24), get(&memory, 28)), (0, 0));
    memory.iop_blank(true, true);
    for _ in 0..100 {
        if get(&memory, 0) == 1 {
            break;
        }
        tick(&mut memory, &mut hle);
    }
    assert_eq!(get(&memory, 0), 1);
    assert!(hle.bios().in_interrupt());
    send_reset(&mut memory);
    for _ in 0..32 {
        tick(&mut memory, &mut hle);
        assert!(hle.bios().in_interrupt());
        assert_eq!(
            memory.iop_hardware.interrupt_control, 1,
            "DI cannot begin inside the active child"
        );
        assert_eq!(get(&memory, 20), 0, "no library exit ran early");
    }
    assert_eq!(hle.snapshot().reboot_phase, Some(RebootPhase::TerminateEi));
    assert_eq!(hle.snapshot().last_command, Some(CMD_RESET));
    // Release the child using real RAM visible to its actual LW instruction.
    memory.write_u32(0x1c000000 | (OUT + 4), 1).unwrap();
    for _ in 0..100 {
        if !hle.bios().in_interrupt() {
            break;
        }
        assert_eq!(memory.iop_hardware.interrupt_control, 1);
        assert_eq!(get(&memory, 20), 0);
        tick(&mut memory, &mut hle);
    }
    assert!(
        !hle.bios().in_interrupt(),
        "actual child/outer return did not finish"
    );
    assert_eq!(get(&memory, 8), 1);
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
    assert_eq!(get(&memory, 20), 0);
    for _ in 0..100 {
        if get(&memory, 20) != 0 {
            break;
        }
        tick(&mut memory, &mut hle);
    }
    assert_eq!(get(&memory, 20), 1, "DI exit never executed");
    assert_eq!(get(&memory, 12), 1, "DI observed the real child completion");
    assert_eq!(get(&memory, 16), 0, "DI exit really saw I_CTRL disabled");
    assert_eq!(hle.snapshot().reboot_phase, Some(RebootPhase::TerminateDi));
}
