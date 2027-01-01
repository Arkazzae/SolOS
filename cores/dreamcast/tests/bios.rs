//! The boot ROM's entry points in the first page of RAM: they are Rust only while they hold their marker.

use dreamcast::bios::BRK;
use dreamcast::cpu::{Bus, SR_MD};
use dreamcast::{Dreamcast, Stop};

fn dreamcast() -> Dreamcast {
    let mut dc = Dreamcast::new();
    dc.cpu.set_sr(SR_MD);
    dc.cpu.vbr = 0x8C00_0000;
    // The VBlank is asking for a level 6 interrupt, and has been enabled for it.
    dc.m.holly.istnrm = 1 << 3;
    dc.m.write32(0xA05F_6930, 1 << 3).unwrap();
    dc
}

#[test]
fn the_default_interrupt_handler_acknowledges_and_returns_while_it_holds_its_marker() {
    let mut dc = dreamcast();
    dc.m.write16(0x8C00_0600, BRK).unwrap();
    for (i, op) in [0x0009u16, 0x0009, 0xAFFE, 0x0009].iter().enumerate() {
        dc.m.write16(0x8C01_0000 + 2 * i as u32, *op).unwrap(); // NOP NOP, then BRA to itself
    }
    dc.cpu.pc = 0x8C01_0000;
    // Interrupts are taken: the CPU goes to VBR + 0x600, the handler clears the status and returns.
    assert_eq!(dc.run(200), Stop::Budget);
    assert_eq!(dc.m.holly.istnrm & (1 << 3), 0, "acknowledged");
    assert_eq!(dc.interrupts.get(&0x320), Some(&1), "taken once, not again");
    assert!(dc.cpu.pc >= 0x8C01_0000 && dc.cpu.pc < 0x8C01_0008, "back in the program: {:#x}", dc.cpu.pc);
}

#[test]
fn a_program_that_writes_its_own_handler_over_the_vector_keeps_it() {
    let mut dc = dreamcast();
    // The program's handler: store 0x1234 to 0x8C002000 through r1 (set up), then RTE. Written over the vector.
    dc.m.write16(0x8C00_0600, 0x2112).unwrap(); // MOV.L R1,@R1
    dc.m.write16(0x8C00_0602, 0x002B).unwrap(); // RTE
    dc.m.write16(0x8C00_0604, 0x0009).unwrap(); // NOP in its slot
    for (i, op) in [0x0009u16, 0x0009, 0xAFFE, 0x0009].iter().enumerate() {
        dc.m.write16(0x8C01_0000 + 2 * i as u32, *op).unwrap();
    }
    dc.cpu.pc = 0x8C01_0000;
    dc.cpu.r[1] = 0x8C00_2000;
    dc.cpu.r_bank[1] = 0x8C00_2000;
    dc.run(200);
    assert_eq!(dc.m.read32(0x8C00_2000).unwrap(), 0x8C00_2000, "the program's handler ran");
    assert_ne!(dc.m.holly.istnrm & (1 << 3), 0, "and the BIOS did not touch the status");
}

#[test]
fn an_exception_into_the_general_vector_stops_the_run() {
    let mut dc = Dreamcast::new();
    dc.cpu.set_sr(SR_MD);
    dc.cpu.vbr = 0x8C00_0000;
    dc.m.write16(0x8C00_0100, BRK).unwrap();
    // A word read at an odd address is an address error: the handler at VBR + 0x100.
    dc.m.write32(0x8C01_0000, 0x6012_0009).unwrap(); // MOV.L @R1,R0 ; NOP
    dc.cpu.pc = 0x8C01_0000;
    dc.cpu.r[1] = 0x8C00_2001;
    match dc.run(100) {
        Stop::Exception { expevt, tea, .. } => assert_eq!((expevt, tea), (0x0E0, 0x8C00_2001)),
        other => panic!("{other:?}"),
    }
}
