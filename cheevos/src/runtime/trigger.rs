//! Triggers (rcheevos's rc_trigger.c): an achievement's core group and alt groups, true when the core and at least
//! one alt are, with the state an achievement goes through (waiting until it has been false once, active, primed,
//! paused, triggered) and its Measured progress.

use super::condition::{Condition, ConditionType, Oper};
use super::condset::{parse_condset, Condset, EvalState};
use super::memref::{Memory, MemrefId, Memrefs};
use super::operand::Operand;
use super::parse::{Cursor, Parse};
use super::typed_value::{TypedValue, ValueType};
use super::Error;

/// A trigger's state (RC_TRIGGER_STATE_*).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Not being tested.
    #[default]
    Inactive,
    /// Cannot trigger until it has been false for a frame.
    Waiting,
    /// Tested, and may trigger.
    Active,
    /// A PauseIf holds it.
    Paused,
    /// Its hits were reset: only ever returned by a test, never kept.
    Reset,
    Triggered,
    /// Every condition but the Trigger ones is true.
    Primed,
    /// Cannot be tested: it reads memory that does not exist.
    Disabled,
}

impl State {
    /// Whether a trigger in the state is being tested (rc_trigger_state_active).
    pub fn is_active(self) -> bool {
        !matches!(self, State::Disabled | State::Inactive | State::Triggered)
    }
}

/// The measured value before a trigger has been tested (RC_MEASURED_UNKNOWN).
pub const MEASURED_UNKNOWN: u32 = 0xFFFFFFFF;

/// A trigger (rc_trigger_t).
#[derive(Clone, Debug, Default)]
pub struct Trigger {
    /// The core group; None when the definition starts with an alt group.
    pub requirement: Option<Condset>,
    pub alternatives: Vec<Condset>,
    /// The Measured value: a hit count or a memory value, MEASURED_UNKNOWN before it is known.
    pub measured_value: u32,
    /// The Measured target, 0 without a Measured condition.
    pub measured_target: u32,
    pub state: State,
    /// A condition has hits.
    pub has_hits: bool,
    /// The measured value shows as a percentage of its target.
    pub measured_as_percent: bool,
    /// Its own memory references, for a trigger parsed on its own; a runtime's triggers share the runtime's.
    pub memrefs: Option<Memrefs>,
}

/// A trigger of a definition (rc_parse_trigger_internal): its core group, then an alt group after each S. What
/// follows the last group is not looked at.
pub(crate) fn parse_trigger(text: &mut Cursor, parse: &mut Parse) -> Result<Trigger, Error> {
    // nothing from a trigger parsed before
    parse.measured_target = 0;
    parse.has_required_hits = false;
    parse.measured_as_percent = false;

    let mut trigger = Trigger::default();
    let mut aux = *text;
    if !matches!(aux.peek(), b's' | b'S') {
        trigger.requirement = Some(parse_condset(&mut aux, parse)?);
    }
    while matches!(aux.peek(), b's' | b'S') {
        aux.pos += 1;
        trigger.alternatives.push(parse_condset(&mut aux, parse)?);
    }
    text.pos = aux.pos;
    trigger.measured_target = parse.measured_target;
    trigger.measured_value = if parse.measured_target != 0 { MEASURED_UNKNOWN } else { 0 };
    trigger.measured_as_percent = parse.measured_as_percent;
    trigger.state = State::Waiting;
    Ok(trigger)
}

impl Trigger {
    /// A trigger from its definition, with memory references of its own (rc_parse_trigger).
    pub fn parse(memaddr: &str) -> Result<Trigger, Error> {
        let mut memrefs = Memrefs::default();
        let mut trigger = parse_trigger(&mut Cursor::new(memaddr), &mut Parse::new(&mut memrefs))?;
        trigger.memrefs = Some(memrefs);
        Ok(trigger)
    }

    /// The groups, core first.
    pub fn condsets(&self) -> impl Iterator<Item = &Condset> {
        self.requirement.iter().chain(&self.alternatives)
    }

    fn condsets_mut(&mut self) -> impl Iterator<Item = &mut Condset> {
        self.requirement.iter_mut().chain(&mut self.alternatives)
    }

    /// Whether a condition reads the memory reference directly (rc_trigger_contains_memref).
    pub fn contains_memref(&self, id: MemrefId) -> bool {
        let reads = |operand: &Operand| operand.is_memref() && operand.memref == Some(id);
        self.condsets().any(|condset| condset.conditions.iter().any(|c| reads(&c.operand1) || reads(&c.operand2)))
    }

    /// Back to waiting, its hits zeroed and its measured value unknown (rc_reset_trigger).
    pub fn reset(&mut self) {
        self.reset_hitcounts();
        self.state = State::Waiting;
        if self.measured_target != 0 {
            self.measured_value = MEASURED_UNKNOWN;
        }
        self.has_hits = false;
    }

    fn reset_hitcounts(&mut self) {
        for condset in self.condsets_mut() {
            condset.reset();
        }
    }

    /// Reads the memory for this frame and tests a trigger that has its own memory references (rc_test_trigger):
    /// the state it is now, or Reset when hits were reset (the trigger's state is then still what it was), or
    /// Inactive for one that is not being tested.
    pub fn test(&mut self, memory: &mut dyn Memory) -> State {
        if matches!(self.state, State::Triggered | State::Disabled) {
            return State::Inactive;
        }
        let Some(mut memrefs) = self.memrefs.take() else { return State::Inactive };
        // updated even while inactive, so the deltas are right when it becomes active
        memrefs.update(memory, None);
        let state = self.evaluate(&memrefs, &mut EvalState::default());
        self.memrefs = Some(memrefs);
        state
    }

    /// Tests the trigger over memory references read for this frame (rc_test_trigger without its memory update).
    pub(crate) fn evaluate(&mut self, memrefs: &Memrefs, eval: &mut EvalState) -> State {
        if matches!(self.state, State::Triggered | State::Disabled | State::Inactive) {
            return State::Inactive;
        }
        eval.has_hits = false;
        eval.was_reset = false;
        eval.was_cond_reset = false;

        let mut measured_value = TypedValue::default();
        let mut measured_from_hits = false;
        let (mut is_true, mut is_paused, mut is_primed) = (true, false, true);
        if let Some(requirement) = &mut self.requirement {
            is_true = requirement.test(memrefs, eval);
            is_paused = eval.is_paused;
            is_primed = eval.is_primed;
            if eval.measured_value.kind != ValueType::None {
                measured_value = eval.measured_value;
                measured_from_hits = eval.measured_from_hits;
            }
        }
        if !self.alternatives.is_empty() {
            let (mut sub, mut sub_paused, mut sub_primed) = (false, true, false);
            for condset in &mut self.alternatives {
                sub |= condset.test(memrefs, eval);
                sub_paused &= eval.is_paused;
                sub_primed |= eval.is_primed;
                // the greatest measured value of the groups
                let measured = eval.measured_value;
                if measured.kind != ValueType::None
                    && (measured_value.kind == ValueType::None || measured.compare(&measured_value, Oper::Gt))
                {
                    measured_value = eval.measured_value;
                    measured_from_hits = eval.measured_from_hits;
                }
            }
            // the core and an alt must be true; an unpaused core with every alt paused is paused
            is_true &= sub;
            is_primed &= sub_primed;
            is_paused |= sub_paused;
        }

        // a paused trigger keeps its measured value, and so does one whose measuring alt is paused
        if !is_paused && measured_value.kind != ValueType::None {
            measured_value.convert(ValueType::Unsigned);
            self.measured_value = measured_value.bits;
        }

        if eval.was_reset {
            // a measured hit count goes with the hits; one in a paused group did not say it was one
            if measured_from_hits {
                self.measured_value = 0;
            } else if is_paused && self.measured_value != 0 {
                // rc_condset_is_measured_from_hitcount
                let value = self.measured_value;
                let from_hits = |condset: &Condset| {
                    let measured = |c: &Condition| c.kind == ConditionType::Measured && c.required_hits != 0;
                    condset.in_order().any(|c| measured(c) && c.current_hits == value)
                };
                if self.condsets().any(|condset| condset.is_paused && from_hits(condset)) {
                    self.measured_value = 0;
                }
            }
            self.reset_hitcounts();
            // hits cleared: Reset, the state kept
            if self.has_hits {
                self.has_hits = false;
                // not primed while a ResetIf is true
                if self.state == State::Primed {
                    self.state = State::Active;
                }
                return State::Reset;
            }
            eval.has_hits = false;
            is_primed = false;
        } else if is_true {
            // true while waiting: not triggered, and its hits reset
            if self.state == State::Waiting {
                self.reset();
                self.has_hits = false;
                return State::Waiting;
            }
            self.state = State::Triggered;
            return State::Triggered;
        }

        self.has_hits = eval.has_hits;
        self.state = if is_paused {
            State::Paused
        } else if is_primed {
            State::Primed
        } else {
            State::Active
        };
        // a condition's hits reset by a ResetNextIf
        if eval.was_cond_reset {
            return State::Reset;
        }
        self.state
    }
}
