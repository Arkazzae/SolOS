use psp::devices::{DeviceResult, Devices};
use psp::{Cpu, Import, Memory};

const OUT: u32 = 0x0880_4000;
fn call(d: &mut Devices, m: &mut Memory, nid: u32, args: &[u32], time: u64) -> u32 {
    let mut cpu = Cpu::new(OUT);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let value = d
        .invoke(
            &Import {
                library: "sceCtrl".into(),
                nid,
                stub: OUT,
            },
            &mut cpu,
            m,
            time,
            1,
        )
        .unwrap();
    let DeviceResult::Return(value) = value else {
        panic!("unexpected wait")
    };
    value
}

#[test]
fn scheduled_states_preserve_samples_and_latch_edges_across_an_idle_jump() {
    let mut d = Devices::new();
    let mut m = Memory::new();
    assert_eq!(call(&mut d, &mut m, 0x1f40_11e6, &[1], 0), 0);
    assert!(d.queue_input(0, 0x4000, 10, 200));
    assert!(d.queue_input(33_367, 0x8000, 200, 10));
    assert!(d.queue_input(80_000, 0, 128, 128));
    assert_eq!(call(&mut d, &mut m, 0x3a62_2550, &[OUT, 6], 100_100), 6);
    for (i, (time, buttons, x, y)) in [
        (16684, 0x4000, 10, 200),
        (33367, 0x8000, 200, 10),
        (50050, 0x8000, 200, 10),
        (66734, 0x8000, 200, 10),
        (83417, 0, 128, 128),
        (100100, 0, 128, 128),
    ]
    .into_iter()
    .enumerate()
    {
        let at = OUT + i as u32 * 16;
        assert_eq!(m.read_u32(at).unwrap(), time);
        assert_eq!(m.read_u32(at + 4).unwrap(), buttons);
        assert_eq!(m.read_u8(at + 8).unwrap(), x);
        assert_eq!(m.read_u8(at + 9).unwrap(), y);
    }
    assert_eq!(call(&mut d, &mut m, 0xb1d0_e5cd, &[OUT], 100_100), 6);
    assert_eq!(m.read_u32(OUT).unwrap(), 0xc000);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), 0xc000);
    assert_eq!(m.read_u32(OUT + 8).unwrap(), 0xc000);
    assert!(!d.queue_input(100_099, 0x4000, 0, 0));
}

#[test]
fn transitions_between_samples_do_not_invent_button_edges_and_queue_is_bounded() {
    let mut d = Devices::new();
    let mut m = Memory::new();
    assert!(d.queue_input(100, 0x4000, 128, 128));
    assert!(d.queue_input(200, 0, 128, 128));
    assert_eq!(call(&mut d, &mut m, 0xb1d0_e5cd, &[OUT], 16684), 1);
    assert_eq!(m.read_u32(OUT).unwrap(), 0);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), 0);
    for n in 0..4096 {
        assert!(d.queue_input(20_000 + n, 0, 128, 128));
    }
    assert!(!d.queue_input(30_000, 0x4000, 0, 0));
    assert!(d.queue_input(20_000, 0x8000, 128, 128));
    d.advance(50_000);
    assert!(d.queue_input(50_000, 0x4000, 128, 128));
}
