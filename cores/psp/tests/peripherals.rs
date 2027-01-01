use psp::devices::{DeviceResult, Devices, PeripheralState};
use psp::{Cpu, Import, Memory, Psp, StopReason};
#[path = "common/module_image.rs"]
mod module_image;
const ENTRY: u32 = 0x08804000;
const GETTERS: [(&str, u32); 5] = [
    ("sceWlanDrv", 0xd7763699),
    ("sceWlanDrv", 0x93440b11),
    ("sceHprm", 0x7e69eda4),
    ("sceHprm", 0x208db1bd),
    ("sceHprm", 0x219c58f1),
];

fn import(library: &str, nid: u32) -> Import {
    Import {
        library: library.into(),
        nid,
        stub: ENTRY,
    }
}
fn read(device: &mut Devices, library: &str, nid: u32) -> u32 {
    let mut c = Cpu::new(ENTRY);
    let mut m = Memory::new();
    let call = import(library, nid);
    assert!(Devices::supports(&call));
    let DeviceResult::Return(v) = device.invoke(&call, &mut c, &mut m, 0, 1).unwrap() else {
        panic!("a hardware getter cannot block")
    };
    v
}
fn values(d: &mut Devices) -> Vec<u32> {
    GETTERS.into_iter().map(|(l, n)| read(d, l, n)).collect()
}

#[test]
fn physical_inputs_boot_disconnected_and_new_consoles_do_not_share_host_state() {
    let mut first = Devices::new();
    let mut second = Devices::new();
    assert_eq!(values(&mut first), [0; 5]);
    first.set_peripheral_state(PeripheralState {
        wlan_switch_on: true,
        headphone_present: true,
        ..Default::default()
    });
    assert_eq!(values(&mut first), [1, 0, 1, 0, 0]);
    assert_eq!(values(&mut second), [0; 5]);
    assert_eq!(second.peripheral_state(), PeripheralState::default());
}

#[test]
fn host_transitions_keep_switch_power_and_accessory_presence_distinct() {
    let mut d = Devices::new();
    let switch = PeripheralState {
        wlan_switch_on: true,
        ..Default::default()
    };
    d.set_peripheral_state(switch);
    assert_eq!(values(&mut d), [1, 0, 0, 0, 0]);
    d.set_peripheral_state(PeripheralState {
        wlan_power_on: true,
        remote_present: true,
        headphone_present: true,
        ..switch
    });
    assert_eq!(values(&mut d), [1, 1, 1, 1, 0]);
    let state = d.peripheral_state();
    d.set_peripheral_state(PeripheralState {
        microphone_present: true,
        remote_present: false,
        ..state
    });
    assert_eq!(values(&mut d), [1, 1, 1, 0, 1]);
    d.set_peripheral_state(PeripheralState::default());
    assert_eq!(values(&mut d), [0; 5]);
    assert!(d.take_callback_notifications().is_empty());
}

#[test]
fn void_getters_ignore_argument_registers_and_do_not_write_memory_or_cpu() {
    let mut d = Devices::new();
    let mut c = Cpu::new(ENTRY);
    let mut m = Memory::new();
    m.fill(ENTRY, 128, 0xa5).unwrap();
    c.r[2..12].fill(u32::MAX);
    let before = c.r;
    for (library, nid) in GETTERS {
        assert_eq!(
            d.invoke(&import(library, nid), &mut c, &mut m, 0, 1)
                .unwrap(),
            DeviceResult::Return(0)
        );
        assert_eq!(c.r, before);
        assert_eq!(m.read_copy(ENTRY, 128).unwrap(), [0xa5; 128]);
    }
}

#[test]
fn unsupported_network_and_hprm_operations_are_not_advertised_as_successful() {
    // Remote callbacks and keys are supported (remote_callbacks_are_taken_and_no_key_is_held).
    for (library, nid) in [
        ("sceNet", 0xd7763699),
        ("sceWlanDrv_driver", 0xd7763699),
        ("sceHprm_driver", 0x7e69eda4),
        ("sceHprm", 0xfd7de6cd),
        ("sceHprm", 0x40d2f9f0),
    ] {
        let i = import(library, nid);
        assert!(!Devices::supports(&i), "{i:?}");
        assert!(!psp::kernel::Kernel::supports(&i), "{i:?}");
    }
    for (library, nid) in GETTERS {
        assert!(psp::kernel::Kernel::supports(&import(library, nid)));
    }
}

fn machine(library: &str, nid: u32, hle: bool) -> Psp {
    use module_image::{image, word};
    let mut bytes = image(ENTRY, false, "hardware_getter", None, 0xd632acdb);
    word(&mut bytes, 0x16c, ENTRY + 0x100);
    word(&mut bytes, 0x170, ENTRY + 0x114);
    word(&mut bytes, 0x200, ENTRY + 0x140);
    bytes[0x208] = 5;
    bytes[0x20a] = 1;
    word(&mut bytes, 0x20c, ENTRY + 0x160);
    word(&mut bytes, 0x210, ENTRY + 0x180);
    bytes[0x240..0x240 + library.len()].copy_from_slice(library.as_bytes());
    word(&mut bytes, 0x260, nid);
    let mut p = if hle {
        Psp::boot_elf(&bytes)
    } else {
        Psp::with_elf(&bytes)
    }
    .unwrap();
    let code = [
        0x0c000000 | ((ENTRY + 0x180) >> 2 & 0x03ffffff),
        0,
        0x0000000d,
    ];
    p.memory_mut()
        .load(
            ENTRY + 0x2000,
            &code
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
    p
}

#[test]
fn guest_hle_observes_host_updates_through_each_real_import_nid() {
    for (library, nid) in GETTERS {
        let mut p = machine(library, nid, true);
        assert_eq!(p.peripheral_state(), Some(PeripheralState::default()));
        for (state, expected) in [
            (PeripheralState::default(), 0),
            (
                PeripheralState {
                    wlan_switch_on: true,
                    wlan_power_on: true,
                    headphone_present: true,
                    remote_present: true,
                    microphone_present: true,
                },
                1,
            ),
            (PeripheralState::default(), 0),
        ] {
            p.set_peripheral_state(state).unwrap();
            p.cpu_mut().r[2] = 0xdeadbeef;
            p.cpu_mut().jump(ENTRY + 0x2000);
            assert_eq!(p.run(32).unwrap().reason, StopReason::Break { code: 0 });
            assert_eq!(p.cpu().r[2], expected);
            assert_eq!(p.peripheral_state(), Some(state));
            assert_eq!(p.kernel().unwrap().calls().back().unwrap().nid, nid);
        }
    }
}

#[test]
fn the_host_api_rejects_a_raw_cpu_without_a_user_kernel() {
    let mut p = machine("sceWlanDrv", 0xd7763699, false);
    assert!(
        p.set_peripheral_state(PeripheralState {
            wlan_switch_on: true,
            ..Default::default()
        })
        .is_err()
    );
    assert_eq!(p.peripheral_state(), None);
}

#[test]
fn remote_callbacks_are_taken_and_no_key_is_held() {
    let mut d = Devices::new();
    let mut c = Cpu::new(ENTRY);
    let mut m = Memory::new();
    for (nid, argument) in [(0xc715_4136, 0x123), (0x444e_d0b7, 0x123), (0x1910_b327, ENTRY + 0x400)] {
        let call = import("sceHprm", nid);
        assert!(Devices::supports(&call) && psp::kernel::Kernel::supports(&call), "{nid:#x}");
        m.write_u32(ENTRY + 0x400, 0xffff_ffff).unwrap();
        c.r[4] = argument;
        let DeviceResult::Return(value) = d.invoke(&call, &mut c, &mut m, 0, 1).unwrap() else {
            panic!("remote calls do not block")
        };
        assert_eq!(value, 0, "{nid:#x}");
    }
    assert_eq!(m.read_u32(ENTRY + 0x400).unwrap(), 0, "PeekCurrentKey: no key held");
}
