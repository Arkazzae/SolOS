//! A set's achievements judged over the emulated memory after each frame, in Rust after rcheevos's src/runtime
//! (github.com/RetroAchievements/rcheevos, MIT, at 0aea57b): the parser of an achievement's definition (its
//! MemAddr), the memory references every achievement shares, conditions, groups and triggers, and the
//! achievement half of rc_runtime. It does what rcheevos does, to the bit, as an achievement judged differently
//! unlocks wrongly or never; rcheevos's own tests are ported with it (tests/).
//!
//! The game host keeps a Runtime for the game, activates the set's achievements by their definitions, and calls
//! do_frame after every emulated frame with the core's memory; the events say what happened:
//!
//! ```
//! use cheevos::runtime::{EventKind, Runtime};
//!
//! let ram = [0u8, 10, 10];
//! let mut runtime = Runtime::new();
//! runtime.activate(1, "0xH0001=11").unwrap();
//! let mut peek = |address: u32, bytes: u32| {
//!     (0..bytes).map(|i| *ram.get((address + i) as usize).unwrap_or(&0) as u32).rev().fold(0, |v, b| v << 8 | b)
//! };
//! runtime.do_frame(&mut peek, |event| {
//!     if event.kind == EventKind::Triggered {
//!         println!("achievement {} unlocked", event.id);
//!     }
//! });
//! ```
//!
//! A set can be large (one of 489 achievements has some 69 thousand conditions, milliseconds a frame on the Zero 2 W),
//! so a host can judge apart from the game's thread: a Reader reads the frame's memory there, cheaply, and the
//! Runtime judges those Values on another thread, frame by frame in order, with the same result as do_frame.
//!
//! Where C leaves the result to the compiler (a float out of an integer's range made an integer), this does
//! what x86-64 does, which RetroAchievements' emulators and rcheevos's tests run on.

pub mod condition;
pub mod condset;
pub mod memref;
pub mod operand;
pub(crate) mod parse;
pub mod trigger;
pub mod typed_value;

#[cfg(test)]
mod tests;

pub use memref::{Memory, MemrefId, Memrefs, Size};
pub use trigger::{State, Trigger, MEASURED_UNKNOWN};

use condset::EvalState;
use parse::{Cursor, Parse};

/// Why a definition does not parse (rcheevos's RC_* error codes, which code() gives).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidFuncOperand = -1,
    InvalidMemoryOperand = -2,
    InvalidConstOperand = -3,
    InvalidFpOperand = -4,
    InvalidConditionType = -5,
    InvalidOperator = -6,
    InvalidRequiredHits = -7,
    InvalidValueFlag = -20,
    MultipleMeasured = -22,
    InvalidMeasuredTarget = -23,
    InvalidVariableName = -37,
    UnknownVariableName = -38,
}

impl Error {
    pub fn code(self) -> i32 {
        self as i32
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        // rc_error_str's
        let text = match self {
            Error::InvalidFuncOperand => "Invalid function operand",
            Error::InvalidMemoryOperand => "Invalid memory operand",
            Error::InvalidConstOperand => "Invalid constant operand",
            Error::InvalidFpOperand => "Invalid floating-point operand",
            Error::InvalidConditionType => "Invalid condition type",
            Error::InvalidOperator => "Invalid operator",
            Error::InvalidRequiredHits => "Invalid required hits",
            Error::InvalidValueFlag => "Invalid flag in value expression",
            Error::MultipleMeasured => "Multiple measured targets",
            Error::InvalidMeasuredTarget => "Invalid measured target",
            Error::InvalidVariableName => "Invalid variable name",
            Error::UnknownVariableName => "Unknown variable name",
        };
        f.write_str(text)
    }
}

impl std::error::Error for Error {}

/// What happened to an achievement in a frame (RC_RUNTIME_EVENT_ACHIEVEMENT_*).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// It can trigger now, after waiting to be false or being paused.
    Activated,
    Paused,
    /// Its hits were reset.
    Reset,
    /// It unlocked.
    Triggered,
    /// Only its Trigger conditions are not true.
    Primed,
    /// It is no longer primed.
    Unprimed,
    /// It reads memory that does not exist, so it cannot be judged; value is the address.
    Disabled,
    /// Its Measured progress changed; value is the new value, or percentage.
    ProgressUpdated,
}

/// An achievement's event (rc_runtime_event_t).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: EventKind,
    /// The achievement's id.
    pub id: u32,
    pub value: u32,
}

/// An active achievement (rc_runtime_trigger_t).
#[derive(Clone, Debug)]
pub(crate) struct Achievement {
    pub id: u32,
    pub trigger: Trigger,
    /// Its definition, which tells a definition activated again from a changed one (rcheevos keeps its MD5).
    memaddr: String,
    /// The address of a memory reference it reads that turned out invalid, until the next frame disables it.
    pub invalid: Option<u32>,
}

/// What a Reader read in a frame, for Runtime::judge. Default is empty, to fill; one can be used again.
#[derive(Clone, Debug, Default)]
pub struct Values {
    direct: Vec<memref::MemrefValue>,
    modified: Vec<memref::MemrefValue>,
}

/// The reading half of do_frame, apart from a Runtime (Runtime::reader), which its memory references are a copy of.
#[derive(Clone, Debug)]
pub struct Reader {
    memrefs: Memrefs,
}

impl Reader {
    /// Reads a frame's memory into values, as do_frame does first; every frame is to reach Runtime::judge, in order.
    /// An address with no memory reads 0: nothing is disabled here.
    pub fn read(&mut self, memory: &mut dyn Memory, values: &mut Values) {
        self.memrefs.update(memory, None);
        values.direct.clear();
        values.direct.extend(self.memrefs.direct.iter().map(|m| m.value));
        values.modified.clear();
        values.modified.extend(self.memrefs.modified.iter().map(|m| m.memref.value));
    }
}

/// A game's active achievements (the achievement half of rc_runtime_t), sharing their memory references.
#[derive(Clone, Debug, Default)]
pub struct Runtime {
    pub(crate) triggers: Vec<Achievement>,
    pub(crate) memrefs: Memrefs,
}

impl Runtime {
    pub fn new() -> Runtime {
        Runtime::default()
    }

    /// Activates an achievement from its definition (rc_runtime_activate_achievement), waiting: it cannot trigger
    /// before it has been false for a frame. The same definition again only resets it; another one replaces it.
    pub fn activate(&mut self, id: u32, memaddr: &str) -> Result<(), Error> {
        if let Some(i) = self.triggers.iter().position(|a| a.id == id) {
            if self.triggers[i].memaddr == memaddr {
                self.triggers[i].trigger.reset();
                return Ok(());
            }
            self.triggers.swap_remove(i);
        }
        // the memory references it adds go when it does not parse, as rcheevos sizes it before adding any
        let (direct, modified) = (self.memrefs.direct.len(), self.memrefs.modified.len());
        match trigger::parse_trigger(&mut Cursor::new(memaddr), &mut Parse::new(&mut self.memrefs)) {
            Ok(mut trigger) => {
                trigger.reset();
                self.triggers.push(Achievement { id, trigger, memaddr: memaddr.to_owned(), invalid: None });
                Ok(())
            }
            Err(error) => {
                self.memrefs.direct.truncate(direct);
                self.memrefs.modified.truncate(modified);
                Err(error)
            }
        }
    }

    /// Stops testing an achievement (rc_runtime_deactivate_achievement); the last one takes its place. Its memory
    /// references stay, as others may share them.
    pub fn deactivate(&mut self, id: u32) {
        if let Some(i) = self.triggers.iter().position(|a| a.id == id) {
            self.triggers.swap_remove(i);
        }
    }

    /// An active achievement's trigger (rc_runtime_get_achievement).
    pub fn achievement(&self, id: u32) -> Option<&Trigger> {
        self.triggers.iter().find(|a| a.id == id).map(|a| &a.trigger)
    }

    /// An achievement's Measured progress, value and target (rc_runtime_get_achievement_measured): 0 and 0 for one
    /// not being tested or without a Measured condition; None for one not active.
    pub fn measured(&self, id: u32) -> Option<(u32, u32)> {
        let trigger = self.achievement(id)?;
        if !trigger.state.is_active() {
            return Some((0, 0));
        }
        let value = if trigger.measured_value == MEASURED_UNKNOWN { 0 } else { trigger.measured_value };
        Some((value, trigger.measured_target))
    }

    /// An achievement's Measured progress as RetroAchievements shows it (rc_runtime_format_achievement_measured):
    /// "3/10", or "30%", the value no more than the target; empty when there is none.
    pub fn format_measured(&self, id: u32) -> String {
        let Some(trigger) = self.achievement(id) else { return String::new() };
        if trigger.measured_target == 0 || !trigger.state.is_active() {
            return String::new();
        }
        let value = if trigger.measured_value == MEASURED_UNKNOWN { 0 } else { trigger.measured_value };
        let value = value.min(trigger.measured_target);
        if trigger.measured_as_percent {
            format!("{}%", value as u64 * 100 / trigger.measured_target as u64)
        } else {
            format!("{}/{}", value, trigger.measured_target)
        }
    }

    /// Resets every achievement to waiting (the achievement half of rc_runtime_reset), as after the game is reset.
    pub fn reset(&mut self) {
        for achievement in &mut self.triggers {
            achievement.trigger.reset();
        }
    }

    /// Judges the achievements after a frame (the achievement half of rc_runtime_do_frame): reads the memory,
    /// tests each achievement, the last activated first, and tells handler what changed.
    pub fn do_frame(&mut self, memory: &mut dyn Memory, handler: impl FnMut(Event)) {
        let mut invalid = Vec::new();
        self.memrefs.update(memory, Some(&mut invalid));
        for address in invalid {
            self.invalidate_readers(address);
        }
        self.evaluate(handler);
    }

    /// A Reader of the memory references the achievements activated so far read, for judging apart from the game's
    /// thread: activate them all first.
    pub fn reader(&self) -> Reader {
        Reader { memrefs: self.memrefs.clone() }
    }

    /// do_frame with the frame's memory already read by a Reader of this Runtime.
    pub fn judge(&mut self, values: &Values, handler: impl FnMut(Event)) {
        for (memref, value) in self.memrefs.direct.iter_mut().zip(&values.direct) {
            memref.value = *value;
        }
        for (memref, value) in self.memrefs.modified.iter_mut().zip(&values.modified) {
            memref.memref.value = *value;
        }
        self.evaluate(handler);
    }

    /// Tests each achievement over the memory references as they are now, the last activated first.
    fn evaluate(&mut self, mut handler: impl FnMut(Event)) {
        let mut eval = EvalState::default();
        for i in (0..self.triggers.len()).rev() {
            let achievement = &mut self.triggers[i];
            let (id, trigger) = (achievement.id, &mut achievement.trigger);
            let event = |kind: EventKind, value: u32| Event { kind, id, value };
            if let Some(address) = achievement.invalid.take() {
                trigger.state = State::Disabled;
                handler(event(EventKind::Disabled, address));
                continue;
            }

            let old_measured_value = trigger.measured_value;
            let old_state = trigger.state;
            let mut new_state = trigger.evaluate(&self.memrefs, &mut eval);

            // Reset is only told: the trigger's state is what it was
            if new_state == State::Reset {
                handler(event(EventKind::Reset, 0));
                new_state = trigger.state;
            }

            // progress, while it can still trigger
            if trigger.measured_value != old_measured_value
                && old_measured_value != MEASURED_UNKNOWN
                && trigger.measured_target != 0
                && trigger.measured_value <= trigger.measured_target
                && !matches!(new_state, State::Triggered | State::Inactive | State::Waiting)
            {
                if trigger.measured_as_percent {
                    // told only when the percentage changes
                    let percent = |value: u32| (value as u64 * 100 / trigger.measured_target as u64) as u32;
                    let (old_percent, new_percent) = (percent(old_measured_value), percent(trigger.measured_value));
                    if old_percent != new_percent {
                        handler(event(EventKind::ProgressUpdated, new_percent));
                    }
                } else {
                    handler(event(EventKind::ProgressUpdated, trigger.measured_value));
                }
            }

            if new_state == old_state {
                continue;
            }
            if old_state == State::Primed {
                handler(event(EventKind::Unprimed, 0));
            }
            match new_state {
                State::Triggered => handler(event(EventKind::Triggered, 0)),
                State::Paused => handler(event(EventKind::Paused, 0)),
                State::Primed => handler(event(EventKind::Primed, 0)),
                // only from a state that could not trigger
                State::Active if matches!(old_state, State::Waiting | State::Paused) => {
                    handler(event(EventKind::Activated, 0));
                }
                _ => {}
            }
        }
    }

    /// Disables the achievements that read address directly (rc_runtime_invalidate_address), at the next frame.
    pub fn invalidate_address(&mut self, address: u32) {
        self.memrefs.invalidate(address);
        self.invalidate_readers(address);
    }

    /// Marks the achievements reading a memory reference at address to be disabled (rc_runtime_invalidate_memref,
    /// for each one at the address).
    fn invalidate_readers(&mut self, address: u32) {
        for i in 0..self.memrefs.direct.len() {
            if self.memrefs.direct[i].address == address {
                self.invalidate_memref(MemrefId::Direct(i as u32), address);
            }
        }
    }

    fn invalidate_memref(&mut self, id: MemrefId, address: u32) {
        for achievement in &mut self.triggers {
            if achievement.invalid.is_none() && achievement.trigger.contains_memref(id) {
                achievement.invalid = Some(address);
            }
        }
    }

    /// Disables now the achievements that read an address valid says is not (rc_runtime_validate_addresses),
    /// telling handler.
    pub fn validate_addresses(&mut self, mut valid: impl FnMut(u32) -> bool, mut handler: impl FnMut(Event)) {
        let mut num_invalid = 0;
        for i in 0..self.memrefs.direct.len() {
            let address = self.memrefs.direct[i].address;
            if !valid(address) {
                self.memrefs.direct[i].value.kind = typed_value::ValueType::None;
                self.invalidate_memref(MemrefId::Direct(i as u32), address);
                num_invalid += 1;
            }
        }
        if num_invalid == 0 {
            return;
        }
        for achievement in self.triggers.iter_mut().rev() {
            if let Some(address) = achievement.invalid.take() {
                achievement.trigger.state = State::Disabled;
                handler(Event { kind: EventKind::Disabled, id: achievement.id, value: address });
            }
        }
    }
}
