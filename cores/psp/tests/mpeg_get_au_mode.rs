mod common;
use common::*;
use psp::mpeg::{MpegCall, MpegError};
const MODE: u32 = 0x9dcfb7ea;
#[test]
fn original_zero_one_modes_are_stateful_and_invalid_values_cannot_change_the_mode() {
    let (mut m, mut mem) = setup(8);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    assert_eq!(
        call(&mut m, &mut mem, MODE, &[HANDLE, stream | 0x40000000, 1]),
        0
    );
    for mode in [2, u32::MAX] {
        let generation = mem.write_generation();
        assert_eq!(
            call(&mut m, &mut mem, MODE, &[HANDLE, stream, mode]),
            0x806101fe
        );
        assert_eq!(mem.write_generation(), generation);
    }
    let generation = mem.write_generation();
    let stats = m.stats();
    assert!(matches!(
        invoke(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0], 1),
        Err(MpegError::Unsupported("AVC skip-copy AU extraction"))
    ));
    assert_eq!(mem.write_generation(), generation);
    assert_eq!(m.stats(), stats);
    assert_eq!(call(&mut m, &mut mem, MODE, &[HANDLE, stream, 0]), 0);
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0x80618001
    );
}
#[test]
fn modes_belong_to_registered_streams_and_do_not_apply_to_another_channel() {
    let (mut m, mut mem) = setup(8);
    let a = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    let b = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 1]);
    call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    assert_eq!(call(&mut m, &mut mem, MODE, &[HANDLE, a, 1]), 0);
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, b, AU, 0]),
        0x80618001
    );
    assert!(invoke(&mut m, &mut mem, 0xfe246728, &[HANDLE, a, AU, 0], 1).is_err());
    for unknown in [0, a + 4, a + 0x40 * 15, 0x09100000] {
        assert_eq!(
            call(&mut m, &mut mem, MODE, &[HANDLE, unknown, 0]),
            0x806101fe
        );
    }
    assert!(invoke(&mut m, &mut mem, 0xfe246728, &[HANDLE, a, AU, 0], 1).is_err());
}
#[test]
fn failed_duplicate_keeps_mode_but_unregister_and_new_registration_start_in_normal_mode() {
    let (mut m, mut mem) = setup(8);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    call(&mut m, &mut mem, MODE, &[HANDLE, stream, 1]);
    assert_eq!(
        call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]),
        0x80618005
    );
    assert!(invoke(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0], 1).is_err());
    assert_eq!(call(&mut m, &mut mem, 0x591a4aa2, &[HANDLE, stream]), 0);
    assert_eq!(
        call(&mut m, &mut mem, MODE, &[HANDLE, stream, 0]),
        0x806101fe
    );
    assert_eq!(call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]), stream);
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0x80618001
    );
}
#[test]
fn audio_skip_copy_is_explicit_and_deleted_context_does_not_accept_mode_updates() {
    let (mut m, mut mem) = setup(8);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 1, 0]);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 0x09100000, AU]);
    assert_eq!(call(&mut m, &mut mem, MODE, &[HANDLE, stream, 1]), 0);
    let generation = mem.write_generation();
    assert!(matches!(
        invoke(&mut m, &mut mem, 0xe1ce83a7, &[HANDLE, stream, AU, 0], 1),
        Err(MpegError::Unsupported("ATRAC skip-copy AU extraction"))
    ));
    assert_eq!(mem.write_generation(), generation);
    assert_eq!(call(&mut m, &mut mem, MODE, &[HANDLE, stream, 0]), 0);
    assert!(matches!(
        invoke(&mut m, &mut mem, 0xe1ce83a7, &[HANDLE, stream, AU, 0], 1),
        Ok(MpegCall::Return { value: 0x80618001 })
    ));
    call(&mut m, &mut mem, 0x606a4649, &[HANDLE]);
    let generation = mem.write_generation();
    assert_eq!(
        call(&mut m, &mut mem, MODE, &[HANDLE, stream, 0]),
        0x80618009
    );
    assert_eq!(mem.write_generation(), generation);
}
