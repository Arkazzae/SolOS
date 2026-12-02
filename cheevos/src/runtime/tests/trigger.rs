//! test_rc_trigger.c: triggers' core and alt groups, states, measured values and memory references.

use super::super::condition::Condition;
use super::super::memref::{MemrefValue, Size};
use super::super::operand::{Operand, OperandType};
use super::super::trigger::{State, Trigger};
use super::memory;

/// _assert_parse_trigger: rcheevos sizes the trigger, then parses it into a buffer of that size.
#[track_caller]
fn assert_parse_trigger(memaddr: &str) -> Trigger {
    Trigger::parse(memaddr).unwrap_or_else(|e| panic!("{memaddr}: {e:?}"))
}

#[track_caller]
fn assert_evaluate_trigger(trigger: &mut Trigger, ram: &[u8], expected_result: i32) {
    trigger.state = State::Active;
    let result = trigger.test(&mut memory(ram)) == State::Triggered;
    assert_eq!(result as i32, expected_result);
}

/// The cond_index'th condition of a group in the definition's order: the core group 0, the alt groups from 1.
fn trigger_get_cond(trigger: &Trigger, group_index: usize, cond_index: usize) -> &Condition {
    let condset =
        if group_index == 0 { trigger.requirement.as_ref() } else { trigger.alternatives.get(group_index - 1) };
    condset.and_then(|condset| condset.condition(cond_index)).expect("condition")
}

fn trigger_get_cond_mut(trigger: &mut Trigger, group_index: usize, cond_index: usize) -> &mut Condition {
    let condset =
        if group_index == 0 { trigger.requirement.as_mut() } else { trigger.alternatives.get_mut(group_index - 1) };
    condset.and_then(|condset| condset.condition_mut(cond_index)).expect("condition")
}

#[track_caller]
fn assert_hit_count(trigger: &Trigger, group_index: usize, cond_index: usize, expected_hit_count: u32) {
    let cond = trigger_get_cond(trigger, group_index, cond_index);
    assert_eq!(cond.current_hits, expected_hit_count, "group {group_index} condition {cond_index}");
}

fn evaluate_trigger(trigger: &mut Trigger, ram: &[u8]) -> State {
    trigger.test(&mut memory(ram))
}

/// The memory reference an operand of the trigger reads: C's operand->value.memref->value.
fn memref_value<'a>(trigger: &'a Trigger, operand: &Operand) -> &'a MemrefValue {
    trigger.memrefs.as_ref().unwrap().value(operand.memref.unwrap())
}

#[test]
fn test_alt_groups() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("0xH0001=16S0xH0002=52S0xL0004=6");

    // core not true, both alts are
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 1);

    // core and both alts true
    ram[1] = 16;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 1, 0, 2);
    assert_hit_count(&trigger, 2, 0, 2);

    // core and first alt true
    ram[4] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_hit_count(&trigger, 1, 0, 3);
    assert_hit_count(&trigger, 2, 0, 2);

    // core true, but neither alt
    ram[2] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 3);
    assert_hit_count(&trigger, 1, 0, 3);
    assert_hit_count(&trigger, 2, 0, 2);

    // core and second alt true
    ram[4] = 6;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 4);
    assert_hit_count(&trigger, 1, 0, 3);
    assert_hit_count(&trigger, 2, 0, 3);
}

#[test]
fn test_empty_core() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("S0xH0002=2S0xL0004=4");

    // core implicitly true, neither alt true
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 0);
    assert_hit_count(&trigger, 2, 0, 0);

    // first alt true
    ram[2] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 0);

    // both alts true
    ram[4] = 4;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 1, 0, 2);
    assert_hit_count(&trigger, 2, 0, 1);

    // second alt true
    ram[2] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 1, 0, 2);
    assert_hit_count(&trigger, 2, 0, 2);
}

#[test]
fn test_empty_alt() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("0xH0002=2SS0xL0004=4");

    // core false, first alt implicitly true
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 2, 0, 0);

    // core true
    ram[2] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 2, 0, 0);

    // core and both alts true
    ram[4] = 4;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_hit_count(&trigger, 2, 0, 1);
}

#[test]
fn test_empty_last_alt() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("0xH0002=2S0xL0004=4S");

    // core false, second alt implicitly true
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 1, 0, 0);

    // core true
    ram[2] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 1, 0, 0);

    // core and both alts true
    ram[4] = 4;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_hit_count(&trigger, 1, 0, 1);
}

#[test]
fn test_empty_all_alts() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("0xH0002=2SS");

    // core false, all alts implicitly true
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);

    // core true
    ram[2] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 1);
}

#[test]
fn test_resetif_in_alt_group() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("0xH0001=18(1)_R:0xH0000=1S0xH0002=52(1)S0xL0004=6(1)_R:0xH0000=2");

    // all conditions true, no resets
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 1);

    // reset in core group resets everything
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 1, 0, 0);
    assert_hit_count(&trigger, 2, 0, 0);

    // all conditions true, no resets
    ram[0] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 1);

    // reset in alt group resets everything
    ram[0] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 1, 0, 0);
    assert_hit_count(&trigger, 2, 0, 0);
}

#[test]
fn test_pauseif_in_alt_group() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("0xH0001=18_P:0xH0000=1S0xH0002=52S0xL0004=6_P:0xH0000=2");

    // all conditions true, no resets
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 1);

    // pause in core group only pauses core group
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 1, 0, 2);
    assert_hit_count(&trigger, 2, 0, 2);

    // unpaused
    ram[0] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_hit_count(&trigger, 1, 0, 3);
    assert_hit_count(&trigger, 2, 0, 3);

    // pause in alt group only pauses alt group
    ram[0] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 3);
    assert_hit_count(&trigger, 1, 0, 4);
    assert_hit_count(&trigger, 2, 0, 3);
}

#[test]
fn test_pauseif_resetif_in_alt_group() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("0xH0000=0.1._0xH0003=2SP:0xH0001=18_R:0xH0002=52");

    // capture hitcount
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);

    // prevent future hit counts
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);

    // unpause alt group, hit count should be reset
    ram[1] = 16;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);

    // repause alt group, capture hitcount
    ram[0] = 0;
    ram[1] = 18;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);

    // trigger condition. alt group is paused, so should be considered false
    ram[3] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);

    // trigger condition. alt group is unpaused, so reset will prevent trigger
    ram[1] = 16;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);

    // trigger condition. alt group is unpaused, and not resetting, so allow trigger
    ram[2] = 30;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 1);
}

#[test]
fn test_pauseif_hitcount_with_reset() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("0xH0001=18_P:0xH0002=52.1._R:0xH0003=1SR:0xH0003=2");

    // pauseif triggered, non-pauseif conditions ignored
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_hit_count(&trigger, 0, 2, 0);
    assert_hit_count(&trigger, 1, 0, 0);

    // pause condition is no longer true, but hitcount keeps it paused
    ram[2] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_hit_count(&trigger, 0, 2, 0);
    assert_hit_count(&trigger, 1, 0, 0);

    // resetif in paused group is ignored
    ram[3] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_hit_count(&trigger, 0, 2, 0);
    assert_hit_count(&trigger, 1, 0, 0);

    // resetif in alternate group is honored, active resetif prevents trigger
    ram[3] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 0, 1, 0);
    assert_hit_count(&trigger, 0, 2, 0);
    assert_hit_count(&trigger, 1, 0, 0);

    // resetif no longer active, pause not active, first condition true, trigger activates
    ram[3] = 3;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 0, 1, 0);
    assert_hit_count(&trigger, 0, 2, 0);
    assert_hit_count(&trigger, 1, 0, 0);
}

#[test]
fn test_measured() {
    let ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(3, byte(2) == 52))
    let mut trigger = assert_parse_trigger("M:0xH0002=52(3)");
    assert!(!trigger.measured_as_percent);

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented to reach target
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - target previously met
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 3);
}

#[test]
fn test_measured_as_percent() {
    let ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(3, byte(2) == 52))
    let mut trigger = assert_parse_trigger("G:0xH0002=52(3)");
    assert!(trigger.measured_as_percent);

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented to reach target
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - target previously met
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 3);
}

#[test]
fn test_measured_comparison() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(byte(2) >= 80)
    let mut trigger = assert_parse_trigger("M:0xH0002>=80");

    // condition is not true
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_eq!(trigger.measured_value, 0x34);
    assert_eq!(trigger.measured_target, 80);

    // condition is still not true
    ram[2] = 79;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_eq!(trigger.measured_value, 79);
    assert_eq!(trigger.measured_target, 80);

    // condition is true - value matches
    ram[2] = 80;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_eq!(trigger.measured_value, 80);
    assert_eq!(trigger.measured_target, 80);

    // condition is true - value exceeds
    ram[2] = 255;
    trigger.state = State::Active;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_eq!(trigger.measured_value, 255);
    assert_eq!(trigger.measured_target, 80);
}

#[test]
fn test_measured_addhits() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(5, byte(1) == 10 || byte(2) == 10))
    let mut trigger = assert_parse_trigger("C:0xH0001=10_M:0xH0002=10(5)");

    // neither is true - hit count should not be captured
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 0, 1, 0);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 5);

    // second is true - hit count should be incremented by one
    ram[2] = 10;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 5);

    // both are true - hit count should be incremented by two
    ram[1] = 10;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 0, 1, 2);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 5);

    // only first is true - hit count should be incremented by one
    ram[2] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_hit_count(&trigger, 0, 1, 2);
    assert_eq!(trigger.measured_value, 4);
    assert_eq!(trigger.measured_target, 5);

    // neither is true - hit count should not increment
    ram[1] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_hit_count(&trigger, 0, 1, 2);
    assert_eq!(trigger.measured_value, 4);
    assert_eq!(trigger.measured_target, 5);

    // first is true - hit count should be incremented by one and trigger
    ram[1] = 10;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 3);
    assert_hit_count(&trigger, 0, 1, 2);
    assert_eq!(trigger.measured_value, 5);
    assert_eq!(trigger.measured_target, 5);
}

#[test]
fn test_measured_indirect() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(3, byte(byte(0) + 2) == 52))
    let mut trigger = assert_parse_trigger("I:0xH0000_M:0xH0002=52(3)");

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // condition is no longer true - hit count should not be incremented
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented
    ram[0] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 3);

    // condition is no longer true - hit count should not be incremented
    ram[2] = 30;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 3);
}

#[test]
fn test_measured_multiple() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // multiple measured conditions are only okay if they all have the same target, in which
    // case, the maximum of all the measured values is returned

    // measured(repeated(3, byte(2) == 52)) || measured(repeated(3, byte(3) == 17))
    let mut trigger = assert_parse_trigger("SM:0xH0002=52(3)SM:0xH0003=17(3)");

    // first condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 0);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // second condition is true - second hit count should be incremented - both will be the same
    ram[2] = 9;
    ram[3] = 17;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 1);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // second condition still true - second hit count should be incremented and become prominent
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 3);

    // switch back to first condition
    ram[2] = 52;
    ram[3] = 8;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 2);
    assert_hit_count(&trigger, 2, 0, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 3);

    // first hit count will be incremented and target met
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 1, 0, 3);
    assert_hit_count(&trigger, 2, 0, 2);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 3);

    // both true, only second will increment as first target is met
    ram[3] = 17;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 1, 0, 3);
    assert_hit_count(&trigger, 2, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 3);

    // both true, both targets met
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 1, 0, 3);
    assert_hit_count(&trigger, 2, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 3);
}

#[test]
fn test_measured_multiple_with_hitcount_in_core() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // multiple measured conditions are only okay if they all have the same target, in which
    // case, the maximum of all the measured values is returned

    // repeated(7, byte(1) == 18) && (measured(repeated(3, byte(2) == 52)) || measured(repeated(3, byte(3) == 17)))
    let mut trigger = assert_parse_trigger("0xH0001=18(7)SM:0xH0002=52(3)SM:0xH0003=17(3)");

    // first condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 0);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // second condition is true - second hit count should be incremented - both will be the same
    // core hit target is greater than any measured value, but should not be measured
    ram[2] = 9;
    ram[3] = 17;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 1);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);
}

#[test]
fn test_measured_while_paused() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(3, byte(2) == 52)) && unless(byte(1) == 1)
    let mut trigger = assert_parse_trigger("M:0xH0002=52(3)_P:0xH0001=1");

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 2);

    // paused - hit count should not be incremented
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 2);

    // unpaused - hit count should be incremented
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_eq!(trigger.measured_value, 3);
}

#[test]
fn test_measured_while_paused_multiple() {
    let mut ram: Vec<u8> = vec![0x00, 0x00, 0x34, 0xAB, 0x56];

    // (measured(repeated(6, byte(2) == 52)) && unless(bit0(1) == 1)) || (measured(repeated(6, byte(0) == 0)) && unless(bit1(1) == 1))
    let mut trigger = assert_parse_trigger("SM:0xH0002=52(6)_P:0xM0001=1SM:0xH0000=0(6)_P:0xN0001=1");

    // both alts should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 1);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 6);

    // first alt paused - second should update
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 6);

    // first still paused - second should update again
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 6);

    // both paused - neither should update - expect last measured value to be kept
    ram[1] = 3;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 6);

    // first unpaused - it will update, measured will use the active value
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 2);
    assert_hit_count(&trigger, 2, 0, 3);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 6);

    // both paused - neither should update - expect last measured value to be kept
    ram[1] = 3;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 2);
    assert_hit_count(&trigger, 2, 0, 3);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 6);

    // both unpaused - both updated, will use higher
    ram[1] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 3);
    assert_hit_count(&trigger, 2, 0, 4);
    assert_eq!(trigger.measured_value, 4);
    assert_eq!(trigger.measured_target, 6);
}

#[test]
fn test_measured_while_paused_reset_alt() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(3, byte(2) == 52)) && unless(byte(1) == 1) && (never(byte(3) == 1))
    let mut trigger = assert_parse_trigger("M:0xH0002=52(3)_P:0xH0001=1SR:0xH0003=1");

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 2);

    // paused - hit count should not be incremented
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 2);

    // reset - hit count should be cleared
    ram[3] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 0);

    // unpaused, reset still true, hit count should remain cleared
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 0);

    // reset not true - hit count should be incremented
    ram[3] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 1);
}

#[test]
fn test_measured_while_paused_reset_core() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(3, byte(2) == 52)) && unless(byte(1) == 1) && (never(byte(3) == 1))
    let mut trigger = assert_parse_trigger("R:0xH0003=1SM:0xH0002=52(3)_P:0xH0001=1");

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 2);

    // paused - hit count should not be incremented
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 2);

    // reset - hit count should be cleared
    ram[3] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 0);

    // unpaused, reset still true, hit count should remain cleared
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 0);

    // reset not true - hit count should be incremented
    ram[3] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 1);
}

#[test]
fn test_measured_while_paused_reset_non_hitcount() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(3, byte(2) == 52)) && unless(byte(1) == 1) && (never(byte(3) == 1))
    let mut trigger = assert_parse_trigger("M:0xH0002=99_P:0xH0001=1SR:0xH0003=1");

    // initial value
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 52);
    assert_eq!(trigger.measured_target, 99);

    // paused - capture value and return that
    ram[1] = 1;
    ram[2] = 60;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 52);

    // reset - captured value should not be cleared
    ram[3] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 52);

    // unpaused, reset still true, value should reflect current
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 60);
}

#[test]
fn test_measured_while_paused_extra_alts() {
    let mut ram: Vec<u8> = vec![0x00, 0x00, 0x34, 0xAB, 0x56];

    // (measured(byte(2) == 99) && unless(byte(1) == 1)) || (byte(3) == 1)
    let mut trigger = assert_parse_trigger("SM:0xH0002=99_P:0xH0001=1S0xH0003=1");

    // alt1 will capture measured value
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 52);
    assert_eq!(trigger.measured_target, 99);

    // first alt paused - expect last measured value to be kept
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 52);
    assert_eq!(trigger.measured_target, 99);

    // measured value changed but alt still paused - expect last measured value to be kept
    ram[2] = 61;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 52);
    assert_eq!(trigger.measured_target, 99);

    // first alt unpaused - it will update, measured will use the active value
    ram[1] = 0;
    ram[2] = 63;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 63);
    assert_eq!(trigger.measured_target, 99);
}

#[test]
fn test_measured_reset_hitcount() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(3, byte(2) == 52)) && unless(byte(1) == 1) && never(byte(3) == 1)
    let mut trigger = assert_parse_trigger("M:0xH0002=52(3)_P:0xH0001=1_R:0xH0003=1");

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 2);

    // paused - hit count should not be incremented
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 2);

    // reset primed, but ignored by pause
    ram[3] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 2);

    // unpaused, reset should clear value
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 0);

    // no longer reset, hit count should increment
    ram[3] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 1);

    // reset again, hit count should go back to 0
    ram[3] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 0);
}

#[test]
fn test_measured_reset_comparison() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x02, 0xAB, 0x56];

    // measured(byte(2) >= 10) && unless(byte(1) == 1) && never(byte(3) == 1)
    let mut trigger = assert_parse_trigger("M:0xH0002>=10_P:0xH0001=1_R:0xH0003=1");

    // condition is true - measured will come from value
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 10);

    // condition is true - value updated
    ram[2] = 3;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 3);

    // paused - updated value should be ignored
    ram[1] = 1;
    ram[2] = 4;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 3);

    // reset primed, but ignored by pause
    ram[3] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 3);

    // unpaused, reset should not affect non-hitcount measurement
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 4);

    // no longer reset, value updated
    ram[3] = 0;
    ram[2] = 5;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 5);

    // reset again, should not affect non-hitcount measurement
    ram[3] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.measured_value, 5);
}

#[test]
fn test_measured_if() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(3, byte(2) == 52), when=byte(0) == 1)
    let mut trigger = assert_parse_trigger("M:0xH0002=52(3)_Q:0xH0000=1");

    // condition is true - hit count should be incremented, but not measured
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented and measured
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - hit count should be incremented to reach target, but it's not measured
    ram[0] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 3);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 3);

    // condition is true - target previously met, but now it's measured
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 3);
}

#[test]
fn test_measured_if_comparison() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(byte(2) >= 80, when=byte(0)==1)
    let mut trigger = assert_parse_trigger("M:0xH0002>=80_Q:0xH0000=1");

    // condition is not measured
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 80);

    // condition not true, but measured
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_eq!(trigger.measured_value, 0x34);
    assert_eq!(trigger.measured_target, 80);

    // condition is still not true, but measured
    ram[2] = 79;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_eq!(trigger.measured_value, 79);
    assert_eq!(trigger.measured_target, 80);

    // condition is true, but not measured
    ram[0] = 0;
    ram[2] = 80;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 80);

    // condition is true and measured
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_eq!(trigger.measured_value, 80);
    assert_eq!(trigger.measured_target, 80);
}

#[test]
fn test_measured_if_multiple_measured() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // multiple measured conditions are only okay if they all have the same target, in which
    // case, the maximum of all the measured values is returned

    // measured(repeated(5, byte(2) == 52), when=byte(0)=1) || measured(repeated(5, byte(3) == 17), when=byte(0)=2)
    let mut trigger = assert_parse_trigger("SM:0xH0002=52(5)_Q:0xH0000=1SM:0xH0003=17(5)_Q:0xH0000=2");

    // first condition is true - hit count should be incremented, but not measured
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 0);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 5);

    // second condition is true - second hit count should be incremented - both will be the same; still not measured
    ram[2] = 9;
    ram[3] = 17;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 1);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 5);

    // second condition still true - second hit count should be incremented and become prominent, but first is measured
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_hit_count(&trigger, 2, 0, 2);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 5);

    // switch back to first condition
    ram[2] = 52;
    ram[3] = 8;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 2);
    assert_hit_count(&trigger, 2, 0, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 5);

    // first hit count will be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 3);
    assert_hit_count(&trigger, 2, 0, 2);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 5);

    // first hit count will be incremented, but neither measured
    ram[0] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 4);
    assert_hit_count(&trigger, 2, 0, 2);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 5);

    // first will increment to trigger state, but it's not measured - second is
    ram[0] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 1, 0, 5);
    assert_hit_count(&trigger, 2, 0, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 5);

    // first is measured and will trigger
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 1, 0, 5);
    assert_hit_count(&trigger, 2, 0, 2);
    assert_eq!(trigger.measured_value, 5);
    assert_eq!(trigger.measured_target, 5);
}

#[test]
fn test_measured_if_multiple_measured_if() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(5, byte(2) == 52), when=byte(0)=1 && byte(1)==1)
    let mut trigger = assert_parse_trigger("M:0xH0002=52(5)_Q:0xH0000=1_Q:0xH0001=1");

    // first condition is true - hit count should be incremented, but not measured
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 5);

    // second condition is true - hit count still incremented, but not measured because of third condition
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 2);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 5);

    // third condition is true, measured should be measured
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 5);

    // second condition no longer true, measured ignored
    ram[0] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 4);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 5);

    // hit target met, but not measured
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 5);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 5);

    // hit target met, but not measured
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 0, 5);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 5);

    // second condition true, measured should be measured, trigger will fire
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 0, 5);
    assert_eq!(trigger.measured_value, 5);
    assert_eq!(trigger.measured_target, 5);
}

#[test]
fn test_measured_if_while_paused() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // measured(repeated(3, byte(2) == 52), when=byte(0)==1) && unless(byte(1) == 1)
    // NOTE: this test also verifies the behavior when the MeasuredIf is first
    let mut trigger = assert_parse_trigger("Q:0xH0000=1_M:0xH0002=52(3)_P:0xH0001=1");

    // condition is true - hit count should be incremented, but not measured
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 3);

    // paused - hit count should not be incremented
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_eq!(trigger.measured_value, 0);

    // paused - but measured - measured_value is not updated when paused
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_eq!(trigger.measured_value, 0);

    // unpaused - hit count should be incremented and measured value captured
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 2);
    assert_eq!(trigger.measured_value, 2);

    // paused - hit count should not be incremented, and last hit count should be measured
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 2);
    assert_eq!(trigger.measured_value, 2);

    // paused but not measured - pause will prevent evaluation of MeasuredIf, so measured retained
    ram[0] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 2);
    assert_eq!(trigger.measured_value, 2);
}

#[test]
fn test_measured_trigger() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // never(byte(0) != 0) && trigger_when(measured(repeated(3, byte(2) == 52)))
    let mut trigger = assert_parse_trigger("R:0xH0000!=0SM:0xH0002=52(3)ST:0=1");
    assert!(!trigger.measured_as_percent);

    // condition is true - hit count should be incremented, and trigger shown
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // core condition is false - trigger should not be shown and hit count reset
    ram[0] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Reset);
    assert_hit_count(&trigger, 1, 0, 0);
    assert_eq!(trigger.measured_value, 0);
    assert_eq!(trigger.measured_target, 3);

    // core condition is true again - hit count should be incremented, and trigger shown
    ram[0] = 0;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);
    assert_hit_count(&trigger, 1, 0, 1);
    assert_eq!(trigger.measured_value, 1);
    assert_eq!(trigger.measured_target, 3);

    // increment hit count
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);
    assert_hit_count(&trigger, 1, 0, 2);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 3);

    // trigger
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Triggered);
    assert_hit_count(&trigger, 1, 0, 3);
    assert_eq!(trigger.measured_value, 3);
    assert_eq!(trigger.measured_target, 3);
}

#[test]
fn test_resetnextif_trigger() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // ResetNextIf byte(0x0002)=1
    //             byte(0x0001)=1 (1)
    // Trigger     byte(0x0003)=0
    //
    let mut trigger = assert_parse_trigger("Z:0xH0002=1_0xH0001=1.1._T:0xH0003=0");

    // both conditions false
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.state, State::Active);

    // second condition true
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.state, State::Primed);

    // second condition not true
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.state, State::Primed);

    // second condition true
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.state, State::Primed);

    // first condition true
    ram[2] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.state, State::Active);

    // first condition not true
    ram[2] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.state, State::Primed);

    // second condition not true
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.state, State::Primed);

    // first condition true
    ram[2] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.state, State::Active);

    // first condition not true
    ram[2] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_eq!(trigger.state, State::Active);
}

#[test]
fn test_evaluate_trigger_inactive() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("0xH0001=18_0xH0002<=52_R:0xL0004=4");
    trigger.state = State::Inactive;

    // Inactive is a permanent state - trigger is initially true
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);
    ram[2] = 24;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);

    // Trigger no longer true, still inactive
    ram[1] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);

    // hits should not be tallied when inactive
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 0, 1, 0);

    // memrefs should be updated while inactive
    assert_eq!(memref_value(&trigger, &trigger_get_cond(&trigger, 0, 1).operand1).value, 24);
    assert!(!memref_value(&trigger, &trigger_get_cond(&trigger, 0, 1).operand1).changed);
    assert_eq!(memref_value(&trigger, &trigger_get_cond(&trigger, 0, 1).operand1).prior, 52);

    // reset should be ignored while inactive
    ram[4] = 4;
    trigger_get_cond_mut(&mut trigger, 0, 0).current_hits = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);
    assert_hit_count(&trigger, 0, 0, 1);
}

#[test]
fn test_evaluate_trigger_waiting() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x18, 0xAB, 0x09];

    let mut trigger = assert_parse_trigger("0xH0001=18_0xH0002<=52_R:0xL0004=4");
    trigger.state = State::Waiting;

    // trigger is ready to fire, but won't as long as its waiting
    // prevents triggers from uninitialized memory
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Waiting);
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Waiting);
    ram[2] = 16;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Waiting);

    // waiting trigger should not tally hits
    assert!(!trigger.has_hits);

    // ResetIf makes the trigger state false, so the trigger should become active
    ram[4] = 4;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);

    // reset to previous state
    trigger.state = State::Waiting;
    ram[4] = 9;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Waiting);
    assert!(!trigger.has_hits);

    // trigger is no longer true, proceed to active state
    ram[1] = 5;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);
    assert!(trigger.has_hits);
    assert_hit_count(&trigger, 0, 0, 0);
    assert_hit_count(&trigger, 0, 1, 1);
}

#[test]
fn test_evaluate_trigger_reset() {
    let mut ram: Vec<u8> = vec![0x00, 0x05, 0x10, 0xAB, 0x09];

    let mut trigger = assert_parse_trigger("0xH0001=18_0xH0002<=52_R:0xL0004=4");
    trigger.state = State::Active;

    // generate a hit count
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);
    assert!(trigger.has_hits);

    // ResetIf that resets hits returns RESET, but doesn't change the state
    ram[4] = 4;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Reset);
    assert_eq!(trigger.state, State::Active);
    assert!(!trigger.has_hits);

    // ResetIf that doesn't resets hits doesn't return RESET
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);
    assert_eq!(trigger.state, State::Active);
    assert!(!trigger.has_hits);
}

#[test]
fn test_evaluate_trigger_reset_next() {
    let mut ram: Vec<u8> = vec![0x00, 0x05, 0x10, 0xAB, 0x09];

    let mut trigger = assert_parse_trigger("Z:0xL0004=4_0xH0001=5.2._0xH0003=3");
    trigger.state = State::Active;

    // generate a hit count
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);
    assert!(trigger.has_hits);

    // ResetNext that resets hits returns RESET, but doesn't change the state
    ram[4] = 4;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Reset);
    assert_eq!(trigger.state, State::Active);
    assert!(trigger.has_hits); // ResetNext will have a hit

    // ResetNext that doesn't resets hits doesn't return RESET
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);
    assert_eq!(trigger.state, State::Active);
    assert!(trigger.has_hits); // ResetNext will have a hit

    // Secondary hit should still be tallied, ResetNext that doesn't reset hits doesn't return RESET
    ram[3] = 3;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);
    assert_eq!(trigger.state, State::Active);
    assert!(trigger.has_hits);

    // ResetNext no longer true, tally hit
    ram[4] = 5;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);
    assert_eq!(trigger.state, State::Active);
    assert!(trigger.has_hits);

    // ResetNext that resets hits returns RESET, but doesn't reset the secondary hits
    ram[4] = 4;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Reset);
    assert_eq!(trigger.state, State::Active);
    assert!(trigger.has_hits);

    // ResetNext no longer true, tally hit
    ram[4] = 5;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);
    assert_eq!(trigger.state, State::Active);
    assert!(trigger.has_hits);

    // tally second hit to trigger
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Triggered);
}

#[test]
fn test_evaluate_trigger_triggered() {
    let mut ram: Vec<u8> = vec![0x00, 0x05, 0x10, 0xAB, 0x09];

    let mut trigger = assert_parse_trigger("0xH0001=18_0xH0002<=52_R:0xL0004=4");
    trigger.state = State::Active;

    // transition to TRIGGERED
    ram[1] = 18;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Triggered);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 0, 1, 1);

    // triggered trigger remains triggered, but returns INACTIVE and does not increment hit counts
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);
    assert_eq!(trigger.state, State::Triggered);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 0, 1, 1);

    // triggered trigger remains triggered when no longer true
    ram[1] = 5;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);
    assert_eq!(trigger.state, State::Triggered);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 0, 1, 1);

    // triggered trigger does not update deltas
    assert_eq!(memref_value(&trigger, &trigger_get_cond(&trigger, 0, 0).operand1).value, 18);
    assert!(memref_value(&trigger, &trigger_get_cond(&trigger, 0, 0).operand1).changed);
}

#[test]
fn test_evaluate_trigger_paused() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("0xH0001=18_0xH0003=171_P:0xH0002=1SR:0xH0004=4");

    // INACTIVE is a permanent state - trigger is initially true
    trigger.state = State::Inactive;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);

    // PauseIf is ignored when INACTIVE
    ram[2] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);

    // unpause, switch to WAITING, ready to trigger, so will stay WAITING
    ram[2] = 2;
    trigger.state = State::Waiting;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Waiting);

    // PauseIf makes the evaluation false, so will transition to ACTIVE, but PAUSED
    ram[2] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Paused);
    assert!(trigger.has_hits); // the PauseIf has a hit
    assert_hit_count(&trigger, 0, 0, 0);

    // hitcounts will update when unpaused; adjust memory so trigger is no longer true
    ram[2] = 2;
    ram[3] = 99;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);
    assert!(trigger.has_hits);
    assert_hit_count(&trigger, 0, 0, 1);

    // hitcounts should remain while paused
    ram[2] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Paused);
    assert!(trigger.has_hits);
    assert_hit_count(&trigger, 0, 0, 1);

    // ResetIf while paused should notify, but not change state
    ram[4] = 4;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Reset);
    assert_eq!(trigger.state, State::Paused);
    assert!(!trigger.has_hits);
    assert_hit_count(&trigger, 0, 0, 0);

    // ResetIf without hitcounts should return current state
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Paused);

    // trigger while paused is ignored
    ram[4] = 0;
    ram[3] = 171;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Paused);

    // trigger should file when unpaused
    ram[2] = 2;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Triggered);

    // triggered trigger ignore pause
    ram[2] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);
    assert_eq!(trigger.state, State::Triggered);
}

#[test]
fn test_evaluate_trigger_primed() {
    let mut ram: Vec<u8> = vec![0x00, 0x01, 0x00, 0x01, 0x00];

    let mut trigger = assert_parse_trigger("0xH0000=1_T:0xH0001=1_0xH0002=1_T:0xH0003=1_0xH0004=1");
    trigger.state = State::Active;

    // T (trigger) conditions are true, but nothing else
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);

    // one non-trigger condition is still false
    ram[2] = 1; ram[0] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);

    // all non-trigger conditions are true, one trigger condition is not true
    ram[1] = 0; ram[4] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);

    // non-trigger condition is false again
    ram[0] = 0;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);

    // all conditions are true
    ram[1] = 1; ram[0] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Triggered);

    // one non-trigger condition is false
    ram[3] = 0;
    trigger.state = State::Active;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);

    // all conditions are true
    ram[3] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Triggered);
}

#[test]
fn test_evaluate_trigger_primed_in_alts() {
    let mut ram: Vec<u8> = vec![0x01, 0x00, 0x00, 0x00, 0x00];

    let mut trigger = assert_parse_trigger("0xH0000=1ST:0xH0001=1_0xH0002=1ST:0xH0003=1_0xH0004=1");
    trigger.state = State::Active;

    // core is true, but neither alt is primed
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);

    // both alts primed
    ram[4] = 1; ram[2] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);

    // only second alt is primed
    ram[4] = 0;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);

    // neither alt is primed
    ram[2] = 0;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);

    // both alts primed
    ram[4] = 1; ram[2] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);

    // alt 2 is true
    ram[3] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Triggered);
}

#[test]
fn test_evaluate_trigger_primed_one_alt() {
    let mut ram: Vec<u8> = vec![0x00, 0x00, 0x00, 0x00, 0x00];

    let mut trigger = assert_parse_trigger("0xH0000=1ST:0xH0001=1S0xH0002=1");
    trigger.state = State::Active;

    // core must be true for trigger to be primed
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);

    // second alt is true, but core is not
    ram[2] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);

    // first alt is true, but core is not
    ram[2] = 0; ram[1] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);

    // only core is true, first alt is marked as Trigger, eligible to fire
    ram[1] = 0; ram[0] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);

    // alt is true
    ram[1] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Triggered);
}

#[test]
fn test_evaluate_trigger_disabled() {
    let ram: Vec<u8> = vec![0x00, 0x00, 0x00, 0x00, 0x00];

    let mut trigger = assert_parse_trigger("0xH0000=1ST:0xH0001=1S0xH0002=1");
    trigger.state = State::Disabled;

    // state stays DISABLED, but evaluate returns INACTIVE
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Inactive);
    assert_eq!(trigger.state, State::Disabled);
}

#[test]
fn test_evaluate_trigger_chained_resetnextif() {
    let mut ram: Vec<u8> = vec![0x00, 0x00, 0x00, 0x00, 0x00];

    // once(byte(4)==1 && never(repeated(2, byte(3)==1 && never(byte(1)==1 || byte(2)==1))) && trigger_when(byte(0)==1)
    let mut trigger = assert_parse_trigger("O:0xH0001=1_Z:0xH0002=1_Z:0xH0003=1.2._0xH0004=1.1._T:0xH0000=1");
    trigger.state = State::Active;

    // nothing is true
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Active);
    assert_hit_count(&trigger, 0, 0, 0); // OrNext      0x0001 == 1
    assert_hit_count(&trigger, 0, 1, 0); // ResetNextIf 0x0002 == 1
    assert_hit_count(&trigger, 0, 2, 0); // ResetNextIf 0x0003 == 1 (2)
    assert_hit_count(&trigger, 0, 3, 0); // 0x0004 == 1 (1)
    assert_hit_count(&trigger, 0, 4, 0); // Trigger     0x0000 == 1

    // non-trigger condition is true
    ram[4] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);
    assert_hit_count(&trigger, 0, 3, 1);

    // second ResetNextIf is true
    ram[3] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);
    assert_hit_count(&trigger, 0, 2, 1);
    assert_hit_count(&trigger, 0, 3, 1);

    // OrNext resets second ResetNextIf
    ram[1] = 1;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Reset); // result is RESET
    assert_eq!(trigger.state, State::Primed);                    // state is PRIMED
    assert_hit_count(&trigger, 0, 0, 1); // OrNext tallies a hit of its own
    assert_hit_count(&trigger, 0, 1, 1); // ResetNextIf gets a hit from the OrNext
    assert_hit_count(&trigger, 0, 2, 0); // hit is reset by the ResetNextIf
    assert_hit_count(&trigger, 0, 3, 1); // hit is not affected by the reset ResetNextIf

    // OrNext no longer true
    ram[1] = 0;
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Primed);
    assert_eq!(trigger.state, State::Primed);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_hit_count(&trigger, 0, 2, 1);
    assert_hit_count(&trigger, 0, 3, 1);

    // second ResetNextIf fires
    assert_eq!(evaluate_trigger(&mut trigger, &ram), State::Reset);
    assert_eq!(trigger.state, State::Active);
    assert_hit_count(&trigger, 0, 0, 1);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_hit_count(&trigger, 0, 2, 2);
    assert_hit_count(&trigger, 0, 3, 0);
}

#[test]
fn test_prev_prior_share_memref() {
    let trigger = assert_parse_trigger("0xH0001=d0xH0001_0xH0001!=p0xH0001");

    let memrefs = trigger.memrefs.as_ref().expect("memrefs");
    assert_eq!(memrefs.direct.len(), 1);
    assert_eq!(memrefs.direct[0].address, 1);
    assert_eq!(memrefs.direct[0].value.size, Size::Bits8);

    assert_eq!(trigger_get_cond(&trigger, 0, 0).operand1.kind, OperandType::Address);
    assert_eq!(trigger_get_cond(&trigger, 0, 0).operand2.kind, OperandType::Delta);
    assert_eq!(trigger_get_cond(&trigger, 0, 1).operand1.kind, OperandType::Address);
    assert_eq!(trigger_get_cond(&trigger, 0, 1).operand2.kind, OperandType::Prior);
}

#[test]
fn test_bit_lookups_share_memref() {
    let trigger = assert_parse_trigger("0xM0001=1_0xN0x0001=0_0xO0x0001=1");

    let memrefs = trigger.memrefs.as_ref().expect("memrefs");
    assert_eq!(memrefs.direct.len(), 1);
    assert_eq!(memrefs.direct[0].address, 1);
    assert_eq!(memrefs.direct[0].value.size, Size::Bits8);

    assert_eq!(trigger_get_cond(&trigger, 0, 0).operand1.size, Size::Bit0);
    assert_eq!(trigger_get_cond(&trigger, 0, 1).operand1.size, Size::Bit1);
    assert_eq!(trigger_get_cond(&trigger, 0, 2).operand1.size, Size::Bit2);
}

#[test]
fn test_bitcount_shares_memref() {
    let trigger = assert_parse_trigger("0xH0001>5_0xK0001!=3");

    let memrefs = trigger.memrefs.as_ref().expect("memrefs");
    assert_eq!(memrefs.direct.len(), 1);
    assert_eq!(memrefs.direct[0].address, 1);
    assert_eq!(memrefs.direct[0].value.size, Size::Bits8);

    assert_eq!(trigger_get_cond(&trigger, 0, 0).operand1.kind, OperandType::Address);
    assert_eq!(trigger_get_cond(&trigger, 0, 0).operand1.size, Size::Bits8);
    assert_eq!(trigger_get_cond(&trigger, 0, 1).operand1.kind, OperandType::Address);
    assert_eq!(trigger_get_cond(&trigger, 0, 1).operand1.size, Size::BitCount);
}

#[test]
fn test_large_memref_not_shared() {
    let trigger = assert_parse_trigger("0xH1234=1_0xX1234>d0xX1234");

    let memrefs = trigger.memrefs.as_ref().expect("memrefs");

    // this could be shared, but isn't currently
    assert_eq!(memrefs.direct.len(), 2);
    assert_eq!(memrefs.direct[0].address, 0x1234);
    assert_eq!(memrefs.direct[0].value.size, Size::Bits8);

    assert_eq!(memrefs.direct[1].address, 0x1234);
    assert_eq!(memrefs.direct[1].value.size, Size::Bits32);
}

#[test]
fn test_remember_recall() {
    let ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("K:1_{recall}=1(3)");

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);

    // condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 2);

    // condition is true - hit count should be incremented to reach target
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 1, 3);

    // condition is true - target previously met
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 1, 3);
}

#[test]
fn test_remember_recall_separate_accumulator_per_group() {
    let ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("K:1_{recall}=1.3.S{recall}=1.3.SK:1_K:{recall}*2_{recall}=2.5.");

    // core group condition is true - hit count should be incremented
    // alt1 group condition is false since it's a different recall accumulator
    // alt2 group condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);
    assert_hit_count(&trigger, 1, 0, 0);
    assert_hit_count(&trigger, 2, 2, 1);

    // core group condition is true - hit count should be incremented
    // alt group condition is false since it's a different recall accumulator
    // alt2 group condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 2);
    assert_hit_count(&trigger, 1, 0, 0);
    assert_hit_count(&trigger, 2, 2, 2);

    // core group condition is true - hit count should be incremented to reach target
    // alt group condition is false since it's a different recall accumulator
    // alt2 group condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 3);
    assert_hit_count(&trigger, 1, 0, 0);
    assert_hit_count(&trigger, 2, 2, 3);

    // core group condition is true - target previously met
    // alt group condition is false since it's a different recall accumulator
    // alt2 group condition is true - hit count should be incremented
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 3);
    assert_hit_count(&trigger, 1, 0, 0);
    assert_hit_count(&trigger, 2, 2, 4);

    // core group condition is true - target previously met
    // alt group condition is false since it's a different recall accumulator
    // alt2 group condition is true - hit count incremented to reach target
    // core + alt2 now satisfied, trigger is true
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 1, 3);
    assert_hit_count(&trigger, 1, 0, 0);
    assert_hit_count(&trigger, 2, 2, 5);
}

#[test]
fn test_remember_recall_separate_accumulator_per_group_complex() {
    let mut ram: Vec<u8> = vec![0; 128];

    let mut trigger = assert_parse_trigger("0=0SK:0x 0002&1023_K:{recall}*2_K:{recall}+4_{recall}=100SK:0x 0004&1023_K:{recall}*2_K:{recall}+4_{recall}=100");

    // $2=0000 & 03FF = 0000 * 2 = 0000 + 4 = 0004 ?= 100 = false
    // $4=0000 & 03FF = 0000 * 2 = 0000 + 4 = 0004 ?= 100 = false
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // $2=0030 & 03FF = 0030 * 2 = 0060 + 4 = 0064 ?= 100 = true
    // $4=0000 & 03FF = 0000 * 2 = 0000 + 4 = 0004 ?= 100 = false
    ram[2] = 0x30;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // $2=0000 & 03FF = 0000 * 2 = 0000 + 4 = 0004 ?= 100 = false
    // $4=0030 & 03FF = 0030 * 2 = 0060 + 4 = 0064 ?= 100 = true
    ram[2] = 0x00;
    ram[4] = 0x30;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // $2=0000 & 03FF = 0000 * 2 = 0000 + 4 = 0004 ?= 100 = false
    // $4=0000 & 03FF = 0000 * 2 = 0000 + 4 = 0004 ?= 100 = false
    ram[4] = 0x00;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
}

#[test]
fn test_remember_recall_use_same_value_multiple() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    ram[0] = 1;
    let mut trigger = assert_parse_trigger("K:5_A:0xH00_C:{recall}=6_B:0xH00_C:{recall}=4_M:0=1.4.");

    // because the recall accumulator can be re-used, both add hits are true and increment hits
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 2, 1);
    assert_hit_count(&trigger, 0, 4, 1);
    assert_eq!(trigger.measured_value, 2);
    assert_eq!(trigger.measured_target, 4);

    // because the recall accumulator can be re-used, both add hits are true and increment hits to reach target
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 2, 2);
    assert_hit_count(&trigger, 0, 4, 2);
    assert_eq!(trigger.measured_value, 4);
    assert_eq!(trigger.measured_target, 4);

    // condition is true - previously met
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 2, 3);
    assert_hit_count(&trigger, 0, 4, 3);
    assert_eq!(trigger.measured_value, 6);
    assert_eq!(trigger.measured_target, 4);
}

#[test]
fn test_remember_recall_in_pause_and_main() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("K:0xH00_{recall}<3.4._K:0xH00*2_{recall}>0xH01_K:0xH00*2_P:{recall}=2");

    // pause checks 0*2=2, not paused. Condition 2 gets hit since recalled value < 3
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);

    ram[0] = 1;
    // pause checks 1*2 = 2, pause active. condition 2 does not get new hit
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);

    ram[0] = 2;
    // pause checks 2*2 = 2, pause inactive. condition 2 dgets hit because < 3
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 2);

    ram[0] = 3;
    // pause checks 2*2 = 2, pause inactive. condition 2 gets no because = 3
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 2);

    ram[0] = 0;
    // pause checks 0*2=2, not paused. Condition 2 gets hit since recalled value < 3
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 3);

    ram[0] = 1;
    // pause checks 1*2 = 2, pause active. condition 2 does not get new hit
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 3);

    ram[0] = 2;
    // pause checks 2*2 = 2, pause inactive. condition 2 dgets hit because < 3, not true because condition 4 untrue
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 4);

    ram[0] = 10;
    // condition is true - hits on condition 2 previously met, no active pause.
    assert_evaluate_trigger(&mut trigger, &ram, 1);
    assert_hit_count(&trigger, 0, 1, 4);
}

#[test]
fn test_remember_recall_in_pause_with_chain() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    let mut trigger = assert_parse_trigger("I:{recall}_I:0xH02_0xH03=10_K:0xH00_P:0=1");

    // ensure recall memrefs point at the remember for the pause chain
    let memrefs = trigger.memrefs.as_ref().unwrap();
    let requirement = trigger.requirement.as_ref().unwrap();
    let condition = requirement.condition(0).unwrap();
    assert_eq!(condition.operand1.kind, OperandType::Recall);
    assert!(condition.operand1.memref.is_some());

    let condition = requirement.condition(1).unwrap();
    let modified = memrefs.modified(condition.operand1.memref.unwrap()).expect("modified memref");
    assert_eq!(modified.parent.kind, OperandType::Recall);
    assert!(modified.parent.memref.is_some());

    // byte(0)=0, remember. byte(0+2)=0x34, byte(0x34+3)=n/a
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    ram[2] = 1;
    // byte(0)=0, remember. byte(0+2)=1, byte(1+3)=0x56
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    ram[4] = 10;
    // byte(0)=0, remember. byte(0+2)=1, byte(1+3)=10
    assert_evaluate_trigger(&mut trigger, &ram, 1);
}

#[test]
fn test_remember_recall_in_addaddress() {
    let mut ram: Vec<u8> = vec![0x02, 0x03, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18];

    // byte(byte(0x0001) + (byte(0x0000) - 1) * 2) == 60
    let mut trigger = assert_parse_trigger("K:0xH0000-1_K:{recall}*2_I:{recall}+0xH0001_0xH0000=60");

    // byte(3 + (2 - 1) * 2) => byte(3+2) => byte(5) == 60
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // condition is true
    ram[5] = 60;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // byte(3 + (3 - 1) * 2) => byte(3+4) => byte(7) == 60
    ram[0] = 3;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // condition is true
    ram[7] = 60;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // byte(0 + (3 - 1) * 2) => byte(0+4) => byte(4) == 60
    ram[1] = 0;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // condition is true
    ram[4] = 60;
    assert_evaluate_trigger(&mut trigger, &ram, 1);
}

#[test]
fn test_remember_recall_self_in_addaddress() {
    let mut ram: Vec<u8> = vec![0x02, 0x03, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18];

    // byte(byte(0x0000) + 1) == 60
    let mut trigger = assert_parse_trigger("K:0xH0000_K:{recall}_I:{recall}_0xH0001=60");

    // byte(2 + 1) => byte(3) == 60
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // condition is true
    ram[3] = 60;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // byte(3 + 1) => byte(4) == 60
    ram[0] = 3;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // condition is true
    ram[4] = 60;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // byte(2 + 1) => byte(3) == 60
    ram[0] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // condition is false
    ram[3] = 9;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
}

#[test]
fn test_remember_in_main_recall_in_pause() {
    let mut ram: Vec<u8> = vec![0x02, 0x03, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18];

    // remember(byte(0) & 15) && always_true() && pauseif({recall} != 0 && byte(1) == 1)
    let mut trigger = assert_parse_trigger("K:0xH0000&15_1=1.6._N:{recall}!=2_P:0xH0001=1");

    // because the remember gets associated to the always_true(), the {recall} in the
    // pauseif will always recall 0

    // always_true is true; {recall} != 2 && 3 == 1; remembered value is 2; 3 != 1 => not paused
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);

    // always_true is true; {recall} != 2 && 1 == 1; remembered value is 2,
    // but it's remembered AFTER the pause is processed, so {recall} != 2 is actually
    // 0 != 2, which is true, so the trigger is paused.
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
    assert_hit_count(&trigger, 0, 1, 1);
}

#[test]
fn test_trailing_andnext() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    //             byte(0x0002)=1
    // AndNext     byte(0x0001)=1   -- ignored as compound condition is incomplete
    //
    let mut trigger = assert_parse_trigger("0xH0002=1_N:0xH0001=1");
    assert!(trigger.requirement.as_ref().unwrap().condition(0).is_some());
    assert!(trigger.requirement.as_ref().unwrap().condition(1).is_some());
    assert!(trigger.requirement.as_ref().unwrap().condition(2).is_none());

    // both conditions false
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // second condition true
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // second condition not true
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // second condition true
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // first condition true
    ram[2] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // first condition not true
    ram[2] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // second condition not true
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // first condition true
    ram[2] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // first condition not true
    ram[2] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
}

#[test]
fn test_trailing_andnext_with_alt() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    //             byte(0x0002)=1
    // AndNext     byte(0x0001)=1   -- ignored as compound condition is incomplete
    //
    let mut trigger = assert_parse_trigger("0xH0002=1_N:0xH0001=1SR:0xH0003=1");
    assert!(trigger.requirement.as_ref().unwrap().condition(0).is_some());
    assert!(trigger.requirement.as_ref().unwrap().condition(1).is_some());
    assert!(trigger.requirement.as_ref().unwrap().condition(2).is_none());
    assert!(trigger.alternatives[0].condition(0).is_some());
    assert!(trigger.alternatives[0].condition(1).is_none());

    // both conditions false
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // second condition true
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // second condition not true
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // second condition true
    ram[1] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // first condition true
    ram[2] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // first condition not true
    ram[2] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // second condition not true
    ram[1] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);

    // first condition true
    ram[2] = 1;
    assert_evaluate_trigger(&mut trigger, &ram, 1);

    // first condition not true
    ram[2] = 2;
    assert_evaluate_trigger(&mut trigger, &ram, 0);
}

