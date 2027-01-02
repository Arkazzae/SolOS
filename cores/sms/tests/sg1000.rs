mod support;

use sms::{Error, Region, Sms, System};

#[test]
fn z80_draws_from_vram_handles_frame_interrupts_and_reads_two_pads() {
    let mut sg = Sms::new(&support::sg_rom(), System::Sg1000).unwrap();
    assert_eq!((sg.system(), sg.region()), (System::Sg1000, Region::Japan));
    assert_eq!(sg.dimensions(), (256, 192));
    assert_eq!(sg.ram().len(), 1024);
    assert!((sg.frame_hz() - 59.92).abs() < 0.01);
    sg.run_frame([0; 2]);
    sg.run_frame([sms::BUTTON_1, sms::UP | sms::LEFT | sms::BUTTON_2]);
    assert_eq!(&sg.ram()[..6], &[2, 0x80, 0xaf, 0xf6, 0, 1]);
    assert_eq!(sg.video_memory()[0x1800], 1);
    assert_eq!(&sg.frame()[..4], &[0xffff; 4]);
    assert_eq!(sg.frame()[4], 0xfaaa); // backdrop is light red until the ISR
    sg.run_frame([sms::START, 0]);
    assert_eq!(sg.frame()[4], 0x2628);
    sg.run_frame([sms::START, 0]);
    assert_eq!(sg.ram()[4], 1);
    sg.run_frame([0; 2]);
    sg.run_frame([0, sms::START]);
    assert_eq!(sg.ram()[4], 2);
    assert_eq!(sg.ram()[0], 6);
    assert!(sg.audio().chunks_exact(2).all(|p| p[0] == p[1]));
    assert!(sg.audio().iter().any(|&v| v < 0));
    assert!(sg.audio().iter().any(|&v| v > 0));
}

#[test]
fn sg_states_replay_interrupts_sound_and_input_and_are_console_specific() {
    let rom = support::sg_rom();
    let mut a = Sms::new(&rom, System::Sg1000).unwrap();
    a.run_frame([0; 2]);
    a.run_frame([sms::START, sms::RIGHT]);
    let state = a.save_state();
    let mut b = Sms::new(&rom, System::Sg1000).unwrap();
    b.load_state(&state).unwrap();
    for keys in [sms::START, sms::BUTTON_1, sms::START, 0] {
        a.run_frame([keys, 0]);
        b.run_frame([keys, 0]);
        assert_eq!(a.ram(), b.ram());
        assert_eq!(a.audio(), b.audio());
        assert_eq!(a.frame(), b.frame());
        assert!(a.save_state() == b.save_state());
    }
    assert_eq!(a.ram()[4], 2);
    let before = a.save_state();
    for other in [
        Sms::bios(&rom, Region::Japan).unwrap(),
        Sms::with_region(&rom, System::MasterSystem, Region::Japan).unwrap(),
        Sms::with_region(&rom, System::GameGear, Region::Japan).unwrap(),
        Sms::with_region(&rom, System::Sg1000, Region::Europe).unwrap(),
    ] {
        assert_eq!(a.load_state(&other.save_state()), Err(Error::BadState));
    }
    assert_eq!(
        a.load_state(&state[..state.len() - 1]),
        Err(Error::BadState)
    );
    assert!(a.save_state() == before);
    a.reset();
    assert_eq!(a.ram(), &[0; 1024]);
    a.run_frame([0; 2]);
    assert_eq!(a.ram()[0], 1);
}

#[test]
fn direct_cartridge_selects_high_rom_and_ignores_sms_bank_and_memory_ports() {
    let mut rom = vec![0; 0xc000];
    rom[0x4000] = 0x4a;
    rom[0xbfff] = 0xba;
    rom[0x7fe6..0x7fea].copy_from_slice(&[1, 0, 255, 255]); // would match Codemasters
    let program = [
        0x3e, 0, 0x32, 0xfe, 0xff, // not a mapper register here
        0x3e, 0xff, 0xd3, 0x3e, // not a memory control register either
        0x32, 0, 0x40, // writes to ROM have no effect
        0x3a, 0, 0x40, 0x32, 0, 0xc0, 0x3a, 0xff, 0xbf, 0x32, 1, 0xfc, 0xdb, 0x7e, 0x32, 2,
        0xcc, // no SMS V counter
        0x76,
    ];
    rom[..program.len()].copy_from_slice(&program);
    let mut sg = Sms::new(&rom, System::Sg1000).unwrap();
    sg.run_frame([0; 2]);
    assert_eq!(&sg.ram()[..3], &[0x4a, 0xba, 0xff]);
    assert!(sg.save_data().is_none());
    assert_eq!(sg.load_save_data(&[]), Err(Error::SaveSize));
    assert!(Sms::new(&[], System::Sg1000).is_err());
    rom.push(0);
    assert!(Sms::new(&rom, System::Sg1000).is_err());
}
