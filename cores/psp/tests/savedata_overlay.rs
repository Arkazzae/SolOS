#[path = "../examples/support/dialog_font.rs"]
mod dialog_font;
#[path = "../examples/support/savedata_overlay.rs"]
mod overlay;
use psp::savedata::{SavedataChoice, SavedataRequest, SavedataSlot};
use std::io::Cursor;

fn request(token: u64, mode: u32) -> SavedataRequest {
    SavedataRequest {
        token,
        mode,
        game_name: "TEST99901".into(),
        title: "Example game".into(),
        confirm_cross: true,
        slots: vec![
            SavedataSlot {
                name: "NEW".into(),
                exists: false,
            },
            SavedataSlot {
                name: "OLD".into(),
                exists: true,
            },
        ],
    }
}
const X: u32 = 0x4000;
const O: u32 = 0x2000;
const DOWN: u32 = 0x40;

#[test]
fn circle_accept_preference_and_console_submission_are_respected() {
    let r = SavedataRequest {
        confirm_cross: false,
        ..request(1, 3)
    };
    let mut ui = overlay::Overlay::default();
    ui.update(Some(&r), 0);
    assert_eq!(
        ui.update(Some(&r), O),
        Some(SavedataChoice::Select {
            slot: "NEW".into(),
            overwrite_confirmed: false
        })
    );
    let r = request(2, 3);
    ui.update(Some(&r), 0);
    ui.mark_submitted();
    assert_eq!(ui.update(Some(&r), X), None);
}

#[test]
fn held_accept_never_selects_a_new_or_replaced_dialog() {
    let mut ui = overlay::Overlay::default();
    let first = request(1, 3);
    for _ in 0..5 {
        assert_eq!(ui.update(Some(&first), X), None);
    }
    assert_eq!(ui.update(Some(&first), 0), None);
    assert_eq!(
        ui.update(Some(&first), X),
        Some(SavedataChoice::Select {
            slot: "NEW".into(),
            overwrite_confirmed: false
        })
    );
    // Waiting for the guest's next Update cannot submit twice.
    ui.update(Some(&first), 0);
    assert_eq!(ui.update(Some(&first), X), None);
    let second = request(2, 3);
    assert_eq!(ui.update(Some(&second), X), None);
    ui.update(Some(&second), 0);
    assert_eq!(ui.update(Some(&second), O), Some(SavedataChoice::Cancel));
}

#[test]
fn replacing_a_save_requires_a_second_distinct_confirmation() {
    let r = request(1, 5);
    let mut ui = overlay::Overlay::default();
    ui.update(Some(&r), 0);
    ui.update(Some(&r), DOWN);
    ui.update(Some(&r), 0);
    assert_eq!(ui.update(Some(&r), X), None);
    assert_eq!(ui.update(Some(&r), X), None);
    ui.update(Some(&r), 0);
    // Back leaves the overwrite prompt without cancelling the whole dialog.
    assert_eq!(ui.update(Some(&r), O), None);
    ui.update(Some(&r), 0);
    assert_eq!(ui.update(Some(&r), X), None);
    ui.update(Some(&r), 0);
    assert_eq!(
        ui.update(Some(&r), X),
        Some(SavedataChoice::Select {
            slot: "OLD".into(),
            overwrite_confirmed: true
        })
    );
}

#[test]
fn loading_skips_empty_slots_and_empty_lists_can_cancel() {
    let r = request(1, 4);
    let mut ui = overlay::Overlay::default();
    ui.update(Some(&r), 0);
    ui.update(Some(&r), DOWN);
    ui.update(Some(&r), 0);
    assert_eq!(
        ui.update(Some(&r), X),
        Some(SavedataChoice::Select {
            slot: "OLD".into(),
            overwrite_confirmed: false
        })
    );
    let empty = SavedataRequest {
        slots: vec![],
        ..request(2, 3)
    };
    ui.update(Some(&empty), 0);
    ui.update(Some(&empty), DOWN);
    assert_eq!(ui.update(Some(&empty), X), None);
    ui.update(Some(&empty), 0);
    assert_eq!(ui.update(Some(&empty), O), Some(SavedataChoice::Cancel));
}

#[test]
fn console_never_confirms_an_overwrite_on_invalid_input_or_eof() {
    let r = request(1, 3);
    for input in ["2\n", "2\ny\n", "2\nno\n", "\n"] {
        assert_eq!(
            overlay::console_choice(&r, &mut Cursor::new(input), &mut Vec::new()).unwrap(),
            SavedataChoice::Cancel
        );
    }
    assert_eq!(
        overlay::console_choice(&r, &mut Cursor::new("99\n2\nyes\n"), &mut Vec::new()).unwrap(),
        SavedataChoice::Select {
            slot: "OLD".into(),
            overwrite_confirmed: true
        }
    );
    assert!(
        overlay::console_choice(&r, &mut Cursor::new("1".repeat(1025)), &mut Vec::new()).is_err()
    );
}

#[test]
fn console_load_refuses_empty_slots_and_escapes_control_sequences() {
    let mut r = request(1, 4);
    r.title = "Title\x1b[2J".into();
    let mut output = Vec::new();
    assert_eq!(
        overlay::console_choice(&r, &mut Cursor::new("1\n2\n"), &mut output).unwrap(),
        SavedataChoice::Select {
            slot: "OLD".into(),
            overwrite_confirmed: false
        }
    );
    assert!(!output.contains(&0x1b));
}

#[test]
fn dialog_has_a_host_frame_without_a_game_buffer_and_leaves_source_untouched() {
    let mut ui = overlay::Overlay::default();
    assert!(ui.composite(None).is_none());
    ui.update(Some(&request(1, 3)), 0);
    let frame = ui.composite(None).unwrap();
    assert_eq!(
        (frame.width, frame.height, frame.rgba.len()),
        (480, 272, 480 * 272 * 4)
    );
    assert!(frame.rgba.chunks_exact(4).all(|p| p[3] == 255));
    assert!(
        frame
            .rgba
            .chunks_exact(4)
            .any(|p| p[..3] == [238, 242, 241])
    );
    ui.update(None, 0);
    assert_eq!(ui.composite(Some(frame.clone())), Some(frame));
}
