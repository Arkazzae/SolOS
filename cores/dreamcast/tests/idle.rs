//! Polling is safe only while the whole CPU repeats and the bus is read-only.
use dreamcast::{Bus, Dreamcast, Stop, cpu::SR_MD};

const START: u32 = 0x8c01_0000;
const FLAG: u32 = 0x8c02_0000;

fn program(ops: &[u16]) -> Dreamcast {
    let mut dc = Dreamcast::new();
    dc.cpu.set_sr(SR_MD);
    dc.cpu.pc = START;
    dc.cpu.r[1] = FLAG;
    dc.slice = 257;
    for (i, &op) in ops.iter().enumerate() {
        dc.m.write16(START + i as u32 * 2, op).unwrap();
    }
    dc
}

#[test]
fn polling_keeps_the_delay_slot_and_rechecks_after_an_interrupt() {
    // MOV.L @R1,R0 / TST R0,R0 / BT/S START / NOP. The level 6 handler
    // writes to the polled flag, and acknowledges the request through Holly.
    let setup = || {
        let mut dc = program(&[0x6012, 0x2008, 0x8dfc, 0x0009, 0xaffe, 0x0009]);
        dc.cpu.vbr = 0x8c00_0000;
        dc.cpu.r_bank[1] = FLAG;
        dc.cpu.r_bank[2] = 0xa05f_6900;
        dc.m.write32(0xa05f_6930, 8).unwrap();
        dc.m.schedule(18_300, 8);
        for (i, op) in [0xe008, 0x2102, 0x2202, 0x002b, 0x0009].into_iter().enumerate() {
            dc.m.write16(dc.cpu.vbr + 0x600 + i as u32 * 2, op).unwrap();
        }
        dc
    };
    let mut fast = setup();
    let mut slow = setup();
    slow.skip_idle = false;
    for n in [7_123, 6_201, 5_980, 22_001] {
        assert_eq!(fast.run(n), Stop::Budget);
        assert_eq!(slow.run(n), Stop::Budget);
        assert_eq!(fast.cpu, slow.cpu);
        assert_eq!(fast.m.cycles, slow.m.cycles);
        assert_eq!(fast.m.holly.line, slow.m.holly.line);
        assert_eq!(fast.interrupts, slow.interrupts);
        assert_eq!(fast.take_audio(), slow.take_audio());
    }
    assert_eq!(fast.m.read32(FLAG), Ok(8));
    assert_eq!(fast.cpu.r[0], 8);
    assert_eq!(fast.interrupts.get(&0x320), Some(&1));
    assert!(fast.idle_cycles > 30_000);
    assert_eq!(slow.idle_cycles, 0);
}

#[test]
fn stores_mmio_and_changing_registers_do_not_qualify() {
    for (op, addr) in [
        (0x2102, FLAG),
        (0x6012, 0xa05f_810c),
        (0x7001, FLAG),
        (0x0183, 0xe000_0000),
    ] {
        let mut dc = program(&[op, 0xaffd, 0x0009]);
        dc.cpu.r[1] = addr;
        assert_eq!(dc.run(8192), Stop::Budget);
        assert_eq!(dc.idle_cycles, 0, "op {op:04x}");
    }
}

#[test]
fn refresh_yields_once_at_the_raster_wrap_and_keeps_the_audio_clock() {
    let mut dc = program(&[0xaffe, 0x0009]);
    dc.slice = 512;
    assert_eq!(dc.run_until_refresh(50_000), Stop::Budget);
    assert_eq!(dc.m.holly.frames, 0);
    for frame in 1..=3 {
        assert_eq!(dc.run_until_refresh(10_000_000), Stop::Budget);
        assert_eq!(dc.m.holly.frames, frame);
        assert_eq!(dc.m.holly.line, 0);
        assert!((1470..=1480).contains(&dc.take_audio().len()));
    }
    assert_eq!(dc.m.holly.frame_hz(), 60);
    dc.m.write32(0xa05f_80d8, (312 << 16) | 863).unwrap();
    assert_eq!(dc.m.holly.frame_hz(), 50);
}
