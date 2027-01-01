//! The AICA's control side: the ARM7 held in reset and let go, the handshake through sound RAM, the timers, and
//! the FIQ the ARM takes for an interrupt and the way it accepts it.

use dreamcast::aica::{Aica, SAMPLE_CYCLES};
use dreamcast::cpu::Bus;
use dreamcast::Machine;

const AL: u32 = 0xE000_0000;

fn mov(rd: u32, imm8: u32, rot: u32) -> u32 {
    AL | 0x03A0_0000 | rd << 12 | rot << 8 | imm8
}

fn add(rd: u32, rn: u32, imm8: u32, rot: u32) -> u32 {
    AL | 0x0280_0000 | rn << 16 | rd << 12 | rot << 8 | imm8
}

fn str(rd: u32, rn: u32) -> u32 {
    AL | 0x0580_0000 | rn << 16 | rd << 12
}

fn load(ram: &mut [u8], at: usize, code: &[u32]) {
    for (i, w) in code.iter().enumerate() {
        ram[at + 4 * i..at + 4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
}

fn word(ram: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(ram[at..at + 4].try_into().unwrap())
}

#[test]
fn the_arm_is_held_in_reset_until_the_sh4_lets_it_go() {
    let mut aica = Aica::new();
    let mut ram = vec![0u8; 0x2_0000];
    // MOV r1, #1; STR r1, [r0, #0x5C]-ish: store to address 0x5C through r2; then loop.
    load(&mut ram, 0, &[mov(1, 1, 0), mov(2, 0x5C, 0), str(1, 2), 0xEAFF_FFFE]);
    assert_eq!(aica.read(0x2C00, 1), 1, "in reset from power-on");
    for _ in 0..4 {
        aica.sample(&mut ram);
    }
    assert_eq!(word(&ram, 0x5C), 0, "held: nothing runs");
    aica.write(0x2C00, 4, 0);
    assert!(aica.arm_running());
    aica.sample(&mut ram);
    assert_eq!(word(&ram, 0x5C), 1, "released: the driver's first words run");
    // Back into reset puts the ARM at the start again.
    aica.write(0x2C00, 1, 1);
    assert!(!aica.arm_running());
    assert_eq!(aica.arm.r[15], 0);
}

#[test]
fn registers_are_sixteen_bits_wide_to_a_word_access() {
    let mut aica = Aica::new();
    // A channel's start-address register (the first of a channel is the key register, which is not plain).
    aica.write(0x0104, 4, 0xABCD_1234);
    assert_eq!(aica.read(0x0104, 4), 0x1234);
    assert_eq!(aica.read(0x0104, 2), 0x1234);
    assert_eq!(aica.read(0x0104, 1), 0x34);
    assert_eq!(aica.read(0x0105, 1), 0x12);
    aica.write(0x0105, 1, 0x99);
    assert_eq!(aica.read(0x0104, 2), 0x9934);
    // KYONEX, bit 15 of a channel's first register, reads back clear: it is a trigger.
    aica.write(0x0100, 2, 0x8000);
    assert_eq!(aica.read(0x0100, 2), 0);
}

#[test]
fn timer_a_counts_samples_and_raises_its_interrupt_on_both_sides() {
    let mut aica = Aica::new();
    let mut ram = vec![0u8; 0x2_0000];
    // Timer A one count per sample, at 0xFE; enable it for the SH-4 as well.
    aica.write(0x2890, 4, 0xFE);
    aica.write(0x28B4, 4, 1 << 6); // MCIEB: timer A
    aica.sample(&mut ram);
    assert!(!aica.sh4_pending());
    aica.sample(&mut ram);
    assert_eq!(aica.read(0x2890, 1), 0x00, "wrapped");
    assert!(aica.sh4_pending(), "timer A is pending for the SH-4");
    assert_ne!(aica.read(0x28B8, 2) & (1 << 6), 0);
    aica.write(0x28BC, 4, 1 << 6); // MCIRE: acknowledge
    assert!(!aica.sh4_pending());
    // A slower timer counts every 2^n samples.
    aica.write(0x2894, 4, 0x0200 | 0xFF); // timer B: divide by 4, at 0xFF
    for _ in 0..3 {
        aica.sample(&mut ram);
    }
    assert_eq!(aica.read(0x2894, 1), 0xFF);
    aica.sample(&mut ram);
    assert_eq!(aica.read(0x2894, 1), 0x00);
    assert_ne!(aica.read(0x28A0, 2) & (1 << 7), 0, "and pending for the ARM");
}

#[test]
fn the_arm_takes_a_fiq_for_an_enabled_interrupt_and_accepts_it() {
    let mut aica = Aica::new();
    let mut ram = vec![0u8; 0x2_0000];
    // 0x00: B 0x80. 0x1C: the FIQ handler. 0x80: enable interrupts and spin.
    let handler = [
        mov(8, 1, 0),             // r8 (FIQ's own) = 1
        mov(10, 1, 12),           // r10 = 0x100
        str(8, 10),               // [0x100] = 1: the handler ran
        mov(9, 0x80, 4),          // r9 = 0x800000
        add(9, 9, 0x2D, 12),      // + 0x2D00
        add(9, 9, 4, 0),          // + 4: the accept register
        str(8, 9),                // accept
        mov(11, 0x80, 4),         // r11 = 0x800000
        add(11, 11, 0x28, 12),    // + 0x2800
        add(11, 11, 0xA4, 0),     // + 0xA4: SCIRE
        mov(12, 0x40, 0),
        str(12, 11),              // acknowledge timer A
        AL | 0x025E_F004,         // SUBS pc, lr, #4
    ];
    load(&mut ram, 0, &[AL | 0x0A00_001E]); // B: pc + 8 + 0x1E words = 0x80
    load(&mut ram, 0x1C, &handler);
    // MSR cpsr_c, #0x1F (system, interrupts open); B .
    load(&mut ram, 0x80, &[AL | 0x0320_F000 | 1 << 16 | 0x1F, 0xEAFF_FFFE]);
    // Timer A to wrap on the next sample, FIQ for it with level 3 (SCILV0 and SCILV1 bit 6).
    aica.write(0x2890, 4, 0xFF);
    aica.write(0x289C, 4, 1 << 6);
    aica.write(0x28A8, 4, 1 << 6);
    aica.write(0x28AC, 4, 1 << 6);
    aica.write(0x2C00, 4, 0);
    aica.sample(&mut ram); // the ARM gets to its loop; the timer wraps and the line rises
    aica.sample(&mut ram); // the FIQ is taken and run
    assert_eq!(word(&ram, 0x100), 1, "the handler ran");
    assert_eq!(aica.read(0x28A0, 2) & (1 << 6), 0, "and acknowledged the interrupt");
    assert_eq!(aica.arm.mode(), 0x1F, "back in the loop");
    assert_eq!(aica.arm.r[15] & !3, 0x84, "spinning on the branch to itself");
}

#[test]
fn the_sh4_reaches_the_aica_through_the_machine_and_hears_it_by_istext() {
    let mut m = Machine::new();
    // Registers at 0x00700000, sound RAM at 0x00800000.
    m.write32(0xA070_0000 + 0x2890, 0xFF).unwrap(); // timer A about to wrap
    m.write32(0xA070_0000 + 0x28B4, 1 << 6).unwrap(); // MCIEB
    m.write32(0xA080_0010, 0xC0DE).unwrap();
    assert_eq!(m.aram[0x10], 0xDE);
    m.cycles = SAMPLE_CYCLES + 1;
    m.tick();
    assert_eq!(m.holly.istext & 2, 2, "the AICA asks the SH-4 for an interrupt");
    m.write32(0xA070_0000 + 0x28BC, 1 << 6).unwrap();
    assert_eq!(m.holly.istext & 2, 0);
}
