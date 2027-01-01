use psp::{
    Cpu, Import, LoadedSegment, Memory,
    kernel::Kernel,
    msgdialog::{MessageButtons, MessageChoice, MessageError, MessageState, MsgDialog},
};
const PARAM: u32 = 0x08808000;
const ENTRY: u32 = 0x08804000;
const INIT: u32 = 0x2ad8e239;
const STATUS: u32 = 0x9a1c91d7;
const UPDATE: u32 = 0x95fc253b;
const SHUTDOWN: u32 = 0x67af3428;
const ABORT: u32 = 0x4928bd96;
fn memory(size: u32, mode: u32, options: u32) -> Memory {
    let mut m = Memory::new();
    m.fill(PARAM, 740, 0).unwrap();
    for (at, value) in [
        (0, size),
        (8, 1),
        (48, 0x1337),
        (52, mode),
        (56, 0x80010009),
        (572, options),
        (576, 0x11223344),
    ] {
        m.write_u32(PARAM + at, value).unwrap();
    }
    m.load(PARAM + 60, b"Choose a response\nSecond line\0")
        .unwrap();
    m
}
fn import(nid: u32) -> Import {
    Import {
        library: "sceUtility".into(),
        nid,
        stub: ENTRY,
    }
}
fn call(d: &mut MsgDialog, m: &mut Memory, nid: u32, now: u64) -> Result<u32, MessageError> {
    let mut c = Cpu::new(ENTRY);
    c.r[4] = if nid == INIT { PARAM } else { 1 };
    d.invoke(&import(nid), &c, m, now)
}
fn visible(d: &mut MsgDialog, m: &mut Memory) {
    assert_eq!(call(d, m, INIT, 0).unwrap(), 0);
    assert_eq!(call(d, m, STATUS, 0).unwrap(), 1);
    assert_eq!(call(d, m, STATUS, 649999).unwrap(), 1);
    assert_eq!(call(d, m, STATUS, 650000).unwrap(), 2);
}
#[test]
fn initial_and_failed_init_statuses_match_hardware_wrong_type_and_busy_order() {
    let mut d = MsgDialog::new();
    let mut m = memory(0, 1, 0);
    for nid in [STATUS, UPDATE, SHUTDOWN, ABORT] {
        assert_eq!(call(&mut d, &mut m, nid, 0).unwrap(), 0x80110005);
    }
    assert_eq!(call(&mut d, &mut m, INIT, 0).unwrap(), 0x80110004);
    assert_eq!(call(&mut d, &mut m, STATUS, 0).unwrap(), 0x80110005);
    m.write_u32(PARAM, 708).unwrap();
    assert_eq!(call(&mut d, &mut m, INIT, 0).unwrap(), 0);
    m.write_u32(PARAM, 0).unwrap();
    assert_eq!(call(&mut d, &mut m, INIT, 1).unwrap(), 0x80110001);
    assert_eq!(d.state(), MessageState::Initializing);
    assert_eq!(m.read_u32(PARAM + 48).unwrap(), 0x1337);
    for nid in [UPDATE, SHUTDOWN, ABORT] {
        assert_eq!(call(&mut d, &mut m, nid, 0).unwrap(), 0x80110001);
    }
}
#[test]
fn hardware_request_sizes_bounds_and_invalid_modes_never_change_guest_bytes() {
    for size in [0, 1, 571, 573, 579, 581, 707, 709, u32::MAX] {
        let mut d = MsgDialog::new();
        let mut m = memory(size, 1, 0);
        let before = m.read_copy(PARAM, 740).unwrap();
        assert_eq!(call(&mut d, &mut m, INIT, 0).unwrap(), 0x80110004);
        assert_eq!(m.read_copy(PARAM, 740).unwrap(), before);
    }
    for address in [0, PARAM + 1, 0x09fffff0] {
        let mut d = MsgDialog::new();
        let mut m = memory(708, 1, 0);
        if address == 0x09fffff0 {
            m.write_u32(address, 708).unwrap();
        }
        let mut c = Cpu::new(ENTRY);
        c.r[4] = address;
        assert_eq!(d.invoke(&import(INIT), &c, &mut m, 0).unwrap(), 0x80110002);
        assert_eq!(d.state(), MessageState::None);
    }
    let mut d = MsgDialog::new();
    let mut m = memory(708, 9, 0);
    let before = m.read_copy(PARAM, 740).unwrap();
    assert!(matches!(
        call(&mut d, &mut m, INIT, 0),
        Err(MessageError::Unsupported(_))
    ));
    assert_eq!(m.read_copy(PARAM, 740).unwrap(), before);
}
#[test]
fn v1_v2_v3_outputs_and_custom_labels_use_their_actual_fields() {
    for size in [572, 580, 708] {
        let mut d = MsgDialog::new();
        let mut m = memory(size, 1, 0);
        m.load(PARAM + 580, b"Continue\0").unwrap();
        m.load(PARAM + 644, b"Return\0").unwrap();
        visible(&mut d, &mut m);
        assert_eq!(call(&mut d, &mut m, UPDATE, 650000).unwrap(), 0);
        let r = d.pending_request().unwrap().clone();
        assert_eq!(r.text, "Choose a response\nSecond line");
        assert_eq!(r.buttons, MessageButtons::None);
        assert!(r.can_cancel);
        assert_eq!(r.confirm_label, if size == 708 { "Continue" } else { "" });
        assert!(d.respond(r.token, MessageChoice::Ok).is_err());
        d.respond(r.token, MessageChoice::Back).unwrap();
        assert!(d.awaiting_response().is_none());
        assert_eq!(call(&mut d, &mut m, UPDATE, 650000).unwrap(), 0);
        assert_eq!(m.read_u32(PARAM + 48).unwrap(), 0);
        assert_eq!(m.read_u32(PARAM + 28).unwrap(), 0);
        assert_eq!(
            m.read_u32(PARAM + 576).unwrap(),
            match size {
                572 => 0x11223344,
                580 => 0,
                _ => 3,
            }
        );
        assert_eq!(call(&mut d, &mut m, STATUS, 650000).unwrap(), 3);
        assert_eq!(call(&mut d, &mut m, SHUTDOWN, 650000).unwrap(), 0);
        assert_eq!(call(&mut d, &mut m, STATUS, 679999).unwrap(), 4);
        assert_eq!(call(&mut d, &mut m, STATUS, 680000).unwrap(), 0);
        assert_eq!(call(&mut d, &mut m, UPDATE, 680000).unwrap(), 0x80110001);
    }
}
#[test]
fn responses_require_matching_live_token_allowed_controls_and_next_guest_update() {
    for (options, choice, button) in [
        (0x10, MessageChoice::Yes, 1),
        (0x110, MessageChoice::No, 2),
        (0x10, MessageChoice::Back, 3),
        (0xa0, MessageChoice::Ok, 1),
    ] {
        let mut d = MsgDialog::new();
        let mut m = memory(708, 1, options);
        visible(&mut d, &mut m);
        call(&mut d, &mut m, UPDATE, 650000).unwrap();
        let r = d.pending_request().unwrap().clone();
        assert_eq!(r.default_no, options & 0x100 != 0);
        assert_eq!(r.can_cancel, options & 0x80 == 0);
        assert!(d.respond(r.token + 1, choice).is_err());
        assert!(
            d.respond(
                r.token,
                if choice == MessageChoice::Ok {
                    MessageChoice::Yes
                } else {
                    MessageChoice::Ok
                }
            )
            .is_err()
        );
        assert_eq!(m.read_u32(PARAM + 576).unwrap(), 0x11223344);
        d.respond(r.token, choice).unwrap();
        assert_eq!(d.state(), MessageState::Visible);
        assert!(d.respond(r.token, choice).is_err());
        assert_eq!(m.read_u32(PARAM + 576).unwrap(), 0x11223344);
        call(&mut d, &mut m, UPDATE, 650001).unwrap();
        assert_eq!(m.read_u32(PARAM + 576).unwrap(), button);
        assert_eq!(d.state(), MessageState::Finished);
        assert!(d.respond(r.token, choice).is_err());
    }
}
#[test]
fn hardware_abort_is_deferred_idempotent_and_preserves_the_button_field() {
    let mut d = MsgDialog::new();
    let mut m = memory(708, 1, 0x20);
    visible(&mut d, &mut m);
    call(&mut d, &mut m, UPDATE, 650000).unwrap();
    assert_eq!(call(&mut d, &mut m, ABORT, 650000).unwrap(), 0);
    assert_eq!(call(&mut d, &mut m, ABORT, 650000).unwrap(), 0);
    assert!(d.awaiting_response().is_none());
    for _ in 2..8 {
        call(&mut d, &mut m, UPDATE, 650000).unwrap();
        assert_eq!(call(&mut d, &mut m, STATUS, 650000).unwrap(), 2);
    }
    call(&mut d, &mut m, UPDATE, 650000).unwrap();
    assert_eq!(call(&mut d, &mut m, STATUS, 650000).unwrap(), 3);
    assert_eq!(m.read_u32(PARAM + 576).unwrap(), 0x11223344);
    assert_eq!(call(&mut d, &mut m, ABORT, 650000).unwrap(), 0x80110001);
    call(&mut d, &mut m, SHUTDOWN, 650000).unwrap();
    assert_eq!(call(&mut d, &mut m, ABORT, 650000).unwrap(), 0x80110001);
}
#[test]
fn known_bad_options_and_error_codes_finish_with_real_deferred_guest_errors() {
    for (size, mode, options, errorcode, result) in [
        (580, 1, 0x200, 0x80010009, 0x80110501),
        (708, 1, 0x200, 0x80010009, 0x80110501),
        (708, 0, 0x200, 0x80010009, 0x80110501),
        (708, 1, 0x100, 0x80010009, 0x80110501),
        (572, 0, 0, 0, 0x80110502),
        (580, 0, 0, 0, 0x80110502),
        (708, 0, 0x200, 0, 0x80110502),
    ] {
        let mut d = MsgDialog::new();
        let mut m = memory(size, mode, options);
        m.write_u32(PARAM + 56, errorcode).unwrap();
        visible(&mut d, &mut m);
        for _ in 0..7 {
            call(&mut d, &mut m, UPDATE, 650000).unwrap();
            assert_eq!(m.read_u32(PARAM + 48).unwrap(), 0x1337);
            assert!(d.pending_request().is_none());
            assert_eq!(d.state(), MessageState::Visible);
        }
        call(&mut d, &mut m, UPDATE, 650000).unwrap();
        assert_eq!(m.read_u32(PARAM + 48).unwrap(), result);
        assert_eq!(m.read_u32(PARAM + 576).unwrap(), 0x11223344);
        assert_eq!(d.state(), MessageState::Finished);
    }
    for (size, mode) in [(572, 1), (572, 0), (580, 0)] {
        let mut d = MsgDialog::new();
        let mut m = memory(size, mode, 0x200);
        visible(&mut d, &mut m);
        call(&mut d, &mut m, UPDATE, 650000).unwrap();
        assert!(d.pending_request().is_some());
        assert_eq!(m.read_u32(PARAM + 48).unwrap(), 0);
    }
}
#[test]
fn noninteractive_message_continues_until_guest_abort_and_ambiguous_controls_are_explicit() {
    let mut d = MsgDialog::new();
    let mut m = memory(708, 1, 0x80);
    visible(&mut d, &mut m);
    call(&mut d, &mut m, UPDATE, 650000).unwrap();
    let r = d.pending_request().unwrap();
    assert!(!r.interactive());
    assert!(d.awaiting_response().is_none());
    assert!(d.respond(r.token, MessageChoice::Back).is_err());
    call(&mut d, &mut m, ABORT, 650000).unwrap();
    for _ in 1..8 {
        call(&mut d, &mut m, UPDATE, 650000).unwrap();
    }
    assert_eq!(d.state(), MessageState::Finished);
    let mut d = MsgDialog::new();
    let mut m = memory(708, 1, 0x30);
    assert!(matches!(
        call(&mut d, &mut m, INIT, 0),
        Err(MessageError::Unsupported(_))
    ));
    assert_eq!(d.state(), MessageState::None);
}
fn kernel(m: &mut Memory) -> (Kernel, Cpu) {
    let mut c = Cpu::new(ENTRY);
    let k = Kernel::boot(
        &mut c,
        m,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x10000,
            flags: 7,
        }],
        ENTRY + 0x2000,
    )
    .unwrap();
    (k, c)
}
fn kcall(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, arg: u32) -> u32 {
    c.r[4] = arg;
    assert!(Kernel::supports(&import(nid)));
    k.invoke(&import(nid), c, m).unwrap();
    c.r[2]
}
#[test]
fn global_last_kind_matches_hardware_across_failed_busy_and_completed_dialogs() {
    let mut m = memory(0, 1, 0);
    let (mut k, mut c) = kernel(&mut m);
    for n in [STATUS, 0x8874dbe0] {
        assert_eq!(kcall(&mut k, &mut c, &mut m, n, 0), 0x80110005);
    }
    assert_eq!(kcall(&mut k, &mut c, &mut m, INIT, PARAM), 0x80110004);
    m.fill(PARAM, 1536, 0).unwrap();
    m.write_u32(PARAM, 1480).unwrap();
    m.load(PARAM + 60, b"TEST99901\0").unwrap();
    assert_eq!(kcall(&mut k, &mut c, &mut m, 0x50c4cd57, PARAM), 0);
    assert_eq!(kcall(&mut k, &mut c, &mut m, INIT, 0), 0x80110001);
    assert_eq!(kcall(&mut k, &mut c, &mut m, STATUS, 0), 0x80110005);
    k.advance_cycles(44400000);
    kcall(&mut k, &mut c, &mut m, 0xd4b95ffb, 1);
    assert_eq!(kcall(&mut k, &mut c, &mut m, INIT, 0), 0x80110001);
    assert_eq!(kcall(&mut k, &mut c, &mut m, 0x9790b33c, 0), 0);
    assert_eq!(kcall(&mut k, &mut c, &mut m, INIT, 0), 0x80110001);
    k.advance_cycles(444000);
    assert_eq!(kcall(&mut k, &mut c, &mut m, 0x8874dbe0, 0), 0);
    let fresh = memory(708, 1, 0x20);
    m.load(PARAM, &fresh.read_copy(PARAM, 740).unwrap())
        .unwrap();
    assert_eq!(kcall(&mut k, &mut c, &mut m, INIT, PARAM), 0);
    assert_eq!(kcall(&mut k, &mut c, &mut m, 0x8874dbe0, 0), 0x80110005);
    k.advance_cycles(144300000);
    kcall(&mut k, &mut c, &mut m, UPDATE, 1);
    let token = k.msgdialog.pending_request().unwrap().token;
    k.msgdialog.respond(token, MessageChoice::Ok).unwrap();
    kcall(&mut k, &mut c, &mut m, UPDATE, 1);
    kcall(&mut k, &mut c, &mut m, SHUTDOWN, 0);
    k.advance_cycles(6660000);
    assert_eq!(kcall(&mut k, &mut c, &mut m, STATUS, 0), 0);
    m.write_u32(PARAM, 0).unwrap();
    assert_eq!(kcall(&mut k, &mut c, &mut m, 0x50c4cd57, PARAM), 0x80110004);
    assert_eq!(kcall(&mut k, &mut c, &mut m, STATUS, 0), 0);
    assert_eq!(kcall(&mut k, &mut c, &mut m, 0x8874dbe0, 0), 0x80110005);
}

#[test]
fn unknown_option_bits_remain_explicit_without_changing_guest_memory_or_state() {
    let mut m = memory(708, 1, 0x40);
    let before = m.read_copy(PARAM, 708).unwrap();
    let mut dialog = MsgDialog::new();
    assert!(matches!(
        call(&mut dialog, &mut m, INIT, 0),
        Err(MessageError::Unsupported("unknown option bits"))
    ));
    assert_eq!(m.read_copy(PARAM, 708).unwrap(), before);
    assert_eq!(dialog.state(), MessageState::None);
    assert!(dialog.pending_request().is_none());
}
