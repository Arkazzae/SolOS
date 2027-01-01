//! Play using the picture, pad and sound. Resume after winning and cold boot from the guest disk.
use std::process::Command;
use xbox::machine::Machine;
use xbox::ohci::Pad;

const GOLD: u16 = 0xfe0b;
const MINT: u16 = 0x5ffa;

fn best_glyph(picture: &[u16]) -> [u8; 5] {
    std::array::from_fn(|row| {
        let start = (36 + 2 * row) * 720 + 538;
        (0..5).fold(0, |mask, x| {
            (mask << 1) | u8::from(picture[start + 2 * x] == GOLD)
        })
    })
}

fn check_cold_boot(bytes: &[u8], previous: &Machine) {
    let mut machine = Machine::load_xbe(bytes).unwrap();
    assert_eq!(previous.kernel.filesystem().open_count(), 0);
    let data = previous.kernel.filesystem().save_data_volume().unwrap();
    let fs = machine.kernel.filesystem().with_data_volume(&data).unwrap();
    machine.kernel.configure_filesystem(fs).unwrap();
    machine.set_render(true);
    machine.memory.set_pad(Some(Pad::default()));
    let mut picture = Vec::new();
    while machine.refreshes < 30 {
        assert!(machine.steps < 2_000_000);
        machine.step_or_skip().unwrap();
    }
    machine.scanout(&mut picture).unwrap().unwrap();
    assert_eq!(best_glyph(&picture), [14, 17, 14, 17, 14]); // BEST 8
    assert!((0..8).all(|i| picture[36 * 720 + 272 + i * 23] != GOLD));
    assert_eq!(machine.kernel.filesystem().open_count(), 0);
}

#[test]
#[ignore = "requires an x86 GCC and GNU ld with elf_i386"]
fn lose_restart_win_and_restart_through_usb() {
    let path = std::env::temp_dir().join(format!("beacon-{}.xbe", std::process::id()));
    let built = Command::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/examples/beacon/build.sh"
    ))
    .arg(&path)
    .status()
    .unwrap();
    assert!(built.success());
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let mut machine = Machine::load_xbe(&bytes).unwrap();
    machine.set_render(true);
    let mut pad = Pad::default();
    let mut picture = Vec::new();
    let mut audio = Vec::new();
    let mut samples = 0;
    let mut phase = 0;
    let mut score = 0;
    for _ in 0..1300 {
        machine.memory.set_pad(Some(pad));
        let refresh = machine.refreshes;
        while refresh == machine.refreshes {
            assert!(machine.steps < 20_000_000);
            machine.step_or_skip().unwrap();
        }
        machine.drain_audio(&mut audio);
        samples += audio.iter().filter(|&&s| s != 0).count();
        if machine.scanout(&mut picture).unwrap().is_none() {
            continue;
        }
        let pixel = |x: usize, y: usize| picture[y * 720 + x];
        let hearts = (0..3).filter(|i| pixel(592 + i * 30, 36) == 0xfb0c).count();
        score = (0..8).filter(|i| pixel(272 + i * 23, 36) == GOLD).count();
        let Some(ship) = picture[415 * 720..416 * 720]
            .iter()
            .position(|&p| p == MINT)
        else {
            continue;
        };
        let ship = ship as i32 + 44;
        pad = Pad::default();
        match phase {
            0 if hearts > 0 => pad.buttons = 4,
            0 => {
                assert_eq!(score, 0);
                assert_eq!(best_glyph(&picture), [14, 17, 17, 17, 14]); // BEST 0
                pad.buttons = 16;
                phase = 1;
            }
            1 if hearts == 0 => pad.buttons = 16,
            1 if score < 8 => {
                assert_eq!(hearts, 3);
                let Some(star) = picture[72 * 720..409 * 720].iter().position(|&p| p == GOLD)
                else {
                    continue;
                };
                let delta = (star % 720) as i32 + 2 - ship;
                if delta.abs() > 19 {
                    pad.left[0] = if delta < 0 { i16::MIN } else { i16::MAX };
                }
            }
            1 => {
                assert_eq!(hearts, 3);
                let state = machine.save_state();
                let mut resumed = Machine::load_xbe(&bytes).unwrap();
                resumed.load_state(&state).unwrap();
                let mut restored = Vec::new();
                resumed.scanout(&mut restored).unwrap().unwrap();
                assert!(picture == restored);
                assert_eq!(
                    resumed.kernel.filesystem().save_data_volume(),
                    machine.kernel.filesystem().save_data_volume()
                );
                machine = resumed;
                pad.analog[0] = 255;
                phase = 2;
            }
            _ if score == 8 => pad.analog[0] = 255,
            _ => {
                assert_eq!((score, hearts), (0, 3));
                assert!(samples >= 10 * 4800, "only {samples} nonzero samples");
                assert_eq!(best_glyph(&picture), [14, 17, 14, 17, 14]);
                check_cold_boot(&bytes, &machine);
                return;
            }
        }
    }
    panic!("game stuck in phase {phase}, score {score}, {samples} nonzero samples");
}
