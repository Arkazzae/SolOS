use xbox::status::{ERROR_MR_MID_NOT_FOUND, ntstatus_to_dos_error};

#[test]
fn statuses_emitted_by_settings_and_thread_services_have_real_dos_mappings() {
    for (status, dos) in [
        (0, 0),
        (0xc000_0008, 6),
        (0xc000_000d, 87),
        (0xc000_0017, 8),
        (0xc000_0018, 487),
        (0xc000_0023, 122),
        (0xc000_0045, 87),
        (0xc000_009a, 1450),
    ] {
        assert_eq!(ntstatus_to_dos_error(status), dos);
    }
    assert_ne!(ntstatus_to_dos_error(0xc000_009a), 8); // NO_SYSTEM_RESOURCES, not NOT_ENOUGH_MEMORY.
}

#[test]
fn unknown_status_is_not_invented_success_even_if_its_severity_is_non_error() {
    for status in [
        0x0000_ffff,
        0x4000_ffff,
        0x8000_ffff,
        0xc0ff_ffff,
        0xd0ff_ffff,
    ] {
        assert_eq!(ntstatus_to_dos_error(status), ERROR_MR_MID_NOT_FOUND);
    }
}

#[test]
fn customer_namespace_and_documented_wrapper_encodings_keep_their_values() {
    assert_eq!(ntstatus_to_dos_error(0xe012_3456), 0xe012_3456);
    assert_eq!(ntstatus_to_dos_error(0x2000_1234), 0x2000_1234);
    assert_eq!(ntstatus_to_dos_error(0xd000_0008), 6);
    assert_eq!(ntstatus_to_dos_error(0xd000_0023), 122);
    assert_eq!(ntstatus_to_dos_error(0xc001_0057), 87);
    assert_eq!(ntstatus_to_dos_error(0x8007_007a), 122);
}

#[test]
fn filesystem_and_volume_query_statuses_have_verified_system_error_mappings() {
    for (status, dos) in [
        (0xc000_0003, 87),
        (0xc000_0004, 24),
        (0xc000_0011, 38),
        (0xc000_0022, 5),
        (0xc000_0024, 6),
        (0xc000_0033, 123),
        (0xc000_0034, 2),
        (0xc000_0035, 183),
        (0xc000_003a, 3),
        (0xc000_003b, 161),
        (0xc000_0043, 32),
        (0xc000_007f, 112),
        (0xc000_00ba, 5),
        (0xc000_00bb, 50),
        (0xc000_0103, 267),
    ] {
        assert_eq!(ntstatus_to_dos_error(status), dos);
    }
}
