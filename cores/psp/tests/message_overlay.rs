#[path = "../examples/support/dialog_font.rs"]
mod dialog_font;
#[path = "../examples/support/message_overlay.rs"]
mod overlay;
use psp::msgdialog::{MessageButtons, MessageChoice, MessageRequest};
use std::io::Cursor;
fn request(token: u64) -> MessageRequest {
    MessageRequest {
        token,
        text: "A real prompt\nRead this before choosing".into(),
        error_code: None,
        buttons: MessageButtons::YesNo,
        can_cancel: true,
        default_no: false,
        confirm_cross: true,
        confirm_label: String::new(),
        back_label: String::new(),
        silent: true,
    }
}
#[test]
fn a_held_button_never_accepts_a_new_or_replaced_message() {
    let mut ui = overlay::Overlay::default();
    let r = request(1);
    for _ in 0..3 {
        assert_eq!(ui.update(Some(&r), 0x4000), None);
    }
    ui.update(Some(&r), 0);
    assert_eq!(ui.update(Some(&r), 0x4000), Some(MessageChoice::Yes));
    ui.update(Some(&r), 0);
    assert_eq!(ui.update(Some(&r), 0x4000), None);
    let next = request(2);
    assert_eq!(ui.update(Some(&next), 0x4000), None);
}
#[test]
fn circle_confirm_default_no_and_disallowed_cancel_are_honored() {
    let mut ui = overlay::Overlay::default();
    let r = MessageRequest {
        confirm_cross: false,
        default_no: true,
        can_cancel: false,
        ..request(1)
    };
    ui.update(Some(&r), 0);
    assert_eq!(ui.update(Some(&r), 0x4000), None);
    ui.update(Some(&r), 0);
    assert_eq!(ui.update(Some(&r), 0x2000), Some(MessageChoice::No));
}
#[test]
fn left_and_right_select_the_real_yes_no_result_and_back_is_distinct() {
    for (button, choice) in [(0x80, MessageChoice::Yes), (0x20, MessageChoice::No)] {
        let mut ui = overlay::Overlay::default();
        let r = request(1);
        ui.update(Some(&r), 0);
        ui.update(Some(&r), button);
        ui.update(Some(&r), 0);
        assert_eq!(ui.update(Some(&r), 0x4000), Some(choice));
    }
    let mut ui = overlay::Overlay::default();
    let r = request(2);
    ui.update(Some(&r), 0);
    assert_eq!(ui.update(Some(&r), 0x2000), Some(MessageChoice::Back));
}
#[test]
fn okay_and_noninteractive_controls_never_invent_a_yes_no_choice() {
    let mut ui = overlay::Overlay::default();
    let r = MessageRequest {
        buttons: MessageButtons::Ok,
        can_cancel: false,
        ..request(1)
    };
    ui.update(Some(&r), 0);
    assert_eq!(ui.update(Some(&r), 0x4000), Some(MessageChoice::Ok));
    let r = MessageRequest {
        token: 2,
        buttons: MessageButtons::None,
        can_cancel: false,
        ..r
    };
    ui.update(Some(&r), 0);
    for b in [0x4000, 0, 0x2000, 0, 0x20] {
        assert_eq!(ui.update(Some(&r), b), None);
    }
}
#[test]
fn console_requires_an_explicit_valid_choice_and_does_not_guess_on_blank_or_eof() {
    let r = request(1);
    let mut output = Vec::new();
    assert_eq!(
        overlay::console_choice(&r, &mut Cursor::new(b"\nwrong\nno\n"), &mut output).unwrap(),
        MessageChoice::No
    );
    assert!(String::from_utf8(output).unwrap().contains("A real prompt"));
    assert_eq!(
        overlay::console_choice(&r, &mut Cursor::new(b""), &mut Vec::new())
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    let r = MessageRequest {
        buttons: MessageButtons::Ok,
        can_cancel: false,
        ..r
    };
    assert_eq!(
        overlay::console_choice(&r, &mut Cursor::new(b"back\nok\n"), &mut Vec::new()).unwrap(),
        MessageChoice::Ok
    );
}
#[test]
fn host_overlay_renders_text_without_a_guest_lcd_and_marks_submitted_response() {
    let mut ui = overlay::Overlay::default();
    let r = request(1);
    ui.update(Some(&r), 0);
    let original = ui.composite(None).unwrap();
    assert_eq!((original.width, original.height), (480, 272));
    assert!(original.rgba.chunks_exact(4).any(|p| p[..3] != [0, 0, 0]));
    ui.mark_submitted();
    let waiting = ui.composite(None).unwrap();
    assert_ne!(original, waiting);
    assert_eq!(ui.update(Some(&r), 0x4000), None);
}
