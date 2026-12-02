//! test_rc_runtime.c, its achievement tests: activation, deactivation, measured progress, the events, and invalid
//! addresses. Its leaderboard and rich presence tests are for later parts of the port.

use super::super::condition::Condition;
use super::super::trigger::State;
use super::super::{Event, EventKind, Memory, Runtime};
use super::memory;

/// _assert_event: an event among those of the frame.
#[track_caller]
fn assert_event(events: &[Event], kind: EventKind, id: u32, value: u32) {
    let event = Event { kind, id, value };
    assert!(events.contains(&event), "expected event not found: {event:?} in {events:?}");
}

#[track_caller]
fn assert_activate_achievement(runtime: &mut Runtime, id: u32, memaddr: &str) {
    assert_eq!(runtime.activate(id, memaddr), Ok(()));
}

/// A frame's events.
fn assert_do_frame(runtime: &mut Runtime, ram: &[u8]) -> Vec<Event> {
    let mut events = Vec::new();
    runtime.do_frame(&mut memory(ram), |event| events.push(event));
    events
}

/// The cond_index'th condition of the core group of the i'th achievement, in the definition's order.
fn requirement_cond(runtime: &Runtime, i: usize, cond_index: usize) -> &Condition {
    runtime.triggers[i].trigger.requirement.as_ref().unwrap().condition(cond_index).unwrap()
}

#[test]
fn test_two_achievements_activate_and_trigger() {
    let mut ram: Vec<u8> = vec![0, 10, 10];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    assert_activate_achievement(&mut runtime, 1, "0xH0001=10");
    assert_activate_achievement(&mut runtime, 2, "0xH0002=10");

    // both achievements are true, should remain in waiting state
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Waiting);
    assert_eq!(events.len(), 0);

    // both achievements are false, should activate
    ram[2] = 9; ram[1] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Active);
    assert_eq!(runtime.triggers[1].trigger.state, State::Active);
    assert_eq!(events.len(), 2);
    assert_event(&events, EventKind::Activated, 1, 0);
    assert_event(&events, EventKind::Activated, 2, 0);

    // second achievement is true, should trigger
    ram[2] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Active);
    assert_eq!(runtime.triggers[1].trigger.state, State::Triggered);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 2, 0);

    // first achievement is true, should trigger. second is already triggered
    ram[1] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Triggered);
    assert_eq!(runtime.triggers[1].trigger.state, State::Triggered);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 1, 0);

    // reset second achievement, should go back to WAITING and stay there
    runtime.triggers[1].trigger.reset();
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Triggered);
    assert_eq!(runtime.triggers[1].trigger.state, State::Waiting);
    assert_eq!(events.len(), 0);

    // both achievements are false again. second should active, first should be ignored
    ram[2] = 9; ram[1] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Triggered);
    assert_eq!(runtime.triggers[1].trigger.state, State::Active);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 2, 0);
}

#[test]
fn test_deactivate_achievements() {
    let mut ram: Vec<u8> = vec![0, 10, 10];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    assert_activate_achievement(&mut runtime, 1, "0xH0001=10");
    assert_activate_achievement(&mut runtime, 2, "0xH0002=10");

    // both achievements are true, should remain in waiting state
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Waiting);
    assert_eq!(events.len(), 0);

    // deactivate the first.
    runtime.deactivate(1);
    assert_eq!(runtime.triggers.len(), 1);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);

    // both achievements are false, deactivated one should not activate
    ram[2] = 9; ram[1] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 2, 0);

    // both achievements are true, deactivated one should not trigger
    ram[2] = 10; ram[1] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 2, 0);

    // reactivate achievement.
    assert_activate_achievement(&mut runtime, 1, "0xH0001=10");
    assert_eq!(runtime.triggers.len(), 2);
    assert_eq!(runtime.triggers[0].trigger.state, State::Triggered);
    assert_eq!(runtime.triggers[1].trigger.state, State::Waiting);

    // reactivated achievement is waiting and should not trigger
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Triggered);
    assert_eq!(runtime.triggers[1].trigger.state, State::Waiting);
    assert_eq!(events.len(), 0);

    // both achievements are false. first should activate, second should be ignored
    ram[2] = 9; ram[1] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Triggered);
    assert_eq!(runtime.triggers[1].trigger.state, State::Active);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 1, 0);
}

#[test]
fn test_achievement_measured() {
    // bytes 3-7 are the float value for 16*pi
    let mut ram: Vec<u8> = vec![0, 10, 10, 0xDB, 0x0F, 0x49, 0x41];

    let mut runtime = Runtime::new();

    // use equality so we can test values greater than the target
    assert_activate_achievement(&mut runtime, 1, "0xH0002==10");
    assert_activate_achievement(&mut runtime, 2, "M:0xH0002==10");
    assert_activate_achievement(&mut runtime, 3, "G:0xH0002==10");
    assert_activate_achievement(&mut runtime, 4, "M:fF0003==f12.56637");

    // achievements are true, should remain in waiting state with no measured value
    assert_do_frame(&mut runtime, &ram);
    let (value, target) = runtime.measured(1).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0);
    let buffer = runtime.format_measured(1);
    assert!(buffer.is_empty());
    assert_eq!(buffer, "");
    let (value, target) = runtime.measured(2).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 10);
    let buffer = runtime.format_measured(2);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "0/10");
    let (value, target) = runtime.measured(3).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 10);
    let buffer = runtime.format_measured(3);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "0%");
    let (value, target) = runtime.measured(4).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 12);
    let buffer = runtime.format_measured(4);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "0/12");
    assert!(runtime.measured(5).is_none());
    let buffer = runtime.format_measured(5);
    assert!(buffer.is_empty());
    assert_eq!(buffer, "");

    // achievements are false, should activate
    ram[2] = 9;
    ram[6] = 0x40;
    assert_do_frame(&mut runtime, &ram);
    let (value, target) = runtime.measured(1).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0);
    let buffer = runtime.format_measured(1);
    assert!(buffer.is_empty());
    assert_eq!(buffer, "");
    let (value, target) = runtime.measured(2).expect("measured");
    assert_eq!(value, 9);
    assert_eq!(target, 10);
    let buffer = runtime.format_measured(2);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "9/10");
    let (value, target) = runtime.measured(3).expect("measured");
    assert_eq!(value, 9);
    assert_eq!(target, 10);
    let buffer = runtime.format_measured(3);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "90%");
    let (value, target) = runtime.measured(4).expect("measured");
    assert_eq!(value, 3);
    assert_eq!(target, 12);
    let buffer = runtime.format_measured(4);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "3/12"); // captured measured value and target are integers, so 3.14/12.56 -> 3/12

    // value greater than target (i.e. "6 >= 5" should report maximum "5/5" or "100%"
    ram[2] = 12;
    ram[6] = 0x42;
    assert_do_frame(&mut runtime, &ram);
    let (value, target) = runtime.measured(1).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0);
    let buffer = runtime.format_measured(1);
    assert!(buffer.is_empty());
    assert_eq!(buffer, "");
    let (value, target) = runtime.measured(2).expect("measured");
    assert_eq!(value, 12);
    assert_eq!(target, 10);
    let buffer = runtime.format_measured(2);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "10/10");
    let (value, target) = runtime.measured(3).expect("measured");
    assert_eq!(value, 12);
    assert_eq!(target, 10);
    let buffer = runtime.format_measured(3);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "100%");
    let (value, target) = runtime.measured(4).expect("measured");
    assert_eq!(value, 50);
    assert_eq!(target, 12);
    let buffer = runtime.format_measured(4);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "12/12");

    // achievements are true, should trigger - triggered achievement is not measurable
    ram[2] = 10;
    ram[6] = 0x41;
    assert_do_frame(&mut runtime, &ram);
    let (value, target) = runtime.measured(1).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0);
    let buffer = runtime.format_measured(1);
    assert!(buffer.is_empty());
    assert_eq!(buffer, "");
    let (value, target) = runtime.measured(2).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0);
    let buffer = runtime.format_measured(2);
    assert!(buffer.is_empty());
    assert_eq!(buffer, "");
    let (value, target) = runtime.measured(3).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0);
    let buffer = runtime.format_measured(3);
    assert!(buffer.is_empty());
    assert_eq!(buffer, "");
    let (value, target) = runtime.measured(4).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0);
    let buffer = runtime.format_measured(4);
    assert!(buffer.is_empty());
    assert_eq!(buffer, "");
}

#[test]
fn test_achievement_measured_maxint() {
    let mut ram: Vec<u8> = vec![0xFF, 0xFF, 0xFF, 0xFF];

    let mut runtime = Runtime::new();

    assert_activate_achievement(&mut runtime, 2, "M:0xX0000==hFFFFFFFF");
    assert_activate_achievement(&mut runtime, 3, "G:0xX0000==hFFFFFFFF");

    // achievements are true, should remain in waiting state
    assert_do_frame(&mut runtime, &ram);
    let (value, target) = runtime.measured(2).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0xFFFFFFFF);
    let buffer = runtime.format_measured(2);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "0/4294967295");
    let (value, target) = runtime.measured(3).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0xFFFFFFFF);
    let buffer = runtime.format_measured(3);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "0%");

    // achievements are false (value fits in 31-bits), should activate
    ram[3] = 0x7F; ram[1] = 0x7F;
    assert_do_frame(&mut runtime, &ram);
    let (value, target) = runtime.measured(2).expect("measured");
    assert_eq!(value, 0x7FFF7FFF);
    assert_eq!(target, 0xFFFFFFFF);
    let buffer = runtime.format_measured(2);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "2147450879/4294967295");
    let (value, target) = runtime.measured(3).expect("measured");
    assert_eq!(value, 0x7FFF7FFF);
    assert_eq!(target, 0xFFFFFFFF);
    let buffer = runtime.format_measured(3);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "49%");

    // achievements are false (value requires 32-bits)
    ram[3] = 0xFE; ram[1] = 0xFE;
    assert_do_frame(&mut runtime, &ram);
    let (value, target) = runtime.measured(2).expect("measured");
    assert_eq!(value, 0xFEFFFEFF);
    assert_eq!(target, 0xFFFFFFFF);
    let buffer = runtime.format_measured(2);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "4278189823/4294967295");
    let (value, target) = runtime.measured(3).expect("measured");
    assert_eq!(value, 0xFEFFFEFF);
    assert_eq!(target, 0xFFFFFFFF);
    let buffer = runtime.format_measured(3);
    assert!(!buffer.is_empty());
    assert_eq!(buffer, "99%");

    // achievements are true, should trigger - triggered achievement is not measurable
    ram[3] = 0xFF; ram[1] = 0xFF;
    assert_do_frame(&mut runtime, &ram);
    let (value, target) = runtime.measured(2).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0);
    let buffer = runtime.format_measured(2);
    assert!(buffer.is_empty());
    assert_eq!(buffer, "");
    let (value, target) = runtime.measured(3).expect("measured");
    assert_eq!(value, 0);
    assert_eq!(target, 0);
    let buffer = runtime.format_measured(3);
    assert!(buffer.is_empty());
    assert_eq!(buffer, "");
}

#[test]
fn test_two_achievements_differing_resets_in_alts() {
    let mut ram: Vec<u8> = vec![0, 10, 10];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    assert_activate_achievement(&mut runtime, 1, "0xH0001=10S1=1SR:0xH0000!=0");
    assert_activate_achievement(&mut runtime, 2, "0xH0001=10S1=1SR:0xH0000!=1");

    // first achievement true (stays waiting), second not true because of reset
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Active);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 2, 0);

    // both achievements are false, should activate
    ram[1] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Active);
    assert_eq!(runtime.triggers[1].trigger.state, State::Active);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 1, 0);

    // first should fire, second prevented by reset
    ram[1] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Triggered);
    assert_eq!(runtime.triggers[1].trigger.state, State::Active);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 1, 0);

    // second can fire, reset first which will be activated due to reset
    ram[0] = 1;
    runtime.triggers[0].trigger.reset();
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Active);
    assert_eq!(runtime.triggers[1].trigger.state, State::Triggered);
    assert_eq!(events.len(), 2);
    assert_event(&events, EventKind::Activated, 1, 0);
    assert_event(&events, EventKind::Triggered, 2, 0);

    // both achievements are false again. second should active, first should be ignored
    ram[0] = 0;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Triggered);
    assert_eq!(runtime.triggers[1].trigger.state, State::Triggered);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 1, 0);
}

#[test]
fn test_shared_memref() {
    let mut ram: Vec<u8> = vec![0, 10, 10];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    assert_activate_achievement(&mut runtime, 1, "0xH0001=10");
    assert_activate_achievement(&mut runtime, 2, "0xH0001=12");

    let memref1 = requirement_cond(&runtime, 0, 0).operand1.memref;
    let memref2 = requirement_cond(&runtime, 1, 0).operand1.memref;
    assert_eq!(memref1, memref2);

    // first is true, should remain waiting. second should activate
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Active);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 2, 0);

    // deactivate second one. it doesn't have any unique memrefs, so can be free'd
    runtime.deactivate(2);
    assert_eq!(runtime.triggers.len(), 1);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);

    // second is true, but no longer in runtime. first should activate, expect nothing from second
    ram[1] = 12;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 1, 0);

    // first is true and should trigger
    ram[1] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 1, 0);

    // reactivate achievement. old definition was free'd so should be recreated
    assert_activate_achievement(&mut runtime, 2, "0xH0001=12");
    assert_eq!(runtime.triggers.len(), 2);
    assert_eq!(runtime.triggers[0].trigger.state, State::Triggered);
    assert_eq!(runtime.triggers[1].trigger.state, State::Waiting);

    // reactivated achievement is waiting and false. should activate
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 2, 0);

    // deactivate first achievement.
    runtime.deactivate(1);
    assert_eq!(runtime.triggers.len(), 1);
    assert_eq!(runtime.triggers[0].trigger.state, State::Active);

    // second achievement is true. should trigger using memrefs from first
    ram[1] = 12;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 2, 0);
}

#[test]
fn test_replace_active_trigger() {
    let mut ram: Vec<u8> = vec![0, 10, 10];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    assert_activate_achievement(&mut runtime, 1, "0xH0001=10");
    assert_activate_achievement(&mut runtime, 1, "0xH0002=10");

    // both are true, but first should have been overwritten by second
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers.len(), 1);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(events.len(), 0);

    // both are false. only second should be getting processed, expect single event
    ram[2] = 9; ram[1] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 1, 0);

    // first is true, but should not trigger
    ram[1] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // second is true and should trigger
    ram[2] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 1, 0);

    // switch back to original definition.
    assert_activate_achievement(&mut runtime, 1, "0xH0001=10");
    assert_eq!(runtime.triggers.len(), 1);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
}

#[test]
fn test_trigger_with_resetif() {
    let mut ram: Vec<u8> = vec![0x00, 0x00, 0x00, 0x00, 0x00];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    // never(byte(3)==1) && once(byte(4)==1) && trigger_when(byte(0)==1)
    assert_activate_achievement(&mut runtime, 1, "R:0xH0003=1_0xH0004=1.1._T:0xH0000=1");
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers.len(), 1);
    assert_eq!(runtime.triggers[0].trigger.state, State::Active);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 1, 0);

    // non-trigger condition is true
    ram[4] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Primed);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Primed, 1, 0);

    // ResetIf is true
    ram[3] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Active);
    assert_eq!(events.len(), 2);
    assert_event(&events, EventKind::Reset, 1, 0);
    assert_event(&events, EventKind::Unprimed, 1, 0);

    // ResetIf no longer true
    ram[3] = 0;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Primed);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Primed, 1, 0);
}

#[test]
fn test_trigger_with_resetnextif() {
    let mut ram: Vec<u8> = vec![0x00, 0x00, 0x00, 0x00, 0x00];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    // once(byte(4)==1 && never(repeated(2, byte(3)==1 && never(byte(1)==1 || byte(2)==1))) && trigger_when(byte(0)==1)
    assert_activate_achievement(&mut runtime, 1, "O:0xH0001=1_Z:0xH0002=1_Z:0xH0003=1.2._0xH0004=1.1._T:0xH0000=1");
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers.len(), 1);
    assert_eq!(runtime.triggers[0].trigger.state, State::Active);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 1, 0);

    // non-trigger condition is true
    ram[4] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Primed);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Primed, 1, 0);

    // second ResetNextIf is true
    ram[3] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Primed);
    assert_eq!(events.len(), 0);

    // OrNext resets second ResetNextIf
    ram[1] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Primed);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Reset, 1, 0);

    // OrNext no longer true
    ram[1] = 0;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Primed);
    assert_eq!(events.len(), 0);

    // second ResetNextIf fires
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers[0].trigger.state, State::Active);
    assert_eq!(events.len(), 2);
    assert_event(&events, EventKind::Reset, 1, 0);
    assert_event(&events, EventKind::Unprimed, 1, 0);
}

#[test]
fn test_reset_event() {
    let mut ram: Vec<u8> = vec![0, 10, 10];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    assert_activate_achievement(&mut runtime, 1, "0xH0001=10.2._R:0xH0002=10");

    // reset is true, so achievement is false and should activate, but not notify reset
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 1, 0);
    assert_eq!(requirement_cond(&runtime, 0, 0).current_hits, 0);

    // reset is still true, but since no hits were accumulated there shouldn't be a reset event
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // reset is not true, hits should increment
    ram[2] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);
    assert_eq!(requirement_cond(&runtime, 0, 0).current_hits, 1);

    // reset is true. hits will reset. expect event
    ram[2] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Reset, 1, 0);
    assert_eq!(requirement_cond(&runtime, 0, 0).current_hits, 0);

    // reset is still true, but since hits were previously reset there shouldn't be a reset event
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // reset is not true, hits should increment
    ram[2] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);
    assert_eq!(requirement_cond(&runtime, 0, 0).current_hits, 1);

    // reset is not true, hits should increment, causing achievement to trigger
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 1, 0);
    assert_eq!(requirement_cond(&runtime, 0, 0).current_hits, 2);

    // reset is true, but hits shouldn't reset as achievement is no longer active
    ram[2] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);
    assert_eq!(requirement_cond(&runtime, 0, 0).current_hits, 2);
}

#[test]
fn test_paused_event() {
    let mut ram: Vec<u8> = vec![0, 10, 10];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    assert_activate_achievement(&mut runtime, 1, "0xH0001=10.2._P:0xH0002=10");

    // pause is true, so achievement is false and should activate, but only notify pause
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Paused, 1, 0);

    // pause is still true, but previously paused, so no event
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // pause is not true, expect activate event
    ram[2] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 1, 0);

    // pause is true. expect event
    ram[2] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Paused, 1, 0);

    // pause is still true, but previously paused, so no event
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // pause is not true, expect trigger
    ram[2] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 1, 0);

    // pause is true, but shouldn't notify as achievement is no longer active
    ram[2] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);
}

#[test]
fn test_primed_event() {
    let mut ram: Vec<u8> = vec![0, 1, 0, 1, 0, 0];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    // byte(0)==1 && trigger(byte(1)==1) && byte(2)==1 && trigger(byte(3)==1) && unless(byte(4)==1) && never(byte(5) == 1)
    assert_activate_achievement(&mut runtime, 1, "0xH0000=1_T:0xH0001=1_0xH0002=1_T:0xH0003=1_P:0xH0004=1_R:0xH0005=1");

    // trigger conditions are true, but nothing else
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Activated, 1, 0);

    // primed
    ram[3] = 0; ram[1] = 0;
    ram[2] = 1; ram[0] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Primed, 1, 0);

    // no longer primed
    ram[0] = 0;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Unprimed, 1, 0);

    // primed
    ram[0] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Primed, 1, 0);

    // paused
    ram[4] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 2);
    assert_event(&events, EventKind::Unprimed, 1, 0);
    assert_event(&events, EventKind::Paused, 1, 0);

    // unpaused
    ram[4] = 0;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Primed, 1, 0);

    // reset
    ram[5] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 2);
    assert_event(&events, EventKind::Unprimed, 1, 0);
    assert_event(&events, EventKind::Reset, 1, 0);

    // not reset
    ram[5] = 0;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Primed, 1, 0);

    // all conditions are true
    ram[3] = 1; ram[1] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 2);
    assert_event(&events, EventKind::Unprimed, 1, 0);
    assert_event(&events, EventKind::Triggered, 1, 0);
}

#[test]
fn test_progress_event() {
    let mut ram: Vec<u8> = vec![0, 1];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    // measured(byte(0x0001) >= 10)
    assert_activate_achievement(&mut runtime, 1, "M:0xH0001>=10");
    runtime.triggers[0].trigger.state = State::Active;

    // should not receive notification when initialized first measured value
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // unchanged
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // increased
    ram[1] = 2;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::ProgressUpdated, 1, 2);

    // unchanged
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // decreased
    ram[1] = 0;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::ProgressUpdated, 1, 0);

    // increased
    ram[1] = 9;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::ProgressUpdated, 1, 9);

    // triggered. should not receive change event
    ram[1] = 10;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 1, 0);

    // no longer active
    ram[1] = 11;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);
}

#[test]
fn test_progress_event_as_percent() {
    let mut ram: Vec<u8> = vec![0, 1];

    let mut runtime = Runtime::new();
    let mut events: Vec<Event>;

    // measured(byte(0x0001) >= 200, format='percent')
    assert_activate_achievement(&mut runtime, 1, "G:0xH0001>=200");
    runtime.triggers[0].trigger.state = State::Active;

    // should not receive notification when initialized first measured value
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // unchanged
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // increased (0% -> 1%)
    ram[1] = 2;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::ProgressUpdated, 1, 1);

    // unchanged
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // increased (1% -> 1%, no event)
    ram[1] = 3;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);

    // increased (1% -> 2%)
    ram[1] = 4;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::ProgressUpdated, 1, 2);

    // decreased
    ram[1] = 1;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::ProgressUpdated, 1, 0);

    // increased
    ram[1] = 199;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::ProgressUpdated, 1, 99);

    // triggered. should not receive change event
    ram[1] = 200;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 1);
    assert_event(&events, EventKind::Triggered, 1, 0);

    // no longer active
    ram[1] = 40;
    events = assert_do_frame(&mut runtime, &ram);
    assert_eq!(events.len(), 0);
}

#[test]
fn test_trigger_deactivation() {
    let mut ram: Vec<u8> = vec![0, 9, 10];
    let mut runtime = Runtime::new();

    // three identical achievements that should trigger when $1 changes from 9 to 10
    assert_activate_achievement(&mut runtime, 1, "0xH0001=10_d0xH0001=9");
    assert_activate_achievement(&mut runtime, 2, "0xH0001=10_d0xH0001=9");
    assert_activate_achievement(&mut runtime, 3, "0xH0001=10_d0xH0001=9");

    // prep the delta and make sure the achievements are active
    assert_do_frame(&mut runtime, &ram);
    assert_eq!(runtime.triggers.len(), 3);
    assert_eq!(runtime.triggers[0].trigger.state, State::Active);
    assert_eq!(runtime.triggers[1].trigger.state, State::Active);
    assert_eq!(runtime.triggers[2].trigger.state, State::Active);

    // trigger all three. rcheevos's handler deactivates each achievement as it is told of it; the handler cannot
    // borrow the runtime here, so they are deactivated in the same order once the frame is done, which leaves the
    // runtime as it would be
    ram[1] = 10;
    let events = assert_do_frame(&mut runtime, &ram);
    for event in &events {
        runtime.deactivate(event.id);
    }

    assert_eq!(events.len(), 3);
    assert_event(&events, EventKind::Triggered, 1, 0);
    assert_event(&events, EventKind::Triggered, 2, 0);
    assert_event(&events, EventKind::Triggered, 3, 0);

    // triggers are no longer active and should have been removed from the runtime
    assert_eq!(runtime.triggers.len(), 0);
}

/// read_memory_invalid: the memory with nothing at invalid_address, which rcheevos's read callback answers by
/// calling rc_runtime_invalidate_address.
struct MemoryInvalid<'a> {
    ram: &'a [u8],
    invalid_address: u32,
}

impl Memory for MemoryInvalid<'_> {
    fn peek(&mut self, address: u32, num_bytes: u32) -> Option<u32> {
        if address == self.invalid_address {
            return None;
        }
        memory(self.ram).peek(address, num_bytes)
    }
}

fn assert_do_frame_invalid(runtime: &mut Runtime, ram: &[u8], invalid_address: u32) -> Vec<Event> {
    let mut events = Vec::new();
    runtime.do_frame(&mut MemoryInvalid { ram, invalid_address }, |event| events.push(event));
    events
}

#[test]
fn test_invalidate_address() {
    let ram: Vec<u8> = vec![0, 10, 10];
    let mut runtime = Runtime::new();

    assert_activate_achievement(&mut runtime, 1, "0xH0001=10");
    assert_activate_achievement(&mut runtime, 2, "0xH0002=10");

    // achievements should start in waiting state
    assert_do_frame_invalid(&mut runtime, &ram, 0);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Waiting);

    // nothing depends on address 3
    let events = assert_do_frame_invalid(&mut runtime, &ram, 3);
    assert_eq!(events.len(), 0);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Waiting);

    // second achievement depends on address 2
    let events = assert_do_frame_invalid(&mut runtime, &ram, 2);
    assert_eq!(events.len(), 1);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Disabled);
    assert_event(&events, EventKind::Disabled, 2, 2);

    // second achievement already disabled, don't raise event again
    let events = assert_do_frame_invalid(&mut runtime, &ram, 2);
    assert_eq!(events.len(), 0);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Disabled);
}

#[test]
fn test_invalidate_address_no_memrefs() {
    let mut runtime = Runtime::new();

    // simple test to ensure a null reference doesn't occur when no memrefs are present
    runtime.invalidate_address(0);
}

#[test]
fn test_invalidate_address_shared_memref() {
    let ram: Vec<u8> = vec![0, 10, 10];
    let mut runtime = Runtime::new();

    assert_activate_achievement(&mut runtime, 1, "0xH0001=10");
    assert_activate_achievement(&mut runtime, 2, "0xH0002=10");
    assert_activate_achievement(&mut runtime, 3, "0xH0001=10S0xH0002=10S0xH0003=10");

    // achievements should start in waiting state
    assert_do_frame_invalid(&mut runtime, &ram, 0);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[2].trigger.state, State::Waiting);

    // second and third achievements depend on address 2
    let events = assert_do_frame_invalid(&mut runtime, &ram, 2);
    assert_eq!(events.len(), 2);
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Disabled);
    assert_eq!(runtime.triggers[2].trigger.state, State::Disabled);
    assert_event(&events, EventKind::Disabled, 2, 2);
    assert_event(&events, EventKind::Disabled, 3, 2);
}

/// validate_address_handler: all even addresses are valid.
fn validate_address_handler(address: u32) -> bool {
    address & 1 == 0
}

/// Without the C test's two leaderboards (a later part of the port), and so without the one leaderboard event.
#[test]
fn test_validate_addresses() {
    let mut runtime = Runtime::new();

    assert_activate_achievement(&mut runtime, 1, "0xH0001=10");
    assert_activate_achievement(&mut runtime, 2, "0xH0003=10"); // put two invalid memrefs next to each other
    assert_activate_achievement(&mut runtime, 3, "0xH0002=10");
    assert_activate_achievement(&mut runtime, 4, "0xH0001=10"); // shared reference to invalid memref

    // everything should start in waiting state
    assert_eq!(runtime.triggers[0].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[1].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[2].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[3].trigger.state, State::Waiting);

    // validate_addresses should immediately disable the achievements and raise the event
    let mut events = Vec::new();
    runtime.validate_addresses(validate_address_handler, |event| events.push(event));
    assert_eq!(runtime.triggers[0].trigger.state, State::Disabled);
    assert_eq!(runtime.triggers[1].trigger.state, State::Disabled);
    assert_eq!(runtime.triggers[2].trigger.state, State::Waiting);
    assert_eq!(runtime.triggers[3].trigger.state, State::Disabled);

    assert_eq!(events.len(), 3);
    assert_event(&events, EventKind::Disabled, 1, 1);
    assert_event(&events, EventKind::Disabled, 2, 3);
    assert_event(&events, EventKind::Disabled, 4, 1);
}
