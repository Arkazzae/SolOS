use psp::kernel::Kernel;
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const LOAD: u32 = 0x2a2b_3de0;
const UNLOAD: u32 = 0xe49b_fe92;
const LOAD_AV: u32 = 0xc629_af26;
const UNLOAD_AV: u32 = 0xf7d8_d092;

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory.write_u32(ENTRY, 0xfeed_beef).unwrap();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x1000,
            flags: 7,
        }],
        ENTRY + 0x100,
    )
    .unwrap();
    (kernel, cpu, memory)
}

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, id: u32) -> u32 {
    c.r[4..10].fill(0);
    c.r[4] = id;
    let import = Import {
        library: "sceUtility".into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import));
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

#[test]
fn av_and_generic_calls_share_actual_state_and_preserve_guest_resources() {
    let (mut k, mut c, mut m) = setup();
    let gp = c.r[28];
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD_AV, 0), 0);
    assert_eq!(k.utility_modules.loaded().collect::<Vec<_>>(), [0x300]);
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD, 0x300), 0x8011_1102);
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD_AV, 0), 0x8011_0f02);
    assert_eq!(call(&mut k, &mut c, &mut m, UNLOAD, 0x300), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, UNLOAD_AV, 0), 0x8011_0f03);
    assert_eq!(k.utility_modules.loaded().count(), 0);
    assert_eq!(k.threads().count(), 1);
    assert!(k.modules.is_none());
    assert_eq!(m.read_u32(ENTRY).unwrap(), 0xfeed_beef);
    assert_eq!(c.r[28], gp);
}

#[test]
fn av_dependencies_are_checked_before_registering_exports() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD_AV, 2), 0x8002_013c);
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD, 0x303), 0x8002_013c);
    assert_eq!(k.utility_modules.loaded().count(), 0);
    assert!(!k.utility_modules.library_loaded("sceATRAC3plus_Library"));
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD_AV, 0), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD, 0x302), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD_AV, 3), 0);
    assert!(k.utility_modules.library_loaded("sceATRAC3plus_Library"));
    assert!(k.utility_modules.library_loaded("sceAtrac3plus"));
    assert!(k.utility_modules.library_loaded("sceMpeg"));
    // Firmware checks prerequisites on load, rather than adding unload locks.
    assert_eq!(call(&mut k, &mut c, &mut m, UNLOAD_AV, 0), 0);
    assert!(k.utility_modules.is_loaded(0x302));
    assert!(!k.utility_modules.library_loaded("sceAudiocodec"));
}

#[test]
fn independent_providers_can_be_loaded_unloaded_and_loaded_again() {
    let (mut k, mut c, mut m) = setup();
    for id in [1, 4, 5, 6, 7] {
        assert_eq!(call(&mut k, &mut c, &mut m, LOAD_AV, id), 0);
    }
    assert_eq!(k.utility_modules.loaded().count(), 5);
    assert!(k.utility_modules.library_loaded("sceSasCore"));
    assert!(k.utility_modules.library_loaded("sceMp3"));
    assert!(!k.utility_modules.library_loaded("unknown"));
    assert_eq!(call(&mut k, &mut c, &mut m, UNLOAD, 0x304), 0);
    assert!(!k.utility_modules.library_loaded("sceMp3"));
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD, 0x304), 0);
    assert_eq!(k.utility_modules.loaded().count(), 5);
}

#[test]
fn http_ssl_and_invalid_ids_do_not_bypass_registration_checks() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD, 0x105), 0x8002_013c);
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD, 0x106), 0x8002_013c);
    for id in [0x102, 0x103, 0x104] {
        assert_eq!(call(&mut k, &mut c, &mut m, LOAD, id), 0);
    }
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD, 0x105), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD, 0x106), 0);
    let before = k.utility_modules.loaded().collect::<Vec<_>>();
    for id in [0, 0xff, 0x308, 0xffff_ffff] {
        assert_eq!(call(&mut k, &mut c, &mut m, LOAD, id), 0x8011_1101);
        assert_eq!(call(&mut k, &mut c, &mut m, UNLOAD, id), 0x8011_1101);
    }
    for id in [8, 0x300, 0xffff_ffff] {
        assert_eq!(call(&mut k, &mut c, &mut m, LOAD_AV, id), 0x8011_0f01);
    }
    assert_eq!(k.utility_modules.loaded().collect::<Vec<_>>(), before);
}

#[test]
fn loading_a_provider_does_not_install_fake_audio_or_legacy_usb_module_services() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD_AV, 0), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, LOAD_AV, 2), 0);
    for (library, nid) in [
        ("sceATRAC3plus_Library", u32::MAX),
        ("sceAudiocodec", u32::MAX),
        // The legacy net module calls load providers (utility_modules.rs); the USB ones do not.
        ("sceUtility", 0x0d5b_c6d2),
        ("sceUtility", 0xf649_10f0),
    ] {
        assert!(!Kernel::supports(&Import {
            library: library.into(),
            nid,
            stub: ENTRY
        }));
    }
    assert!(k.modules.is_none());
}
