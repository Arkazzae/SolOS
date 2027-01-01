use psp::devices::{DeviceResult, Devices};
use psp::{Cpu, Import, Memory};

const OUTPUT: u32 = 0x0880_1000;
const RETURN: u32 = 0x0880_2000;
const CROSS: u32 = 0x4000;
const SQUARE: u32 = 0x8000;

#[test]
fn rejected_nested_device_waits_preserve_outer_tokens_and_immediate_results() {
    let (mut devices, mut cpu, mut memory) = setup();
    let display = Import {
        library: "sceDisplay".into(),
        nid: 0x984c_27e7,
        stub: RETURN,
    };
    assert_eq!(
        devices
            .invoke_with_wait_allowed(&display, &mut cpu, &mut memory, 0, 1, false)
            .unwrap(),
        DeviceResult::Return(0x8002_01a7)
    );
    assert_eq!(
        devices
            .invoke_with_wait_allowed(&display, &mut cpu, &mut memory, 20_000, 1, true)
            .unwrap(),
        DeviceResult::WaitUntil(33_367)
    );
    assert_eq!(
        devices
            .invoke_with_wait_allowed(&display, &mut cpu, &mut memory, 21_000, 1, false)
            .unwrap(),
        DeviceResult::Return(0x8002_01a7)
    );
    assert_eq!(
        devices
            .invoke_with_wait_allowed(&display, &mut cpu, &mut memory, 33_367, 1, false)
            .unwrap(),
        DeviceResult::Return(0)
    );
    let drive = Import {
        library: "sceUmdUser".into(),
        nid: 0x5620_2973,
        stub: RETURN,
    };
    cpu.r[4] = 0x20;
    cpu.r[5] = 100;
    assert_eq!(
        devices
            .invoke_with_wait_allowed(&drive, &mut cpu, &mut memory, 40_000, 1, false)
            .unwrap(),
        DeviceResult::Return(0x8002_01a7)
    );
    assert_eq!(
        devices
            .invoke_with_wait_allowed(&drive, &mut cpu, &mut memory, 50_000, 1, true)
            .unwrap(),
        DeviceResult::WaitUntil(50_100)
    );
    assert_eq!(
        devices
            .invoke_with_wait_allowed(&drive, &mut cpu, &mut memory, 50_010, 1, false)
            .unwrap(),
        DeviceResult::Return(0x8002_01a7)
    );
    assert_eq!(
        devices
            .invoke_with_wait_allowed(&drive, &mut cpu, &mut memory, 50_100, 1, false)
            .unwrap(),
        DeviceResult::Return(0x8002_01a8)
    );
}

fn setup() -> (Devices, Cpu, Memory) {
    (Devices::new(), Cpu::new(0x0880_4000), Memory::new())
}

#[test]
fn firmware_clock_aliases_update_the_same_visible_clock_state() {
    let (mut devices, mut cpu, mut memory) = setup();
    for (nid, frequency) in [(0xebd1_77d6, 333), (0x4699_89ad, 222)] {
        assert_eq!(
            call(
                &mut devices,
                &mut cpu,
                &mut memory,
                "scePower",
                nid,
                &[frequency, frequency, frequency / 2],
                0,
                1
            ),
            DeviceResult::Return(0)
        );
        assert_eq!(
            call(
                &mut devices,
                &mut cpu,
                &mut memory,
                "scePower",
                0xfee0_3a2f,
                &[],
                0,
                1
            ),
            DeviceResult::Return(frequency)
        );
        assert_eq!(
            call(
                &mut devices,
                &mut cpu,
                &mut memory,
                "scePower",
                nid,
                &[frequency, frequency + 1, frequency / 2],
                0,
                1
            ),
            DeviceResult::Return(0x8000_01fe)
        );
        assert_eq!(
            call(
                &mut devices,
                &mut cpu,
                &mut memory,
                "scePower",
                0xfee0_3a2f,
                &[],
                0,
                1
            ),
            DeviceResult::Return(frequency)
        );
    }
}

// Keep the guest-call arguments, clock and thread identity visible at each
// call site; they are the behaviors these concurrency tests compare.
#[allow(clippy::too_many_arguments)]
fn call(
    devices: &mut Devices,
    cpu: &mut Cpu,
    memory: &mut Memory,
    library: &str,
    nid: u32,
    args: &[u32],
    clock: u64,
    thread: u32,
) -> DeviceResult {
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: library.into(),
        nid,
        stub: 0x0880_4000,
    };
    assert!(Devices::supports(&import), "{library} {nid:08x}");
    devices.invoke(&import, cpu, memory, clock, thread).unwrap()
}

#[test]
fn controller_read_waits_without_touching_outputs_then_returns_a_real_sample() {
    let (mut devices, mut cpu, mut memory) = setup();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x1f803938,
            &[OUTPUT, 1],
            0,
            1
        ),
        DeviceResult::Return(1)
    );
    devices.set_input(CROSS, 10, 240);
    memory.fill(OUTPUT, 16, 0xaa).unwrap();
    cpu.r[2] = 0x1234;
    let deadline = match call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceCtrl",
        0x1f803938,
        &[OUTPUT, 1],
        0,
        1,
    ) {
        DeviceResult::WaitUntil(deadline) => deadline,
        other => panic!("{other:?}"),
    };
    assert_eq!(deadline, 16684);
    assert_eq!(memory.read(OUTPUT, 16).unwrap(), [0xaa; 16]);
    assert_eq!(cpu.r[2], 0x1234);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x1f803938,
            &[OUTPUT, 1],
            deadline,
            1
        ),
        DeviceResult::Return(1)
    );
    assert_eq!(memory.read_u32(OUTPUT).unwrap(), deadline as u32);
    assert_eq!(memory.read_u32(OUTPUT + 4).unwrap(), CROSS);
    assert_eq!(memory.read(OUTPUT + 8, 2).unwrap(), [128, 128]);
}

#[test]
fn controller_peek_does_not_consume_and_negative_data_inverts_user_buttons() {
    let (mut devices, mut cpu, mut memory) = setup();
    devices.set_input(CROSS | 0x8000_0000, 1, 2);
    let clock = Devices::next_vblank(0);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x3a622550,
            &[OUTPUT, 1],
            clock,
            1
        ),
        DeviceResult::Return(1)
    );
    assert_eq!(memory.read_u32(OUTPUT + 4).unwrap(), CROSS);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0xc152080a,
            &[RETURN, 1],
            clock,
            1
        ),
        DeviceResult::Return(1)
    );
    assert_eq!(memory.read_u32(RETURN + 4).unwrap(), !CROSS);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x1f803938,
            &[OUTPUT, 1],
            clock,
            1
        ),
        DeviceResult::Return(1)
    );
    assert!(matches!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x1f803938,
            &[OUTPUT, 1],
            clock,
            1
        ),
        DeviceResult::WaitUntil(_)
    ));
}

#[test]
fn controller_sampling_cycle_and_analog_mode_have_observable_effects() {
    let (mut devices, mut cpu, mut memory) = setup();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x6a2774f3,
            &[5554],
            0,
            1
        ),
        DeviceResult::Return(0x8000_01fe)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x6a2774f3,
            &[6000],
            0,
            1
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x1f4011e6,
            &[1],
            0,
            1
        ),
        DeviceResult::Return(0)
    );
    devices.set_input(SQUARE, 10, 240);
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceCtrl",
        0x3a622550,
        &[OUTPUT, 1],
        6000,
        1,
    );
    assert_eq!(memory.read(OUTPUT + 8, 2).unwrap(), [10, 240]);
    assert_eq!(memory.read_u32(OUTPUT).unwrap(), 6000);
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceCtrl",
        0x02baad91,
        &[RETURN],
        6000,
        1,
    );
    assert_eq!(memory.read_u32(RETURN).unwrap(), 6000);
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceCtrl",
        0xda6b76a1,
        &[RETURN],
        6000,
        1,
    );
    assert_eq!(memory.read_u32(RETURN).unwrap(), 1);
}

#[test]
fn controller_latches_accumulate_edges_and_read_clears_them() {
    let (mut devices, mut cpu, mut memory) = setup();
    devices.set_input(CROSS, 128, 128);
    devices.advance(16684);
    devices.set_input(SQUARE, 128, 128);
    devices.advance(33367);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0xb1d0e5cd,
            &[OUTPUT],
            33367,
            1
        ),
        DeviceResult::Return(2)
    );
    assert_eq!(memory.read_u32(OUTPUT).unwrap(), CROSS | SQUARE);
    assert_eq!(memory.read_u32(OUTPUT + 4).unwrap(), CROSS);
    assert_eq!(memory.read_u32(OUTPUT + 8).unwrap(), CROSS | SQUARE);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x0b588501,
            &[RETURN],
            33367,
            1
        ),
        DeviceResult::Return(2)
    );
    assert_eq!(
        memory.read(OUTPUT, 16).unwrap(),
        memory.read(RETURN, 16).unwrap()
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0xb1d0e5cd,
            &[OUTPUT],
            33367,
            1
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(memory.read(OUTPUT, 16).unwrap(), [0; 16]);
}

#[test]
fn controller_history_is_bounded_after_large_time_jumps_and_bad_outputs_do_not_consume() {
    let (mut devices, mut cpu, mut memory) = setup();
    devices.set_input(CROSS, 128, 128);
    let now = 60 * 60 * 1_000_000;
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x1f803938,
            &[OUTPUT, 64],
            now,
            1
        ),
        DeviceResult::Return(63)
    );
    assert_eq!(memory.read_u32(OUTPUT + 4).unwrap(), CROSS);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x1f803938,
            &[OUTPUT, 65],
            now,
            1
        ),
        DeviceResult::Return(0x8000_0104)
    );
    let next = Devices::next_vblank(now);
    let import = Import {
        library: "sceCtrl".into(),
        nid: 0x1f803938,
        stub: 0,
    };
    cpu.r[4..6].copy_from_slice(&[0x0a00_0000, 1]);
    assert!(
        devices
            .invoke(&import, &mut cpu, &mut memory, next, 1)
            .is_err()
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceCtrl",
            0x1f803938,
            &[OUTPUT, 1],
            next,
            1
        ),
        DeviceResult::Return(1)
    );
}

#[test]
fn vblank_retry_completes_once_and_is_independent_for_each_thread() {
    let (mut devices, mut cpu, mut memory) = setup();
    let wait = call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceDisplay",
        0x984c27e7,
        &[],
        1000,
        1,
    );
    assert_eq!(wait, DeviceResult::WaitUntil(16684));
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x984c27e7,
            &[],
            5000,
            1
        ),
        wait
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x984c27e7,
            &[],
            5000,
            2
        ),
        wait
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x984c27e7,
            &[],
            16684,
            1
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x984c27e7,
            &[],
            16684,
            1
        ),
        DeviceResult::WaitUntil(33367)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x984c27e7,
            &[],
            16684,
            2
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x36cdfade,
            &[],
            16684,
            3
        ),
        DeviceResult::Return(0)
    );
}

#[test]
fn display_framebuffer_latches_at_vblank_and_reports_active_or_pending_state() {
    let (mut devices, mut cpu, mut memory) = setup();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x289d82fe,
            &[0x0408_8000, 512, 0, 1],
            1000,
            1
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(devices.framebuffer(1000).address, 0x0400_0000);
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceDisplay",
        0xeeda2e54,
        &[OUTPUT, OUTPUT + 4, OUTPUT + 8, 1],
        1000,
        1,
    );
    assert_eq!(memory.read_u32(OUTPUT).unwrap(), 0x0408_8000);
    assert_eq!(memory.read_u32(OUTPUT + 8).unwrap(), 0);
    let fb = devices.framebuffer(16684);
    assert_eq!(
        (fb.address, fb.stride, fb.format, fb.width, fb.height),
        (0x0408_8000, 512, 0, 480, 272)
    );
    assert_ne!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x289d82fe,
            &[0x0400_0004, 512, 3, 0],
            16684,
            1
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(devices.framebuffer(16684), fb);
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceDisplay",
        0x289d82fe,
        &[0, 0, 3, 0],
        16684,
        1,
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0xb4f378fa,
            &[],
            16684,
            1
        ),
        DeviceResult::Return(0)
    );
}

#[test]
fn display_mode_waits_and_frequency_returns_in_fpu_register() {
    let (mut devices, mut cpu, mut memory) = setup();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x0e20f177,
            &[0, 480, 272],
            0,
            1
        ),
        DeviceResult::WaitUntil(16684)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x0e20f177,
            &[0, 480, 272],
            16684,
            1
        ),
        DeviceResult::Return(0)
    );
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceDisplay",
        0xdba6c4c4,
        &[],
        16684,
        1,
    );
    assert!((f32::from_bits(cpu.fpu.r[0]) - 59.94006).abs() < 0.00001);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x9c6eaad7,
            &[],
            16684,
            1
        ),
        DeviceResult::Return(1)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x4d4e10ec,
            &[],
            16684,
            1
        ),
        DeviceResult::Return(1)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceDisplay",
            0x4d4e10ec,
            &[],
            18000,
            1
        ),
        DeviceResult::Return(0)
    );
}

#[test]
fn umd_state_tracks_media_activation_callbacks_and_disc_info() {
    let (mut devices, mut cpu, mut memory) = setup();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceUmdUser",
            0x46ebb729,
            &[],
            0,
            1
        ),
        DeviceResult::Return(0)
    );
    devices.set_disc_present(true);
    assert_eq!(devices.drive_status(), 0x12);
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceUmdUser",
        0xaee7404d,
        &[42],
        0,
        1,
    );
    assert_eq!(devices.take_callback_notifications(), [(42, 0x12)]);
    memory.load(OUTPUT, b"disc0:\0").unwrap();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceUmdUser",
            0xc6183d47,
            &[1, OUTPUT],
            0,
            1
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(devices.drive_status(), 0x32);
    assert_eq!(devices.take_callback_notifications(), [(42, 0x32)]);
    memory.write_u32(RETURN, 8).unwrap();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceUmdUser",
            0x340b7686,
            &[RETURN],
            0,
            1
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(memory.read_u32(RETURN + 4).unwrap(), 0x10);
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceUmdUser",
        0xe83742ba,
        &[1, OUTPUT],
        0,
        1,
    );
    assert_eq!(devices.drive_status(), 0x12);
    devices.set_disc_present(false);
    assert_eq!(devices.drive_status(), 1);
}

#[test]
fn umd_wait_has_real_timeout_cancel_and_retry_behavior() {
    let (mut devices, mut cpu, mut memory) = setup();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceUmdUser",
            0x56202973,
            &[0x20, 500],
            1000,
            1
        ),
        DeviceResult::WaitUntil(1500)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceUmdUser",
            0x56202973,
            &[0x20, 500],
            1500,
            1
        ),
        DeviceResult::Return(0x8002_01a8)
    );
    assert!(matches!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceUmdUser",
            0x8ef08fce,
            &[0x20],
            2000,
            1
        ),
        DeviceResult::WaitUntil(_)
    ));
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceUmdUser",
        0x6af9b50a,
        &[],
        2000,
        2,
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceUmdUser",
            0x8ef08fce,
            &[0x20],
            3000,
            1
        ),
        DeviceResult::Return(0x8002_01a9)
    );
    devices.set_disc_present(true);
    devices.set_disc_active(true);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceUmdUser",
            0x8ef08fce,
            &[0x20],
            3000,
            1
        ),
        DeviceResult::Return(0)
    );
}

#[test]
fn volatile_memory_lock_does_not_write_outputs_while_waiting() {
    let (mut devices, mut cpu, mut memory) = setup();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceSuspendForUser",
            0xa14f40b2,
            &[0, OUTPUT, OUTPUT + 4],
            0,
            1
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(memory.read_u32(OUTPUT).unwrap(), 0x0840_0000);
    assert_eq!(memory.read_u32(OUTPUT + 4).unwrap(), 0x0040_0000);
    memory.fill(RETURN, 8, 0xaa).unwrap();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceSuspendForUser",
            0xa14f40b2,
            &[0, RETURN, RETURN + 4],
            0,
            2
        ),
        DeviceResult::Return(0x802b_0200)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceSuspendForUser",
            0x3e0271d3,
            &[0, RETURN, RETURN + 4],
            0,
            2
        ),
        DeviceResult::WaitUntil(1000)
    );
    assert_eq!(memory.read(RETURN, 8).unwrap(), [0xaa; 8]);
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "sceSuspendForUser",
        0xa569e425,
        &[0],
        100,
        1,
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "sceSuspendForUser",
            0x3e0271d3,
            &[0, RETURN, RETURN + 4],
            1000,
            2
        ),
        DeviceResult::Return(0)
    );
}

#[test]
fn power_clocks_callbacks_and_activity_are_stateful() {
    let (mut devices, mut cpu, mut memory) = setup();
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "scePower",
            0x737486f2,
            &[333, 333, 166],
            0,
            1
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "scePower",
            0xfdb5bfe9,
            &[],
            0,
            1
        ),
        DeviceResult::Return(333)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "scePower",
            0xbd681969,
            &[],
            0,
            1
        ),
        DeviceResult::Return(166)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "scePower",
            0x737486f2,
            &[222, 333, 111],
            0,
            1
        ),
        DeviceResult::Return(0x8000_01fe)
    );
    assert_eq!(devices.cpu_clock_hz, 333_000_000);
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "scePower",
        0xb1a52c83,
        &[],
        0,
        1,
    );
    assert_eq!(f32::from_bits(cpu.fpu.r[0]), 333.);
    call(
        &mut devices,
        &mut cpu,
        &mut memory,
        "scePower",
        0xefd3c963,
        &[0],
        1000,
        1,
    );
    assert_eq!(devices.last_activity_us, 1000);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "scePower",
            0x04b7766e,
            &[u32::MAX, 42],
            1000,
            1
        ),
        DeviceResult::Return(0)
    );
    assert_eq!(devices.take_callback_notifications(), [(42, 0x1000)]);
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "scePower",
            0x04b7766e,
            &[0, 43],
            1000,
            1
        ),
        DeviceResult::Return(0x8000_0020)
    );
    assert_eq!(
        call(
            &mut devices,
            &mut cpu,
            &mut memory,
            "scePower",
            0xdfa8baf8,
            &[0],
            1000,
            1
        ),
        DeviceResult::Return(0)
    );
}

#[test]
fn unknown_device_functions_remain_unsupported_instead_of_success_stubs() {
    assert!(!Devices::supports(&Import {
        library: "scePower".into(),
        nid: 0xac32c9cc,
        stub: 0
    })); // Suspend needs a real host policy.
    assert!(!Devices::supports(&Import {
        library: "scePower".into(),
        nid: 0xedc13fe5,
        stub: 0
    })); // Unverified idle timer ABI.
    assert!(!Devices::supports(&Import {
        library: "sceCtrl".into(),
        nid: 0x984c27e7,
        stub: 0
    }));
}
