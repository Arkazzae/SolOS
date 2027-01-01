use xbox::memory::{Memory, MemoryError};
use xbox::settings::{
    self, Query, REG_DWORD, STATUS_BUFFER_TOO_SMALL, STATUS_SUCCESS, SettingsError,
    SettingsProfile, XC_MISC, XC_MISC_FLAG_DISABLE_DST,
};

const TYPE: u32 = 0x1010;
const LENGTH: u32 = 0x1014;
const VALUE: u32 = 0x1100;

fn setup() -> (Memory, Query) {
    let mut memory = Memory::new();
    memory.map_virtual_zeroed(0x1000, 8192).unwrap();
    memory.write_bytes(0x1000, &[0xa5; 8192]).unwrap();
    let request = Query {
        index: XC_MISC,
        type_address: TYPE,
        value_address: VALUE,
        value_length: 12,
        result_length_address: LENGTH,
    };
    (memory, request)
}

#[test]
fn configured_misc_dword_has_correct_type_required_size_and_zero_padded_buffer() {
    let (mut memory, request) = setup();
    let profile = SettingsProfile {
        misc_flags: XC_MISC_FLAG_DISABLE_DST,
        ..SettingsProfile::emulated_retail()
    };
    assert_eq!(
        settings::query(&mut memory, &profile, request).unwrap(),
        STATUS_SUCCESS
    );
    assert_eq!(memory.read32(TYPE).unwrap(), REG_DWORD);
    assert_eq!(memory.read32(LENGTH).unwrap(), 4);
    assert_eq!(memory.read32(VALUE).unwrap(), XC_MISC_FLAG_DISABLE_DST);
    let mut tail = [0xff; 8];
    memory.read_bytes(VALUE + 4, &mut tail).unwrap();
    assert_eq!(tail, [0; 8]);
    assert_eq!(memory.read8(VALUE - 1).unwrap(), 0xa5);
    assert_eq!(memory.read8(VALUE + 12).unwrap(), 0xa5);
    assert_ne!(memory.physical_address(VALUE).unwrap(), VALUE);
    assert_eq!(SettingsProfile::emulated_retail().misc_flags, 0);
}

#[test]
fn short_buffer_reports_four_bytes_without_dereferencing_type_or_value() {
    let (mut memory, mut request) = setup();
    request.type_address = 0;
    request.value_address = 0xdead_0000;
    for length in 0..4 {
        request.value_length = length;
        memory.write32(LENGTH, 0xa5a5_a5a5).unwrap();
        assert_eq!(
            settings::query(&mut memory, &SettingsProfile::emulated_retail(), request).unwrap(),
            STATUS_BUFFER_TOO_SMALL
        );
        assert_eq!(memory.read32(LENGTH).unwrap(), 4);
        assert_eq!(memory.read32(TYPE).unwrap(), 0xa5a5_a5a5);
        assert_eq!(memory.read32(VALUE).unwrap(), 0xa5a5_a5a5);
    }
    request.result_length_address = 0;
    assert_eq!(
        settings::query(&mut memory, &SettingsProfile::emulated_retail(), request).unwrap(),
        STATUS_BUFFER_TOO_SMALL
    );
}

#[test]
fn result_length_is_optional_on_success_and_profile_is_not_a_per_title_constant() {
    let (mut memory, mut request) = setup();
    request.result_length_address = 0;
    request.value_length = 4;
    let mut profile = SettingsProfile::emulated_retail();
    settings::query(&mut memory, &profile, request).unwrap();
    assert_eq!(memory.read32(VALUE).unwrap(), 0);
    profile.misc_flags = XC_MISC_FLAG_DISABLE_DST;
    settings::query(&mut memory, &profile, request).unwrap();
    assert_eq!(memory.read32(VALUE).unwrap(), XC_MISC_FLAG_DISABLE_DST);
    assert_eq!(memory.read32(LENGTH).unwrap(), 0xa5a5_a5a5);
    assert_eq!(memory.read8(VALUE + 4).unwrap(), 0xa5);
}

#[test]
fn unsupported_indices_including_keys_and_raw_eeprom_never_publish_fabricated_data() {
    let (mut memory, mut request) = setup();
    // Timezone names and dates, the online key and unknown indices.
    for index in [1, 2, 0x102, 0xfffe, 0xffff, 0xdead] {
        request.index = index;
        assert_eq!(
            settings::query(&mut memory, &SettingsProfile::emulated_retail(), request),
            Err(SettingsError::UnsupportedIndex(index))
        );
        assert_eq!(memory.read32(TYPE).unwrap(), 0xa5a5_a5a5);
        assert_eq!(memory.read32(LENGTH).unwrap(), 0xa5a5_a5a5);
        assert_eq!(memory.read32(VALUE).unwrap(), 0xa5a5_a5a5);
    }
}

#[test]
fn invalid_outputs_and_overflows_are_preflighted_before_any_setting_is_published() {
    let (mut memory, request) = setup();
    for invalid in [
        Query {
            type_address: 0,
            ..request
        },
        Query {
            result_length_address: 0xdead_0000,
            ..request
        },
        Query {
            value_address: 0x2ff8,
            value_length: 16,
            ..request
        },
        Query {
            value_address: 0xffff_fffc,
            value_length: 8,
            ..request
        },
        Query {
            value_length: u32::MAX,
            ..request
        },
    ] {
        assert!(
            settings::query(&mut memory, &SettingsProfile::emulated_retail(), invalid).is_err()
        );
        assert_eq!(memory.read32(TYPE).unwrap(), 0xa5a5_a5a5);
        assert_eq!(memory.read32(LENGTH).unwrap(), 0xa5a5_a5a5);
        assert_eq!(memory.read32(VALUE).unwrap(), 0xa5a5_a5a5);
    }
    let mut partial = [0; 8];
    memory.read_bytes(0x2ff8, &mut partial).unwrap();
    assert_eq!(partial, [0xa5; 8]);
    let request = Query {
        result_length_address: 0x2fff,
        value_length: 0,
        ..request
    };
    assert!(matches!(
        settings::query(&mut memory, &SettingsProfile::emulated_retail(), request),
        Err(SettingsError::Memory(MemoryError::Unmapped { .. }))
    ));
}

#[test]
fn a_missing_middle_page_cannot_cause_a_partial_clear() {
    let mut memory = Memory::new();
    memory.map_zeroed(0x1000, 4096).unwrap();
    memory.map_zeroed(0x3000, 4096).unwrap();
    memory.write_bytes(0x1000, &[0xa5; 4096]).unwrap();
    let request = Query {
        index: XC_MISC,
        type_address: TYPE,
        value_address: VALUE,
        value_length: 0x2000,
        result_length_address: LENGTH,
    };
    assert!(settings::query(&mut memory, &SettingsProfile::emulated_retail(), request).is_err());
    assert_eq!(memory.read32(TYPE).unwrap(), 0xa5a5_a5a5);
    assert_eq!(memory.read32(LENGTH).unwrap(), 0xa5a5_a5a5);
    assert_eq!(memory.read32(VALUE).unwrap(), 0xa5a5_a5a5);
}

#[test]
fn readonly_value_buffer_does_not_partially_publish_type_or_required_size() {
    let (mut memory, mut request) = setup();
    request.value_address = 0x2100;
    memory
        .protect_user_pages(0x2000, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    assert!(settings::query(&mut memory, &SettingsProfile::emulated_retail(), request).is_err());
    assert_eq!(memory.read32(TYPE).unwrap(), 0xa5a5_a5a5);
    assert_eq!(memory.read32(LENGTH).unwrap(), 0xa5a5_a5a5);
    assert_eq!(memory.read32(0x2100).unwrap(), 0xa5a5_a5a5);
}

#[test]
fn user_and_factory_dwords_describe_a_pal_console_at_60_hz() {
    let (mut memory, mut request) = setup();
    let profile = SettingsProfile::emulated_retail();
    for (index, value) in [
        (settings::XC_LANGUAGE, settings::LANGUAGE_ENGLISH),
        (settings::XC_VIDEO, settings::VIDEO_60HZ),
        (settings::XC_AUDIO, 0),
        (settings::XC_P_CONTROL_GAMES, 0),
        (settings::XC_P_CONTROL_PASSWORD, 0),
        (settings::XC_P_CONTROL_MOVIES, 0),
        (settings::XC_DVD_REGION, 2),
        (settings::XC_FACTORY_GAME_REGION, settings::GAME_REGION_PAL),
        (settings::XC_FACTORY_AV_REGION, 0x0080_0300),
    ] {
        request.index = index;
        assert_eq!(
            settings::query(&mut memory, &profile, request),
            Ok(STATUS_SUCCESS)
        );
        assert_eq!(memory.read32(TYPE).unwrap(), REG_DWORD);
        assert_eq!(memory.read32(VALUE).unwrap(), value, "index {index:#x}");
    }
    let widescreen = SettingsProfile {
        video_flags: settings::VIDEO_60HZ | settings::VIDEO_WIDESCREEN | settings::VIDEO_720P,
        ..profile
    };
    request.index = settings::XC_VIDEO;
    settings::query(&mut memory, &widescreen, request).unwrap();
    assert_eq!(memory.read32(VALUE).unwrap(), 0x0043_0000);
}
