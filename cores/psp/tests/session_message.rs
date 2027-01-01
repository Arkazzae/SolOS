#[path = "common/module_image.rs"]
mod module_image;
#[path = "../examples/support/session.rs"]
#[allow(dead_code)]
mod session;
use module_image::{half, image, word};
use psp::{
    HostRequestKind, Psp, StopReason,
    msgdialog::{MessageChoice, MessageState},
};
const ENTRY: u32 = 0x08804000;
const STUB: u32 = ENTRY + 0x180;
const CODE: u32 = ENTRY + 0x2000;
const PARAM: u32 = ENTRY + 0x4000;
fn li(code: &mut Vec<u32>, r: u32, v: u32) {
    code.push(0x3c000000 | r << 16 | v >> 16);
    code.push(0x34000000 | r << 21 | r << 16 | v & 0xffff);
}
fn call(code: &mut Vec<u32>, index: u32, arg: u32) {
    li(code, 4, arg);
    code.extend([0x0c000000 | ((STUB + index * 8) >> 2 & 0x03ffffff), 0]);
}
fn machine(options: u32, cross: bool, looping: bool) -> Psp {
    let mut elf = image(ENTRY, false, "message", None, 0xd632acdb);
    word(&mut elf, 0x16c, ENTRY + 0x100);
    word(&mut elf, 0x170, ENTRY + 0x128);
    for (at, name, count, nids, stub) in [
        (0x200, ENTRY + 0x130, 5, ENTRY + 0x158, STUB),
        (0x214, ENTRY + 0x140, 1, ENTRY + 0x16c, STUB + 40),
    ] {
        word(&mut elf, at, name);
        elf[at + 8] = 5;
        half(&mut elf, at + 10, count);
        word(&mut elf, at + 12, nids);
        word(&mut elf, at + 16, stub);
    }
    elf[0x230..0x23b].copy_from_slice(b"sceUtility\0");
    elf[0x240..0x251].copy_from_slice(b"ThreadManForUser\0");
    for (i, nid) in [
        0x2ad8e239, 0x95fc253b, 0x9a1c91d7, 0x67af3428, 0x4928bd96, 0xceadeb47,
    ]
    .into_iter()
    .enumerate()
    {
        word(&mut elf, 0x258 + i * 4, nid);
    }
    let mut p = Psp::boot_elf(&elf).unwrap();
    let m = p.memory_mut();
    m.fill(PARAM, 708, 0).unwrap();
    for (at, v) in [
        (0, 708),
        (8, u32::from(cross)),
        (48, 0x1337),
        (52, 1),
        (572, options),
        (576, 0x11223344),
    ] {
        m.write_u32(PARAM + at, v).unwrap();
    }
    m.load(PARAM + 60, b"Continue with this operation?\0")
        .unwrap();
    let mut code = Vec::new();
    call(&mut code, 0, PARAM);
    call(&mut code, 5, 650000);
    let start = code.len();
    call(&mut code, 1, 1);
    call(&mut code, 5, 1000000);
    if looping {
        call(&mut code, 2, 0);
        code.push(0x24080003);
        let at = code.len();
        code.push(0x14480000 | ((start as isize - at as isize - 1) as u32 & 0xffff));
        code.push(0);
    } else {
        call(&mut code, 1, 1);
    }
    code.push(0xd);
    let bytes = code
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    p.memory_mut().load(CODE, &bytes).unwrap();
    p.cpu_mut().jump(CODE);
    p
}
fn press(p: &mut Psp, time: u64, b: u32) {
    assert!(p.queue_input(time, b, 128, 128));
    assert!(p.queue_input(time + 1, 0, 128, 128));
}
#[test]
fn typed_message_boundary_pauses_run_until_the_matching_explicit_response() {
    let mut p = machine(0x10, true, false);
    let result = p.run(100000).unwrap();
    let StopReason::HostRequest {
        kind: HostRequestKind::Message,
        token,
    } = result.reason
    else {
        panic!("{result:?}")
    };
    assert!(result.instructions < 100);
    let clock = p.kernel().unwrap().clock_us;
    let pc = p.cpu().pc;
    let again = p.run(100000).unwrap();
    assert_eq!(again.instructions, 0);
    assert_eq!(again.reason, result.reason);
    assert_eq!(p.cpu().pc, pc);
    assert_eq!(p.kernel().unwrap().clock_us, clock);
    assert!(
        p.respond_savedata(token, psp::savedata::SavedataChoice::Cancel)
            .is_err()
    );
    assert!(p.respond_message(token + 1, MessageChoice::Yes).is_err());
    assert!(p.respond_message(token, MessageChoice::Ok).is_err());
    p.respond_message(token, MessageChoice::Yes).unwrap();
    assert_eq!(p.run(1000).unwrap().reason, StopReason::Break { code: 0 });
    assert_eq!(p.memory().read_u32(PARAM + 48).unwrap(), 0);
    assert_eq!(p.memory().read_u32(PARAM + 576).unwrap(), 1);
    assert!(p.kernel().unwrap().clock_us >= clock + 1000000);
}
#[test]
fn session_uses_short_circle_confirm_and_the_guests_default_no_across_idle_jumps() {
    let mut p = machine(0x110, false, true);
    press(&mut p, 700000, 0x2000);
    let r = session::run(&mut p, 20000, session::CaptureOptions::default()).unwrap();
    assert_eq!(r.reason, StopReason::Break { code: 0 });
    assert_eq!(p.memory().read_u32(PARAM + 48).unwrap(), 0);
    assert_eq!(p.memory().read_u32(PARAM + 576).unwrap(), 2);
    assert_eq!(
        p.kernel().unwrap().msgdialog.state(),
        MessageState::Finished
    );
}
#[test]
fn session_back_returns_a_real_button_result_instead_of_savedata_cancel_error() {
    let mut p = machine(0x10, true, true);
    press(&mut p, 700000, 0x2000);
    let r = session::run(&mut p, 20000, session::CaptureOptions::default()).unwrap();
    assert_eq!(r.reason, StopReason::Break { code: 0 });
    assert_eq!(p.memory().read_u32(PARAM + 48).unwrap(), 0);
    assert_eq!(p.memory().read_u32(PARAM + 576).unwrap(), 3);
}
#[test]
fn holding_confirm_before_message_opens_cannot_submit_it() {
    let mut p = machine(0x10, true, true);
    assert!(p.queue_input(0, 0x4000, 128, 128));
    let r = session::run(&mut p, 1000, session::CaptureOptions::default()).unwrap();
    assert_eq!(r.reason, StopReason::BudgetExhausted);
    assert_eq!(p.memory().read_u32(PARAM + 576).unwrap(), 0x11223344);
    assert_eq!(p.kernel().unwrap().msgdialog.state(), MessageState::Visible);
}
#[test]
fn no_controls_message_does_not_block_guest_abort_behind_a_host_request() {
    let mut p = machine(0x80, true, false);
    let mut code = Vec::new();
    call(&mut code, 0, PARAM);
    call(&mut code, 5, 650000);
    call(&mut code, 1, 1);
    call(&mut code, 4, 0);
    for _ in 1..8 {
        call(&mut code, 1, 1);
    }
    call(&mut code, 2, 0);
    code.push(0xd);
    p.memory_mut()
        .load(
            CODE,
            &code
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
    assert_eq!(p.run(1000).unwrap().reason, StopReason::Break { code: 0 });
    assert_eq!(p.cpu().r[2], 3);
    assert_eq!(p.memory().read_u32(PARAM + 576).unwrap(), 0x11223344);
}

#[test]
fn an_external_message_answer_is_not_requested_again_by_a_fresh_console_session() {
    let mut p = machine(0x10, true, false);
    let stopped = p.run(100000).unwrap();
    let StopReason::HostRequest {
        kind: HostRequestKind::Message,
        token,
    } = stopped.reason
    else {
        panic!("{stopped:?}")
    };
    p.respond_message(token, MessageChoice::No).unwrap();
    assert!(p.kernel().unwrap().msgdialog.awaiting_response().is_none());
    assert!(p.pending_message().is_some());
    assert_eq!(p.memory().read_u32(PARAM + 576).unwrap(), 0x11223344);
    let mut dialogs = session::Dialogs::default();
    dialogs.message_console = true;
    let result = session::run_with_dialogs(
        &mut p,
        1000,
        session::CaptureOptions::default(),
        &mut dialogs,
    )
    .unwrap();
    assert_eq!(result.reason, StopReason::Break { code: 0 });
    assert_eq!(p.memory().read_u32(PARAM + 576).unwrap(), 2);
}
#[test]
fn an_external_no_answer_cannot_be_replaced_by_a_later_overlay_confirm() {
    let mut p = machine(0x10, true, false);
    let stopped = p.run(100000).unwrap();
    let StopReason::HostRequest {
        kind: HostRequestKind::Message,
        token,
    } = stopped.reason
    else {
        panic!("{stopped:?}")
    };
    let mut dialogs = session::Dialogs::default();
    session::run_with_dialogs(&mut p, 0, session::CaptureOptions::default(), &mut dialogs).unwrap();
    p.respond_message(token, MessageChoice::No).unwrap();
    p.set_input(0x4000, 128, 128);
    let result = session::run_with_dialogs(
        &mut p,
        1000,
        session::CaptureOptions::default(),
        &mut dialogs,
    )
    .unwrap();
    assert_eq!(result.reason, StopReason::Break { code: 0 });
    assert_eq!(p.memory().read_u32(PARAM + 576).unwrap(), 2);
}
