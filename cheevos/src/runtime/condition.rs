//! Conditions (rcheevos's rc_condition.c): a flag, two operands compared or combined, and a hit target. The
//! conditions that build a value for the next one (AddSource, SubSource, AddAddress, Remember) are turned into
//! derived memory references as they are parsed, so the next condition reads the chain's value from one.

use super::memref::{transform, MemrefId, MemrefValue, Memrefs, Size};
use super::operand::{parse_operand, Operand, OperandType};
use super::parse::{Cursor, Parse};
use super::typed_value::{compare, TypedValue};
use super::Error;

/// A condition's flag (RC_CONDITION_*).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConditionType {
    #[default]
    Standard,
    PauseIf,
    ResetIf,
    MeasuredIf,
    Trigger,
    Measured,
    AddSource,
    SubSource,
    AddAddress,
    Remember,
    AddHits,
    SubHits,
    ResetNextIf,
    AndNext,
    OrNext,
}

/// An operator (RC_OPERATOR_*): a comparison, a modifier, or one of the ways a derived memory reference is made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Oper {
    #[default]
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
    Ne,
    None,
    Mult,
    Div,
    And,
    Xor,
    Mod,
    Add,
    Sub,
    /// -parent + modifier: the start of a SubSource chain.
    SubParent,
    /// The accumulated AddSource chain plus the modifier.
    AddAccumulator,
    /// The accumulated chain minus the modifier.
    SubAccumulator,
    /// The memory at parent + modifier: an AddAddress pointer followed.
    IndirectRead,
}

impl Oper {
    /// Whether it modifies a value rather than compares it (rc_operator_is_modifying); none is "* 1".
    pub fn is_modifying(self) -> bool {
        use Oper::*;
        matches!(self, And | Xor | Div | Mult | Mod | Add | Sub | None)
    }
}

/// How a condition is compared (RC_PROCESSING_COMPARE_*): the common cases of a memory reference against a
/// constant, itself last frame or another, read directly, or a result known when parsed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Comparator {
    #[default]
    Default,
    MemrefToConst,
    MemrefToDelta,
    MemrefToMemref,
    DeltaToMemref,
    DeltaToConst,
    MemrefToConstTransformed,
    MemrefToDeltaTransformed,
    MemrefToMemrefTransformed,
    DeltaToMemrefTransformed,
    DeltaToConstTransformed,
    AlwaysTrue,
    AlwaysFalse,
}

/// A condition (rc_condition_t).
#[derive(Clone, Copy, Debug, Default)]
pub struct Condition {
    pub operand1: Operand,
    pub operand2: Operand,
    /// Hits needed for it to be true; 0 for none.
    pub required_hits: u32,
    pub current_hits: u32,
    pub kind: ConditionType,
    pub oper: Oper,
    /// Bit 0: it was true when last tested; bit 1 (a ResetIf only): it reset the hits.
    pub is_true: u8,
    pub optimized_comparator: Comparator,
}

impl Condition {
    /// Whether it feeds the next condition rather than counts on its own (rc_condition_is_combining).
    pub fn is_combining(&self) -> bool {
        use ConditionType::*;
        !matches!(self.kind, Standard | PauseIf | ResetIf | MeasuredIf | Trigger | Measured)
    }

    /// The first operand as the definition gave it (rc_condition_get_real_operand1), not the derived memory
    /// reference parsing put in its place.
    pub fn real_operand1<'a>(&'a self, memrefs: &'a Memrefs) -> &'a Operand {
        let mut operand = &self.operand1;
        if operand.is_combining
            && let Some(combining) = operand.modified_memref(memrefs)
        {
            // previous + current: the current
            operand = &combining.modifier;
        }
        if let Some(modified) = operand.modified_memref(memrefs)
            && modified.modifier_type != Oper::IndirectRead
            && self.oper.is_modifying()
            && self.oper != Oper::None
        {
            // parent * modifier: the modifier is operand2 already
            operand = &modified.parent;
        }
        operand
    }

    /// Whether it is true this frame (rc_test_condition).
    pub fn test(&self, memrefs: &Memrefs) -> bool {
        use Comparator::*;
        let value = |operand: &Operand| *memrefs.value(operand.memref.expect("memory operand"));
        let changed_eq = |oper: Oper| matches!(oper, Oper::Eq | Oper::Ge | Oper::Le);
        let transformed = |bits: u32, size: Size| {
            let mut value = TypedValue::unsigned(bits);
            transform(&mut value, size);
            value.bits
        };
        let delta = |m: &MemrefValue| if m.changed { m.prior } else { m.value };
        match self.optimized_comparator {
            MemrefToConst => compare(value(&self.operand1).value, self.operand2.num(), self.oper),
            DeltaToConst => compare(delta(&value(&self.operand1)), self.operand2.num(), self.oper),
            MemrefToMemref => compare(value(&self.operand1).value, value(&self.operand2).value, self.oper),
            MemrefToDelta | DeltaToMemref => {
                let m = value(&self.operand1);
                if !m.changed {
                    return changed_eq(self.oper);
                }
                let forward = self.optimized_comparator == MemrefToDelta;
                let (a, b) = if forward { (m.value, m.prior) } else { (m.prior, m.value) };
                compare(a, b, self.oper)
            }
            MemrefToConstTransformed => {
                compare(transformed(value(&self.operand1).value, self.operand1.size), self.operand2.num(), self.oper)
            }
            DeltaToConstTransformed => {
                let a = transformed(delta(&value(&self.operand1)), self.operand1.size);
                compare(a, self.operand2.num(), self.oper)
            }
            MemrefToMemrefTransformed => {
                let a = transformed(value(&self.operand1).value, self.operand1.size);
                compare(a, transformed(value(&self.operand2).value, self.operand2.size), self.oper)
            }
            MemrefToDeltaTransformed | DeltaToMemrefTransformed => {
                let m = value(&self.operand1);
                if !m.changed {
                    return changed_eq(self.oper);
                }
                let forward = self.optimized_comparator == MemrefToDeltaTransformed;
                let (a, b) = if forward { (m.value, m.prior) } else { (m.prior, m.value) };
                compare(transformed(a, self.operand1.size), transformed(b, self.operand2.size), self.oper)
            }
            AlwaysTrue => true,
            AlwaysFalse => false,
            Default => {
                let value1 = self.operand1.evaluate(memrefs);
                value1.compare(&self.operand2.evaluate(memrefs), self.oper)
            }
        }
    }

    /// How it can be compared fastest (rc_condition_determine_comparator).
    fn determine_comparator(&self, memrefs: &Memrefs) -> Comparator {
        use Comparator::*;
        use OperandType::{Address, Const, Delta};
        if !matches!(self.oper, Oper::Eq | Oper::Ne | Oper::Lt | Oper::Le | Oper::Gt | Oper::Ge) {
            // not a comparison: rcheevos always took it as true
            return AlwaysTrue;
        }
        let (op1, op2) = (&self.operand1, &self.operand2);
        // an integer read of the memory, not a derived value
        let plain = |op: &Operand| {
            matches!(op.kind, Address | Delta) && op.memref.is_some_and(|id| memrefs.modified(id).is_none())
                && !op.is_float(memrefs)
        };
        if plain(op1) {
            let mut needs_translate = op1.size != memrefs.value(op1.memref.unwrap()).size;
            if op2.kind == Const {
                return match (op1.kind == Address, needs_translate) {
                    (true, true) => MemrefToConstTransformed,
                    (true, false) => MemrefToConst,
                    (false, true) => DeltaToConstTransformed,
                    (false, false) => DeltaToConst,
                };
            } else if plain(op2) {
                let is_same_memref = op1.memref == op2.memref;
                needs_translate |= op2.size != memrefs.value(op2.memref.unwrap()).size;
                if op1.kind == Address {
                    if op2.kind == Address {
                        if is_same_memref && !needs_translate {
                            // a memory reference against itself
                            return if compare(0, 0, self.oper) { AlwaysTrue } else { AlwaysFalse };
                        }
                        return if needs_translate { MemrefToMemrefTransformed } else { MemrefToMemref };
                    }
                    if is_same_memref {
                        // a delta against its own value: whether it changed
                        return if needs_translate { MemrefToDeltaTransformed } else { MemrefToDelta };
                    }
                } else if op2.kind == Address && is_same_memref {
                    return if needs_translate { DeltaToMemrefTransformed } else { DeltaToMemref };
                }
            }
        }
        if op1.kind == Const && op2.kind == Const {
            // constants: a result known now
            return if compare(op1.num(), op2.num(), self.oper) { AlwaysTrue } else { AlwaysFalse };
        }
        Default
    }

    /// Takes the condition into the chains being parsed (rc_condition_update_parse_state): an AddSource, SubSource
    /// or AddAddress extends its chain, a Remember remembers it; any other condition ends the chains, its first
    /// operand becoming the chain's value with its own added.
    pub(crate) fn update_parse_state(&mut self, parse: &mut Parse) {
        // a chain's values take its first element's type; its last element its own:
        // 1 + 1.5 + 1.75 + 1.0 = (float)4.0; 1.0 + 1.5 + 1.75 + 1 = (int)5
        let none = OperandType::None;
        match self.kind {
            ConditionType::AddAddress => {
                // rcheevos compares the operator with RC_OPERAND_NONE, which is RC_OPERATOR_EQ: the same thing,
                // as an AddAddress never has a comparison
                if self.oper != Oper::Eq {
                    let mut parent = parse.indirect_parent;
                    convert_to_operand(self, &mut parent, parse);
                    parse.indirect_parent = parent;
                } else {
                    parse.indirect_parent = self.operand1;
                }
            }
            ConditionType::AddSource => {
                if parse.addsource_parent.kind == none {
                    let mut parent = parse.addsource_parent;
                    convert_to_operand(self, &mut parent, parse);
                    parse.addsource_parent = parent;
                } else {
                    let new_size = chain_size(parse);
                    let mut operand = Operand::none();
                    convert_to_operand(self, &mut operand, parse);
                    operand_addsource(&mut operand, parse, new_size);
                    parse.addsource_parent = operand;
                }
                parse.addsource_oper = Oper::AddAccumulator;
                parse.indirect_parent.kind = none;
            }
            ConditionType::SubSource => {
                if parse.addsource_parent.kind == none {
                    let mut parent = parse.addsource_parent;
                    convert_to_operand(self, &mut parent, parse);
                    parse.addsource_parent = parent;
                    parse.addsource_oper = Oper::SubParent;
                } else {
                    let new_size = chain_size(parse);
                    if parse.addsource_oper == Oper::AddAccumulator && !parse.addsource_parent.is_memref() {
                        // a constant before: made a memory reference by adding zero
                        let parent = parse.addsource_parent;
                        let id = parse.memrefs.alloc_modified(parent.size, &parent, Oper::AddAccumulator,
                                                              &Operand::constant(0));
                        parse.addsource_parent.memref = Some(id);
                        parse.addsource_parent.kind = OperandType::Address;
                    } else if parse.addsource_oper == Oper::SubParent {
                        // a SubSource before as well: zero minus it, then subtract from that
                        let parent = parse.addsource_parent;
                        let zero =
                            if parent.is_float(parse.memrefs) { Operand::float(0.0) } else { Operand::constant(0) };
                        let negate = parse.memrefs.alloc_modified(new_size, &parent, Oper::SubParent, &zero);
                        parse.addsource_parent.memref = Some(negate);
                        parse.addsource_parent.size = zero.size;
                        let MemrefId::Modified(i) = negate else { unreachable!() };
                        match parent.kind {
                            OperandType::Const => {
                                let value = parse.memrefs.modified_value(i as usize, &mut |_, _, _| 0);
                                parse.addsource_parent.set_num(value);
                            }
                            OperandType::Fp => {
                                let value = parse.memrefs.modified_value(i as usize, &mut |_, _, _| 0);
                                parse.addsource_parent.set_dbl(f32::from_bits(value) as f64);
                            }
                            _ => {
                                // not an address, a read of the derived value
                                parse.addsource_parent.kind = OperandType::Address;
                                parse.addsource_parent.access = OperandType::Address;
                            }
                        }
                    }
                    // subtract the condition from the chain, which the next can be added to
                    parse.addsource_oper = Oper::SubAccumulator;
                    let mut operand = Operand::none();
                    convert_to_operand(self, &mut operand, parse);
                    operand_addsource(&mut operand, parse, new_size);
                    parse.addsource_parent = operand;
                    parse.addsource_oper = Oper::AddAccumulator;
                }
                parse.indirect_parent.kind = none;
            }
            ConditionType::Remember => {
                if self.operand1.kind == OperandType::Recall && self.oper == Oper::None
                    && parse.addsource_parent.kind == none && parse.indirect_parent.kind == none
                {
                    // remembering {recall} as it is: nothing to do
                    return;
                }
                let mut operand1 = self.operand1;
                convert_to_operand(self, &mut operand1, parse);
                self.operand1 = operand1;
                if parse.addsource_parent.kind != none {
                    // the type the last element's
                    let size = self.operand1.size;
                    operand_addsource(&mut self.operand1, parse, size);
                    self.operand1.is_combining = true;
                }
                parse.remember = self.operand1;
                parse.addsource_parent.kind = none;
                parse.indirect_parent.kind = none;
            }
            kind => {
                // a Measured in a value may modify its value
                let modifying = self.oper.is_modifying() && self.oper != Oper::None;
                if kind == ConditionType::Measured && parse.is_value && modifying {
                    let mut operand1 = self.operand1;
                    convert_to_operand(self, &mut operand1, parse);
                    self.operand1 = operand1;
                }
                if parse.addsource_parent.kind != none {
                    if parse.addsource_oper == Oper::AddAccumulator {
                        parse.addsource_oper = Oper::Add;
                    }
                    let size = self.operand1.size;
                    operand_addsource(&mut self.operand1, parse, size);
                    self.operand1.is_combining = true;
                    self.optimized_comparator = self.determine_comparator(parse.memrefs);
                }
                parse.addsource_parent.kind = none;
                parse.indirect_parent.kind = none;
            }
        }
    }
}

/// The size a chain's next value takes: its first element's, a float or 32 bits.
fn chain_size(parse: &Parse) -> Size {
    if parse.addsource_parent.is_float(parse.memrefs) { Size::Float } else { Size::Bits32 }
}

/// Makes operand the condition's value with its modifier applied (rc_condition_convert_to_operand): its first
/// operand when it has none, else a derived memory reference of the two. The condition keeps its operator, which
/// whatever measures it ignores.
fn convert_to_operand(condition: &Condition, operand: &mut Operand, parse: &mut Parse) {
    if condition.oper == Oper::None {
        *operand = condition.operand1;
        return;
    }
    let float = condition.operand1.is_float(parse.memrefs) || condition.operand2.is_float(parse.memrefs);
    let new_size = if float { Size::Float } else { Size::Bits32 };
    let id = parse.memrefs.alloc_modified(new_size, &condition.operand1, condition.oper, &condition.operand2);
    operand.memref = Some(id);
    // not an address, a read of the derived value
    operand.kind = OperandType::Address;
    operand.access = OperandType::Address;
    operand.size = new_size;
}

/// Makes operand the AddSource chain with it added (rc_operand_addsource). A chain of deltas (or priors) is the
/// delta of the chain of their values.
fn operand_addsource(operand: &mut Operand, parse: &mut Parse, new_size: Size) {
    let id;
    if matches!(operand.kind, OperandType::Delta | OperandType::Prior) && operand.kind == parse.addsource_parent.kind {
        let mut modifier = *operand;
        modifier.kind = OperandType::Address;
        parse.addsource_parent.kind = OperandType::Address;
        let parent = parse.addsource_parent;
        id = parse.memrefs.alloc_modified(new_size, &parent, parse.addsource_oper, &modifier);
    } else {
        let parent = parse.addsource_parent;
        id = parse.memrefs.alloc_modified(new_size, &parent, parse.addsource_oper, operand);
        // the chain's value now, from the derived memory reference
        operand.kind = OperandType::Address;
        operand.access = OperandType::Address;
    }
    operand.memref = Some(id);
    // an AddSource chain's value is a 32-bit integer, even of floats
    operand.size = Size::Bits32;
}

/// The operator after a condition's first operand (rc_parse_operator); none where a condition may end.
fn parse_operator(text: &mut Cursor) -> Result<Oper, Error> {
    let (oper, len) = match (text.peek(), text.at(1)) {
        (b'=', b'=') => (Oper::Eq, 2),
        (b'=', _) => (Oper::Eq, 1),
        (b'!', b'=') => (Oper::Ne, 2),
        (b'<', b'=') => (Oper::Le, 2),
        (b'<', _) => (Oper::Lt, 1),
        (b'>', b'=') => (Oper::Ge, 2),
        (b'>', _) => (Oper::Gt, 1),
        (b'*', _) => (Oper::Mult, 1),
        (b'/', _) => (Oper::Div, 1),
        (b'&', _) => (Oper::And, 1),
        (b'^', _) => (Oper::Xor, 1),
        (b'%', _) => (Oper::Mod, 1),
        (b'+', _) => (Oper::Add, 1),
        (b'-', _) => (Oper::Sub, 1),
        // the end, the next condition, the next group, the end of a macro, a maximum of values
        (0 | b'_' | b'S' | b')' | b'$', _) => (Oper::None, 0),
        _ => return Err(Error::InvalidOperator),
    };
    text.pos += len;
    Ok(oper)
}

/// A condition of a definition (rc_parse_condition_internal): `flag:operand1 operator operand2 (hits)`.
pub(crate) fn parse_condition(text: &mut Cursor, parse: &mut Parse) -> Result<Condition, Error> {
    use ConditionType::*;
    let mut aux = *text;
    let mut condition = Condition::default();
    let mut can_modify = false;
    if aux.peek() != 0 && aux.at(1) == b':' {
        condition.kind = match aux.peek().to_ascii_lowercase() {
            b'p' => PauseIf,
            b'r' => ResetIf,
            b'a' => AddSource,
            b'b' => SubSource,
            b'c' => AddHits,
            b'd' => SubHits,
            b'n' => AndNext,
            b'o' => OrNext,
            b'm' => Measured,
            b'q' => MeasuredIf,
            b'i' => AddAddress,
            b't' => Trigger,
            b'k' => Remember,
            b'z' => ResetNextIf,
            b'g' => {
                parse.measured_as_percent = true;
                Measured
            }
            _ => return Err(Error::InvalidConditionType),
        };
        can_modify = matches!(condition.kind, AddSource | SubSource | AddAddress | Remember);
        aux.pos += 2;
    }
    condition.operand1 = parse_operand(&mut aux, parse)?;
    condition.oper = parse_operator(&mut aux)?;
    if condition.oper == Oper::None {
        // a condition that does not modify must compare, but a Measured in a value need not
        if !can_modify && condition.kind != Measured && !parse.ignore_non_parse_errors {
            return Err(Error::InvalidOperator);
        }
        // "* 1", and no hits
        condition.operand2 = Operand::constant(1);
        condition.required_hits = 0;
        text.pos = aux.pos;
        return Ok(condition);
    }
    if can_modify && !condition.oper.is_modifying() {
        match condition.kind {
            // a comparison left over from a legacy achievement's earlier flag
            AddSource | SubSource | AddAddress => condition.oper = Oper::None,
            _ if !parse.ignore_non_parse_errors => return Err(Error::InvalidOperator),
            _ => {}
        }
    }
    condition.operand2 = parse_operand(&mut aux, parse)?;
    if condition.oper == Oper::None {
        condition.operand2 = Operand::constant(0);
    }
    let close = match aux.peek() {
        b'(' => Some(b')'),
        b'.' => Some(b'.'),
        _ => None,
    };
    if let Some(close) = close {
        aux.pos += 1;
        let (hits, end) = aux.strtoul(10);
        if end == aux.pos || aux.text.get(end) != Some(&close) {
            return Err(Error::InvalidRequiredHits);
        }
        condition.required_hits = hits as u32;
        if condition.oper == Oper::None {
            condition.required_hits = 0;
        } else {
            parse.has_required_hits = true;
        }
        aux.pos = end + 1;
    }
    condition.optimized_comparator = condition.determine_comparator(parse.memrefs);
    text.pos = aux.pos;
    Ok(condition)
}
