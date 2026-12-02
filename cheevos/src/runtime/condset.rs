//! Groups of conditions (rcheevos's rc_condset.c): the core group or an alt group of an achievement. The
//! conditions are kept in the order they are tested, which is not the definition's: the PauseIfs first (a paused
//! group tests nothing else), then the ResetIfs, those with a hit target, the Measured ones and the rest, each
//! condition that feeds another (AndNext, AddHits...) going with the one it feeds.

use super::condition::{parse_condition, Condition, ConditionType, Oper};
use super::memref::{MemrefId, Memrefs};
use super::operand::{Operand, OperandType};
use super::parse::{Cursor, Parse};
use super::typed_value::{f64_to_u32, TypedValue, ValueType};
use super::Error;

/// What testing a group keeps as it goes, and tells the trigger (rc_eval_state_t).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct EvalState {
    /// The value a Measured condition measured.
    pub measured_value: TypedValue,
    /// The AddHits and SubHits so far.
    pub add_hits: i32,
    /// Every condition is true.
    pub is_true: bool,
    /// Every condition but the Trigger ones is true.
    pub is_primed: bool,
    /// A PauseIf is true.
    pub is_paused: bool,
    /// No MeasuredIf is false.
    pub can_measure: bool,
    /// The measured value is a hit count.
    pub measured_from_hits: bool,
    /// The AndNext before was true (or there was none).
    pub and_next: bool,
    /// The OrNext before was true.
    pub or_next: bool,
    /// The ResetNextIf before was true.
    pub reset_next: bool,
    pub stop_processing: bool,
    /// A hit count is not 0.
    pub has_hits: bool,
    /// A ResetIf is true.
    pub was_reset: bool,
    /// A ResetNextIf reset a hit count.
    pub was_cond_reset: bool,
    /// A false condition may stop the testing; rcheevos's runtime never allows it.
    pub can_short_circuit: bool,
}

/// A group of conditions (rc_condset_t).
#[derive(Clone, Debug, Default)]
pub struct Condset {
    /// The conditions in the order they are tested: the PauseIfs, the ResetIfs, those with a hit target, the
    /// Measured and MeasuredIf ones, the others, then the AddSource, SubSource and AddAddress ones, which are
    /// derived memory references and not tested.
    pub conditions: Vec<Condition>,
    /// The conditions in the definition's order, as indexes into conditions.
    pub order: Vec<usize>,
    pub num_pause_conditions: u16,
    pub num_reset_conditions: u16,
    pub num_hittarget_conditions: u16,
    pub num_measured_conditions: u16,
    pub num_other_conditions: u16,
    pub num_indirect_conditions: u16,
    /// A PauseIf was true when last tested.
    pub is_paused: bool,
}

/// Where a condition goes in its group's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// It feeds the next condition: it goes with the next one that does not.
    Combining,
    Pause,
    Reset,
    HitTarget,
    Measured,
    Other,
    /// A derived memory reference: last, never tested.
    Indirect,
}

fn classify(condition: &Condition) -> Class {
    use ConditionType::*;
    match condition.kind {
        PauseIf => Class::Pause,
        ResetIf => Class::Reset,
        AddAddress | AddSource | SubSource => Class::Indirect,
        AddHits | AndNext | OrNext | Remember | ResetNextIf | SubHits => Class::Combining,
        // tested every frame even without a hit target
        Measured | MeasuredIf => Class::Measured,
        _ if condition.required_hits != 0 => Class::HitTarget,
        _ => Class::Other,
    }
}

impl Condset {
    /// The i'th condition in the definition's order.
    pub fn condition(&self, i: usize) -> Option<&Condition> {
        self.order.get(i).map(|&at| &self.conditions[at])
    }

    pub fn condition_mut(&mut self, i: usize) -> Option<&mut Condition> {
        self.order.get(i).map(|&at| &mut self.conditions[at])
    }

    /// The conditions in the definition's order.
    pub fn in_order(&self) -> impl Iterator<Item = &Condition> {
        self.order.iter().map(|&at| &self.conditions[at])
    }

    /// Zeroes every hit count (rc_reset_condset).
    pub fn reset(&mut self) {
        for condition in &mut self.conditions {
            condition.current_hits = 0;
        }
    }

    /// Whether it is true this frame (rc_test_condset), counting the hits.
    pub(crate) fn test(&mut self, memrefs: &Memrefs, eval: &mut EvalState) -> bool {
        eval.measured_value.kind = ValueType::None;
        eval.add_hits = 0;
        eval.is_true = true;
        eval.is_primed = true;
        eval.is_paused = false;
        eval.can_measure = true;
        eval.measured_from_hits = false;
        eval.and_next = true;
        eval.or_next = false;
        eval.reset_next = false;
        eval.stop_processing = false;

        let mut at = 0;
        let mut section = |count: u16| {
            let range = at..at + count as usize;
            at += count as usize;
            range
        };
        let pause = section(self.num_pause_conditions);
        let reset = section(self.num_reset_conditions);
        let hittarget = section(self.num_hittarget_conditions);
        let measured = section(self.num_measured_conditions);
        let other = section(self.num_other_conditions);
        let conditions = &mut self.conditions;

        if !pause.is_empty() {
            // a true PauseIf stops the group
            test_conditions(&mut conditions[pause], memrefs, eval, true);
            self.is_paused = eval.is_paused;
            if self.is_paused {
                return false;
            }
        }
        if !reset.is_empty() {
            test_conditions(&mut conditions[reset], memrefs, eval, eval.can_short_circuit);
        }
        if !hittarget.is_empty() && !eval.was_reset {
            // counted every frame, unless they are about to be reset
            test_conditions(&mut conditions[hittarget], memrefs, eval, false);
        }
        if !measured.is_empty() {
            // zeroed before being tested, so that MeasuredIf and the measured value are right (a ResetIf in a later
            // alt group is not tested yet: rcheevos accepts that)
            if eval.was_reset {
                for condition in &mut conditions[measured.clone()] {
                    condition.current_hits = 0;
                }
            }
            // the measured value is needed every frame, even if the hits are about to be reset
            test_conditions(&mut conditions[measured], memrefs, eval, false);
            if eval.measured_value.kind != ValueType::None
                && (!eval.can_measure || (eval.measured_from_hits && eval.was_reset))
            {
                eval.measured_value = TypedValue::unsigned(0);
            }
        }
        if !other.is_empty() {
            // the rest only matter if the group can be true, unless nothing may be skipped
            if eval.is_true || (!eval.can_short_circuit && !eval.was_reset) {
                test_conditions(&mut conditions[other], memrefs, eval, eval.can_short_circuit);
            }
        }
        eval.is_true
    }
}

/// Tests conditions in order (rc_test_condset_internal).
fn test_conditions(conditions: &mut [Condition], memrefs: &Memrefs, eval: &mut EvalState, can_short_circuit: bool) {
    use ConditionType::*;
    for condition in conditions {
        match condition.kind {
            Standard => evaluate_standard(condition, memrefs, eval),
            PauseIf => {
                let valid = evaluate_condition(condition, memrefs, eval);
                if valid {
                    // a paused group is not true, and nothing more of it is tested
                    eval.is_paused = true;
                    eval.is_true = false;
                    eval.is_primed = false;
                    eval.stop_processing = true;
                } else if condition.required_hits == 0 {
                    // false without a hit target: its hits say it did not match
                    condition.current_hits = 0;
                }
            }
            ResetIf => {
                if evaluate_condition(condition, memrefs, eval) {
                    // it reset the hits (bit 0 stays as it was)
                    condition.is_true |= 0x02;
                    eval.is_true = false;
                    eval.is_primed = false;
                    eval.was_reset = true;
                    eval.stop_processing = true;
                }
            }
            Trigger => eval.is_true &= evaluate_condition(condition, memrefs, eval),
            Measured => {
                if condition.required_hits == 0 {
                    // the value of its first operand
                    evaluate_standard(condition, memrefs, eval);
                    eval.measured_value = condition.operand1.evaluate(memrefs);
                    eval.measured_from_hits = false;
                } else {
                    // its hits, with the AddHits'
                    let _ = evaluate_condition_no_add_hits(condition, memrefs, eval);
                    let total_hits = evaluate_total_hits(condition, eval);
                    let valid = total_hits >= condition.required_hits;
                    eval.is_true &= valid;
                    eval.is_primed &= valid;
                    eval.measured_value = TypedValue::unsigned(total_hits);
                    eval.measured_from_hits = true;
                    eval.reset_next = false;
                }
            }
            MeasuredIf => {
                let valid = evaluate_condition(condition, memrefs, eval);
                eval.is_true &= valid;
                eval.is_primed &= valid;
                eval.can_measure &= valid;
            }
            // derived memory references
            AddSource | SubSource | AddAddress | Remember => {}
            AddHits | SubHits => {
                let _ = evaluate_condition_no_add_hits(condition, memrefs, eval);
                let hits = condition.current_hits as i32;
                eval.add_hits = if condition.kind == AddHits {
                    eval.add_hits.wrapping_add(hits)
                } else {
                    eval.add_hits.wrapping_sub(hits)
                };
                // a ResetNextIf before applied to it, not to what comes after
                eval.reset_next = false;
            }
            ResetNextIf => eval.reset_next = evaluate_condition_no_add_hits(condition, memrefs, eval),
            AndNext => eval.and_next = evaluate_condition_no_add_hits(condition, memrefs, eval),
            OrNext => eval.or_next = evaluate_condition_no_add_hits(condition, memrefs, eval),
        }
        if eval.stop_processing && can_short_circuit {
            break;
        }
    }
}

/// Whether a condition is true, counting its hit (rc_condset_evaluate_condition_no_add_hits): a ResetNextIf
/// before zeroes them and makes it false, an AndNext or OrNext before joins it; with a hit target it is true once
/// the hits reach it.
fn evaluate_condition_no_add_hits(condition: &mut Condition, memrefs: &Memrefs, eval: &mut EvalState) -> bool {
    let mut valid = condition.test(memrefs);
    condition.is_true = valid as u8;
    if eval.reset_next {
        eval.was_cond_reset |= condition.current_hits != 0;
        condition.current_hits = 0;
        valid = false;
    } else {
        valid &= eval.and_next;
        valid |= eval.or_next;
        if valid {
            eval.has_hits = true;
            if condition.required_hits == 0 {
                condition.current_hits = condition.current_hits.wrapping_add(1);
            } else if condition.current_hits < condition.required_hits {
                condition.current_hits += 1;
                valid = condition.current_hits == condition.required_hits;
            }
        } else if condition.current_hits > 0 {
            // true in the past: true now if its target was met
            eval.has_hits = true;
            valid = condition.current_hits == condition.required_hits;
        }
    }
    eval.and_next = true;
    eval.or_next = false;
    valid
}

/// A condition's hits with the AddHits and SubHits before it, not below 0; those of a condition without a
/// target are its own, as AddHits from other frames cannot be told apart (rc_condset_evaluate_total_hits).
fn evaluate_total_hits(condition: &Condition, eval: &mut EvalState) -> u32 {
    let mut total_hits = condition.current_hits;
    if condition.required_hits != 0 {
        let signed_hits = (condition.current_hits as i32).wrapping_add(eval.add_hits);
        total_hits = if signed_hits >= 0 { signed_hits as u32 } else { 0 };
    }
    eval.add_hits = 0;
    total_hits
}

/// Whether a condition is true with the AddHits before it (rc_condset_evaluate_condition).
fn evaluate_condition(condition: &mut Condition, memrefs: &Memrefs, eval: &mut EvalState) -> bool {
    let mut valid = evaluate_condition_no_add_hits(condition, memrefs, eval);
    if eval.add_hits != 0 && condition.required_hits != 0 {
        valid = evaluate_total_hits(condition, eval) >= condition.required_hits;
    }
    eval.reset_next = false;
    valid
}

fn evaluate_standard(condition: &mut Condition, memrefs: &Memrefs, eval: &mut EvalState) {
    let valid = evaluate_condition(condition, memrefs, eval);
    eval.is_true &= valid;
    eval.is_primed &= valid;
    if !valid && eval.can_short_circuit {
        eval.stop_processing = true;
    }
}

/// A group of a definition (rc_parse_condset), up to the S of the next group or the end; an empty one where a
/// group has no conditions.
pub(crate) fn parse_condset(text: &mut Cursor, parse: &mut Parse) -> Result<Condset, Error> {
    use ConditionType::*;
    if matches!(text.peek(), b'S' | b's' | 0) {
        // an empty group: the editor allows it
        return Ok(Condset::default());
    }

    // rcheevos reads the whole group once to lay it out, so a syntax error anywhere in it is found before what
    // is checked below
    {
        let mut scratch = Memrefs::default();
        let mut first = Parse::new(&mut scratch);
        first.ignore_non_parse_errors = parse.ignore_non_parse_errors;
        let mut aux = *text;
        loop {
            parse_condition(&mut aux, &mut first)?;
            let separator = aux.peek();
            aux.pos += 1;
            if separator != b'_' {
                break;
            }
        }
    }

    // nothing unfinished from other groups, and a fresh Remember
    parse.addsource_oper = Oper::None;
    parse.addsource_parent.kind = OperandType::None;
    parse.indirect_parent.kind = OperandType::None;
    parse.remember.kind = OperandType::None;

    let mut parsed = Vec::new();
    let mut measured_target = 0u32;
    loop {
        let mut condition = parse_condition(text, parse)?;
        if condition.oper == Oper::None && !parse.ignore_non_parse_errors {
            match condition.kind {
                // no right side needed: "* 1"
                AddAddress | AddSource | SubSource | Remember => {}
                // nor for a Measured in a value
                Measured if parse.is_value => {}
                _ => return Err(Error::InvalidOperator),
            }
        }
        match condition.kind {
            Measured => {
                if measured_target != 0 {
                    // one Measured a group
                    if !parse.ignore_non_parse_errors {
                        return Err(Error::MultipleMeasured);
                    }
                } else if parse.is_value {
                    measured_target = u32::MAX;
                    if !condition.oper.is_modifying() {
                        // a comparison measured in a value counts its hits
                        condition.required_hits = measured_target;
                    }
                } else if condition.required_hits != 0 {
                    measured_target = condition.required_hits;
                } else if condition.operand2.kind == OperandType::Const {
                    measured_target = condition.operand2.num();
                } else if condition.operand2.kind == OperandType::Fp {
                    measured_target = f64_to_u32(condition.operand2.dbl());
                } else if !parse.ignore_non_parse_errors {
                    return Err(Error::InvalidMeasuredTarget);
                }
                // the groups' Measured must have the same target
                if parse.measured_target != 0
                    && measured_target != parse.measured_target
                    && !parse.ignore_non_parse_errors
                {
                    return Err(Error::MultipleMeasured);
                }
                parse.measured_target = measured_target;
            }
            // not in a value
            Standard | Trigger if parse.is_value && !parse.ignore_non_parse_errors => {
                return Err(Error::InvalidValueFlag);
            }
            _ => {}
        }
        condition.update_parse_state(parse);
        parsed.push(condition);
        if text.peek() != b'_' {
            break;
        }
        text.pos += 1;
    }

    // each condition's place: a combining one goes with the next that is neither combining nor indirect, or with
    // the others when none follows
    let mut classes: Vec<Class> = parsed.iter().map(classify).collect();
    let mut next = Class::Other;
    for class in classes.iter_mut().rev() {
        match *class {
            Class::Combining => *class = next,
            Class::Indirect => {}
            other => next = other,
        }
    }
    let rank = |class: Class| match class {
        Class::Pause => 0,
        Class::Reset => 1,
        Class::HitTarget => 2,
        Class::Measured => 3,
        Class::Other | Class::Combining => 4,
        Class::Indirect => 5,
    };
    let mut tested: Vec<usize> = (0..parsed.len()).collect();
    tested.sort_by_key(|&i| rank(classes[i]));
    let mut condset = Condset { order: vec![0; parsed.len()], ..Condset::default() };
    for (at, &i) in tested.iter().enumerate() {
        condset.order[i] = at;
        condset.conditions.push(parsed[i]);
    }
    let count = |class: Class| classes.iter().filter(|&&c| c == class).count() as u16;
    condset.num_pause_conditions = count(Class::Pause);
    condset.num_reset_conditions = count(Class::Reset);
    condset.num_hittarget_conditions = count(Class::HitTarget);
    condset.num_measured_conditions = count(Class::Measured);
    condset.num_other_conditions = count(Class::Other);
    condset.num_indirect_conditions = count(Class::Indirect);

    if condset.num_pause_conditions > 0 && parse.remember.kind != OperandType::None {
        condset.update_pause_remember(parse.memrefs);
    }
    Ok(condset)
}

impl Condset {
    /// Makes the {recall}s of the PauseIfs recall only what a PauseIf remembered, and those of the other
    /// conditions that found nothing remembered before them recall the last thing a PauseIf remembered
    /// (rc_update_condition_pause_remember): the PauseIfs are tested first.
    fn update_pause_remember(&mut self, memrefs: &mut Memrefs) {
        let pause = self.num_pause_conditions as usize;
        let mut pause_remember: Option<Operand> = None;
        for condition in &mut self.conditions[..pause] {
            if condition.kind == ConditionType::Remember {
                pause_remember = Some(condition.operand1);
            } else if pause_remember.is_none() {
                // a remember from outside the PauseIfs: forgotten
                for operand in [&mut condition.operand1, &mut condition.operand2] {
                    if operand.kind == OperandType::Recall && operand.access.is_memref() {
                        operand.memref = None;
                    }
                }
            }
        }
        let Some(remember) = pause_remember else { return };
        for i in 0..self.order.len() {
            let at = self.order[i];
            let condition = &mut self.conditions[at];
            if at >= pause {
                update_recall_operand(&mut condition.operand1, &remember, memrefs);
                update_recall_operand(&mut condition.operand2, &remember, memrefs);
            }
            // what comes after a Remember has been seen to
            if condition.kind == ConditionType::Remember {
                break;
            }
        }
    }
}

/// Makes a {recall} with nothing remembered recall remember, in the operand or the values it is derived from
/// (rc_condition_update_recall_operand).
fn update_recall_operand(operand: &mut Operand, remember: &Operand, memrefs: &mut Memrefs) {
    if operand.kind == OperandType::Recall {
        if operand.access.is_memref() && operand.memref.is_none() {
            *operand = *remember;
            operand.access = operand.kind;
            operand.kind = OperandType::Recall;
        }
    } else if operand.is_memref()
        && let Some(MemrefId::Modified(i)) = operand.memref
    {
        let i = i as usize;
        let (mut parent, mut modifier) = (memrefs.modified[i].parent, memrefs.modified[i].modifier);
        update_recall_operand(&mut parent, remember, memrefs);
        update_recall_operand(&mut modifier, remember, memrefs);
        memrefs.modified[i].parent = parent;
        memrefs.modified[i].modifier = modifier;
    }
}
