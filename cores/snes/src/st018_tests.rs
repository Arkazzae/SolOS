use super::*;
use savestate::State;

fn program(words: &[u32]) -> Vec<u8> {
    let mut image = vec![0; PROGRAM + DATA];
    for (i, word) in words.iter().enumerate() {
        image[4 * i..4 * i + 4].copy_from_slice(&word.to_le_bytes());
    }
    image
}

// Read a byte through ARM's input port, look up the reply in data ROM,
// post it and signal the host. Wait for the host to take it before looping.
const LOOKUP: [u32; 12] = [
    0xe3a0_0101, // mov r0, #0x40000000
    0xe3a0_220a, // mov r2, #0xa0000000
    0xe5d0_1020, // ldrb r1, [r0,#0x20]
    0xe311_0008, // tst r1, #8
    0x0aff_fffc, // beq 8
    0xe5d0_1010, // ldrb r1, [r0,#0x10]
    0xe7d2_1001, // ldrb r1, [r2,r1]
    0xe5c0_1000, // strb r1, [r0]
    0xe5c0_1010, // strb r1, [r0,#0x10]
    0xe5d0_1020, // ldrb r1, [r0,#0x20]
    0xe311_0001, // tst r1, #1
    0x1aff_fffc, // bne 0x24
];

fn lookup(pal: bool) -> St018 {
    let mut image = program(&LOOKUP);
    image[48..52].copy_from_slice(&0xeaff_fff4u32.to_le_bytes()); // b 8
    image[PROGRAM + 3] = 0x5a;
    image[PROGRAM + 4] = 0xc3;
    St018::new(&image, pal).unwrap()
}

#[test]
fn reset_delay_mirrors_signal_and_mailboxes() {
    assert!(St018::new(&vec![0; PROGRAM], false).is_none());
    let mut chip = lookup(false);
    assert_eq!(chip.read(0x403800), None);
    assert_eq!(chip.read(0x003900), None);
    chip.run_until(65_536);
    assert_eq!(chip.read(0x3804), Some(0));
    chip.run_until(67_000);
    assert_eq!(chip.read(0x3804), Some(0x80));
    chip.write(0xbf38fb, 3);
    assert_eq!(chip.read(0x803805), Some(0x88));
    chip.run_until(69_000);
    assert_eq!(chip.read(0x3f3804), Some(0x85));
    assert_eq!(chip.read(0x3800), Some(0x5a));
    assert_eq!(chip.read(0x3802), Some(0));
    assert_eq!(chip.read(0x3804), Some(0x85));
    assert_eq!(chip.read_cpu(0x3803), Some(0));
    assert_eq!(chip.read_cpu(0x3804), Some(0x81));
    chip.write(0x3802, 4);
    chip.run_until(70_000);
    assert_eq!(chip.read_cpu(0x3804), Some(0x89));
    assert_eq!(chip.read_cpu(0x803809), Some(0x5a));
    assert_eq!(chip.read_cpu(0x3800), Some(0));
    chip.run_until(71_000);
    assert_eq!(chip.read_cpu(0x3800), Some(0xc3));
    chip.write(0x3804, 1);
    chip.run_until(500_000);
    assert_eq!(chip.read_cpu(0x3804), Some(0));
    chip.write(0x3804, 0);
    chip.run_until(510_000);
    assert_eq!(chip.read_cpu(0x3804), Some(0));
    chip.run_until(570_000);
    assert_eq!(chip.read_cpu(0x3804), Some(0x80));
}

#[test]
fn sliced_execution_and_resumed_mail_agree_with_wait_loop_skipping() {
    for pal in [false, true] {
        let mut a = lookup(pal);
        let mut b = a.clone();
        a.run_until(71_053);
        a.write(0x3802, 3);
        let mut blob = vec![];
        a.save(&mut blob);
        assert!(blob.len() < RAM + 1024);
        let mut resumed = lookup(pal);
        resumed.load(&mut blob.as_slice()).unwrap();
        assert!(resumed.valid_state());
        for t in 1..=97_023 {
            b.run_until(t);
            if t == 71_053 {
                b.write(0x3802, 3);
            }
        }
        let mut expected = vec![];
        b.save(&mut expected);
        for chip in [&mut a, &mut resumed] {
            chip.run_until(97_023);
            let mut actual = vec![];
            chip.save(&mut actual);
            assert!(actual == expected);
            assert_eq!(chip.read_cpu(0x3800), Some(0x5a));
        }
    }
}

#[test]
fn arm_stack_branch_conditions_multiply_and_unaligned_load() {
    let image = program(&[
        0xe59f_d02c, // ldr sp, [pc,#44] (literal at 52)
        0xe3a0_0007, // mov r0, #7
        0xe3a0_1006, // mov r1, #6
        0xeb00_0002, // bl 28
        0xe35d_0000, // cmp sp, #0
        0x15c4_2000, // strbne r2,[r4]
        0xeaff_fffe, // b .
        0xe92d_4003, // push {r0,r1,lr}
        0xe002_0190, // mul r2,r0,r1
        0xe59d_3001, // ldr r3,[sp,#1]
        0xe082_2c23, // add r2,r2,r3,lsr #24
        0xe3a0_4101, // mov r4,#0x40000000
        0xe8bd_8003, // pop {r0,r1,pc}
        0xe000_4000,
    ]);
    let mut chip = St018::new(&image, false).unwrap();
    chip.run_until(80_000);
    assert_eq!(chip.read_cpu(0x3800), Some(49));
    assert_eq!(chip.arm.pc(), 24);
    assert_eq!(&chip.memory.ram[RAM - 12..RAM - 8], &7u32.to_le_bytes());
    assert_eq!(&chip.memory.ram[RAM - 4..], &16u32.to_le_bytes());
    assert!(chip.valid_state());
}

#[test]
fn timer_latch_and_invalid_states() {
    let mut chip = lookup(false);
    for (addr, value) in [(0x20, 1), (0x24, 2), (0x28, 3)] {
        chip.memory.write(0x4000_0000 + addr, true, value);
    }
    chip.memory.write(0x4000_002c, false, 1);
    assert_eq!(chip.memory.bridge.timer, 0x030201);
    chip.run_until(100_000);
    assert!((0x020000..0x030201).contains(&chip.memory.bridge.timer));
    chip.write(0x3804, 1);
    assert_eq!(chip.memory.bridge.timer, 0);
    chip.memory.bridge.startup = 0;
    assert!(!chip.valid_state());
    chip.memory.bridge.startup = STARTUP;
    chip.debt = 100;
    assert!(!chip.valid_state());
    chip.debt = 0;
    chip.fraction = chip.master_hz;
    assert!(!chip.valid_state());
}

#[test]
fn software_interrupt_returns_to_the_caller_bank_and_restores_flags() {
    let image = program(&[
        0xea00_0003, // b 20
        0xeaff_fffe, // undefined vector
        0xe25d_d003, // subs sp,sp,#3 (SVC bank)
        0xe1b0_f00e, // movs pc,lr
        0xeaff_fffe,
        0xe3a0_0101, // mov r0,#0x40000000
        0xe3a0_d007, // mov sp,#7
        0xe321_f0d0, // msr cpsr_c,#0xd0 (user)
        0xe3a0_d055, // mov sp,#0x55
        0xe35d_0055, // cmp sp,#0x55
        0xef00_0000, // swi
        0x05c0_d000, // strbeq sp,[r0]
        0xeaff_fffe,
    ]);
    let mut chip = St018::new(&image, false).unwrap();
    chip.run_until(80_000);
    assert_eq!(chip.read_cpu(0x3800), Some(0x55));
    assert!(chip.valid_state());
}

#[test]
fn multiply_cycle_thresholds_from_arm60() {
    for (shift, count) in [(0, 2), (1, 3), (2, 3), (3, 4), (28, 16), (29, 17), (31, 17)] {
        let image = program(&[
            0xe59f_1000, // ldr r1,[pc]
            0xe002_0191, // mul r2,r1,r1
            1 << shift,
        ]);
        let mut chip = St018::new(&image, false).unwrap();
        assert_eq!(chip.arm.step(&mut chip.memory), 3);
        assert_eq!(chip.arm.step(&mut chip.memory), count);
    }
}

#[test]
fn snes_reset_send_and_resume_before_receiving_the_reply() {
    use crate::{Error, Mapper, Snes};

    let mut rom = vec![0; 0x8000];
    rom[0x7fbf] = 2;
    rom[0x7fd5] = 0x30;
    rom[0x7fd6] = 0xf5;
    rom[0x7ffc..0x7ffe].copy_from_slice(&0x8000u16.to_le_bytes());
    let code = [
        0xa9, 1, 0x8d, 4, 0x38, 0x9c, 4, 0x38, // pulse reset
        0xad, 4, 0x38, 0x10, 0xfb, // wait for bit 7
        0xa9, 3, 0x8d, 2, 0x38, // send index
        0xad, 4, 0x38, 0x29, 1, 0xf0, 0xf9, // wait for bit 0
        0xad, 0, 0x38, 0x8f, 1, 0, 0x70, 0xdb, // reply to SRAM, STP
    ];
    rom[..code.len()].copy_from_slice(&code);
    assert_eq!(Snes::new(&rom).err(), Some(Error::MissingFirmware("st018")));
    assert_eq!(
        Snes::with_firmware(&rom, Some(&[0; 8192])).err(),
        Some(Error::BadFirmware)
    );
    let image = lookup(false).memory.firmware;
    let mut machine = Snes::with_firmware(&rom, Some(&image)).unwrap();
    assert_eq!(machine.cartridge().mapper, Mapper::St018);
    for _ in 0..10_000 {
        machine.step();
        if machine.peek(0x3804) & 1 != 0 {
            break;
        }
    }
    assert_eq!(machine.peek(0x3800), 0x5a);
    let mut resumed = Snes::with_firmware(&rom, Some(&image)).unwrap();
    resumed.load_state(&machine.save_state()).unwrap();
    for snes in [&mut machine, &mut resumed] {
        snes.run_frame([0; 2]);
        assert!(snes.stopped());
        assert_eq!(snes.save_data().unwrap()[1], 0x5a);
        assert_eq!(snes.peek(0xf08001), 0x5a); // upper SRAM mirror
        assert_eq!(snes.peek(0x3800), 0);
    }
    assert_eq!(machine.save_state(), resumed.save_state());
}
