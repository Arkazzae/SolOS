//! Exercise the browser's clock sequence with a synthetic MBC3 cartridge.
use solweb::*;

fn cartridge(system: &str, kind: u8, firmware: bool) {
    let mut rom = vec![0u8; 0x8000];
    rom[0x100..0x102].copy_from_slice(&[0x18, 0xfe]); // JR -2
    rom[0x143] = if system == "gbc" { 0x80 } else { 0 };
    rom[0x147] = kind;
    rom[0x149] = if kind == 0x0f { 0 } else { 2 };
    if firmware {
        // The adapter runs a minimal STP firmware, as in the browser test.
        let mut bios = vec![0u8; 0x8000];
        bios[0x7fd5..0x7fd7].copy_from_slice(&[0x20, 0xe3]);
        bios[0x7ffd] = 0x80;
        bios[0] = 0xdb;
        unsafe { attach(b"sgb.rom".as_ptr(), 7, bios.as_ptr(), bios.len()) };
    }
    assert_eq!(unsafe { open(system.as_ptr(), system.len(), rom.as_ptr(), rom.len()) }, 0);
}

fn output(n: usize) -> Vec<u8> {
    assert_eq!(n, out_len());
    unsafe { std::slice::from_raw_parts(out(), n) }.to_vec()
}

fn clock() -> [u8; 5] {
    let battery = output(sram().try_into().unwrap());
    std::array::from_fn(|i| battery[battery.len() - 48 + i * 4])
}

fn restore(state: &[u8], now: f64) {
    assert_eq!(unsafe { load_state(state.as_ptr(), state.len()) }, 0);
    set_clock(now, -3600);
}

#[test]
fn resume_applies_utc_once_even_if_sram_was_loaded_first() {
    for (sys, kind, firmware) in [("gb", 0x0f, false), ("gbc", 0x10, false),
                                  ("sgb", 0x10, false), ("sgb", 0x10, true)] {
        cartridge(sys, kind, firmware);
        set_clock(1_000., 3600);
        let battery = output(sram() as usize);
        let raw = output(save_state());
        let saved = output(save_checkpoint());
        assert!(saved.starts_with(&raw));
        close();

        cartridge(sys, kind, firmware);
        let now = 1_000. + 86_400. + 3661.;
        set_clock(now, 0);
        unsafe { load_sram(battery.as_ptr(), battery.len()) };
        assert_eq!(clock(), [1, 1, 1, 1, 0]);
        restore(&saved, now);
        assert_eq!(clock(), [1, 1, 1, 1, 0], "{sys}, firmware={firmware}");
        set_clock(now + 50., 7200);
        assert_eq!(clock(), [1, 1, 1, 1, 0], "saving must not count time twice");

        // A manual slot has its own timestamp, independent of newer SRAM.
        restore(&saved, 1_006.);
        assert_eq!(clock(), [6, 0, 0, 0, 0]);
        restore(&saved, 990.);
        assert_eq!(clock(), [0; 5], "a backwards clock cannot rewind the cartridge");

        // Raw snapshots remain valid for older saves and rollback.
        restore(&raw, now);
        assert_eq!(clock(), [0; 5]);
        assert!(output(save_state()) == raw);
        close();
    }
}

#[test]
fn a_halted_clock_and_non_timer_mbc3_are_untouched() {
    cartridge("gb", 0x0f, false);
    set_clock(1_000., 0);
    let mut battery = output(sram() as usize);
    battery[0] = 15;
    battery[16] = 0x40;
    unsafe { load_sram(battery.as_ptr(), battery.len()) };
    let slot = output(save_checkpoint());
    restore(&slot, 30_000.);
    assert_eq!(clock(), [15, 0, 0, 0, 0x40]);
    close();

    cartridge("gbc", 0x13, false);
    set_clock(1_000., 0);
    assert!(output(save_state()) == output(save_checkpoint()));
    close();
}

#[test]
fn rejected_checkpoint_does_not_replace_the_clock_or_apply_a_pending_delta() {
    cartridge("gb", 0x0f, false);
    set_clock(1_000., 0);
    let mut saved = output(save_checkpoint());
    saved[0] ^= 0x80;
    assert_eq!(unsafe { load_state(saved.as_ptr(), saved.len()) }, -1);
    set_clock(1_040., 0);
    assert_eq!(clock(), [0; 5]);
    close();
}

#[test]
fn gba_rtc_uses_local_time_once_after_resume() {
    let mut rom = vec![0u8; 0x200];
    rom[..4].copy_from_slice(&0xeaff_fffeu32.to_le_bytes()); // ARM branch to self
    rom[0x100..0x108].copy_from_slice(b"SIIRTC_V");
    assert_eq!(unsafe { open(b"gba".as_ptr(), 3, rom.as_ptr(), rom.len()) }, 0);
    set_clock(1_700_000_000., 3600);
    let mut expected = gba::Gba::new(&rom).unwrap();
    expected.set_clock(1_700_003_600);
    let raw = output(save_state());
    assert!(raw == expected.save_state());
    assert!(output(save_checkpoint()) == raw);
    restore(&raw, 1_700_100_000.);
    expected.load_state(&raw).unwrap();
    expected.set_clock(1_700_096_400);
    set_clock(1_700_200_000., 0); // periodic saves leave the running clock alone
    assert!(expected.save_state() != raw);
    assert!(output(save_state()) == expected.save_state());
    close();
}
