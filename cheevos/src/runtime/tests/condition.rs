//! test_rc_condition.c: conditions parsed, compared (with the comparator chosen for them) and evaluated.

use super::super::condition::{parse_condition, Comparator, Condition, ConditionType, Oper};
use super::super::condset::parse_condset;
use super::super::memref::{Memrefs, Size};
use super::super::operand::{Operand, OperandType};
use super::super::parse::{Cursor, Parse};
use super::super::{Error, Trigger};
use super::{memory, OK};

#[track_caller]
fn assert_operand(operand: &Operand, memrefs: &Memrefs, expected_type: OperandType, expected_size: Size,
                  expected_address: u32) {
    assert_eq!(operand.kind, expected_type);
    match expected_type {
        OperandType::Address | OperandType::Delta | OperandType::Prior => {
            assert_eq!(operand.size, expected_size);
            assert_eq!(memrefs.get(operand.memref.unwrap()).address, expected_address);
        }
        OperandType::Const => assert_eq!(operand.num(), expected_address),
        _ => {}
    }
}

/// rc_parse_condition with a parse state of its own.
#[track_caller]
fn parse(memaddr: &str, memrefs: &mut Memrefs) -> (Condition, usize) {
    let mut text = Cursor::new(memaddr);
    let condition = parse_condition(&mut text, &mut Parse::new(memrefs)).unwrap_or_else(|e| panic!("{memaddr}: {e:?}"));
    (condition, text.pos)
}

#[allow(clippy::too_many_arguments)]
#[track_caller]
fn assert_parse_condition(memaddr: &str, expected_type: ConditionType, expected_left_type: OperandType,
                          expected_left_size: Size, expected_left_value: u32, expected_operator: Oper,
                          expected_right_type: OperandType, expected_right_size: Size, expected_right_value: u32,
                          expected_required_hits: u32) {
    let mut memrefs = Memrefs::default();
    let (condition, _) = parse(memaddr, &mut memrefs);
    assert_eq!(condition.kind, expected_type, "{memaddr}");
    assert_operand(&condition.operand1, &memrefs, expected_left_type, expected_left_size, expected_left_value);
    assert_eq!(condition.oper, expected_operator, "{memaddr}");
    assert_operand(&condition.operand2, &memrefs, expected_right_type, expected_right_size, expected_right_value);
    assert_eq!(condition.required_hits, expected_required_hits, "{memaddr}");
}

#[track_caller]
fn test_parse_condition(memaddr: &str, expected_type: ConditionType, expected_left_type: OperandType,
                        expected_operator: Oper, expected_required_hits: u32) {
    let right = if expected_operator == Oper::None { 0 } else { 8 };
    assert_parse_condition(memaddr, expected_type, expected_left_type, Size::Bits8, 0x1234, expected_operator,
                           OperandType::Const, Size::Bits8, right, expected_required_hits);
}

#[track_caller]
fn test_parse_operands(memaddr: &str, expected_left_type: OperandType, expected_left_size: Size,
                       expected_left_value: u32, expected_right_type: OperandType, expected_right_size: Size,
                       expected_right_value: u32) {
    assert_parse_condition(memaddr, ConditionType::Standard, expected_left_type, expected_left_size,
                           expected_left_value, Oper::Eq, expected_right_type, expected_right_size,
                           expected_right_value, 0);
}

#[track_caller]
fn test_parse_modifier(memaddr: &str, expected_operator: Oper, expected_operand: OperandType,
                       expected_multiplier: impl Into<f64>) {
    let multiplier = expected_multiplier.into() as i32 as u32;
    assert_parse_condition(memaddr, ConditionType::AddSource, OperandType::Address, Size::Bits8, 0x1234,
                           expected_operator, expected_operand, Size::Bits8, multiplier, 0);
}

#[track_caller]
fn test_parse_modifier_shorthand(memaddr: &str, expected_type: ConditionType) {
    assert_parse_condition(memaddr, expected_type, OperandType::Address, Size::Bits8, 0x1234, Oper::None,
                           OperandType::Const, Size::Bits8, 1, 0);
}

#[track_caller]
fn test_parse_condition_error(memaddr: &str, expected_error: impl Into<i32>) {
    // rc_trigger_size: OK is a size
    assert_eq!(Trigger::parse(memaddr).map_or_else(Error::code, |_| OK), expected_error.into(), "{memaddr}");
}

fn evaluate_condition(cond: &Condition, ram: &[u8], memrefs: &mut Memrefs) -> i32 {
    memrefs.update(&mut memory(ram), None);
    cond.test(memrefs) as i32
}

#[track_caller]
fn test_evaluate_condition(memaddr: &str, expected_comparator: Comparator, expected_result: i32) {
    let mut ram: Vec<u8> = vec![0x00, 0x11, 0x34, 0xAB, 0x56];
    let mut memrefs = Memrefs::default();
    let (cond, end) = parse(memaddr, &mut memrefs);
    assert_eq!(end, memaddr.len());

    memrefs.update(&mut memory(&ram), None); // capture delta for ram[1]
    ram[1] = 0x12;

    assert_eq!(cond.optimized_comparator, expected_comparator, "{memaddr}");
    let ret = evaluate_condition(&cond, &ram, &mut memrefs);
    assert_eq!(ret, if expected_result != 0 { 1 } else { 0 }, "{memaddr}");
}

#[track_caller]
fn test_default_comparator(memaddr: &str) {
    let mut memrefs = Memrefs::default();
    let mut text = Cursor::new(memaddr);
    let condset = parse_condset(&mut text, &mut Parse::new(&mut memrefs)).unwrap();
    assert_eq!(text.peek(), 0);

    // expect last condition to have default comparator - that's the point of this test
    let condition = condset.in_order().last().unwrap();
    assert_eq!(condition.optimized_comparator, Comparator::Default, "{memaddr}");
}

#[track_caller]
fn test_evaluate_condition_float(memaddr: &str, expected_result: i32) {
    let ram: Vec<u8> = vec![0x00, 0x00, 0x00, 0x40, 0x83, 0x49, 0x0F, 0xDB]; // FF0=2, FF4=2*pi
    let mut memrefs = Memrefs::default();
    let (cond, end) = parse(memaddr, &mut memrefs);
    assert_eq!(end, memaddr.len());

    let ret = evaluate_condition(&cond, &ram, &mut memrefs);
    assert_eq!(ret, if expected_result != 0 { 1 } else { 0 }, "{memaddr}");
}

#[test]
fn test_parse_condition_cases() {
    // different comparison operators
    test_parse_condition("0xH1234=8", ConditionType::Standard, OperandType::Address, Oper::Eq, 0);
    test_parse_condition("0xH1234==8", ConditionType::Standard, OperandType::Address, Oper::Eq, 0);
    test_parse_condition("0xH1234!=8", ConditionType::Standard, OperandType::Address, Oper::Ne, 0);
    test_parse_condition("0xH1234<8", ConditionType::Standard, OperandType::Address, Oper::Lt, 0);
    test_parse_condition("0xH1234<=8", ConditionType::Standard, OperandType::Address, Oper::Le, 0);
    test_parse_condition("0xH1234>8", ConditionType::Standard, OperandType::Address, Oper::Gt, 0);
    test_parse_condition("0xH1234>=8", ConditionType::Standard, OperandType::Address, Oper::Ge, 0);
    test_parse_condition("0xH1234<8", ConditionType::Standard, OperandType::Address, Oper::Lt, 0);
    // special accessors
    test_parse_condition("d0xH1234=8", ConditionType::Standard, OperandType::Delta, Oper::Eq, 0);
    test_parse_condition("p0xH1234=8", ConditionType::Standard, OperandType::Prior, Oper::Eq, 0);
    // flags
    test_parse_condition("R:0xH1234=8", ConditionType::ResetIf, OperandType::Address, Oper::Eq, 0);
    test_parse_condition("P:0xH1234=8", ConditionType::PauseIf, OperandType::Address, Oper::Eq, 0);
    test_parse_condition("A:0xH1234=8", ConditionType::AddSource, OperandType::Address, Oper::None, 0);
    test_parse_condition("B:0xH1234=8", ConditionType::SubSource, OperandType::Address, Oper::None, 0);
    test_parse_condition("C:0xH1234=8", ConditionType::AddHits, OperandType::Address, Oper::Eq, 0);
    test_parse_condition("D:0xH1234=8", ConditionType::SubHits, OperandType::Address, Oper::Eq, 0);
    test_parse_condition("M:0xH1234=8", ConditionType::Measured, OperandType::Address, Oper::Eq, 0);
    test_parse_condition("G:0xH1234=8", ConditionType::Measured, OperandType::Address, Oper::Eq, 0);
    test_parse_condition("Q:0xH1234=8", ConditionType::MeasuredIf, OperandType::Address, Oper::Eq, 0);
    test_parse_condition("I:0xH1234=8", ConditionType::AddAddress, OperandType::Address, Oper::None, 0);
    test_parse_condition("T:0xH1234=8", ConditionType::Trigger, OperandType::Address, Oper::Eq, 0);
    test_parse_condition("Z:0xH1234=8", ConditionType::ResetNextIf, OperandType::Address, Oper::Eq, 0);
    // modifiers (only valid with some flags, use A:)
    test_parse_condition("A:0xH1234*8", ConditionType::AddSource, OperandType::Address, Oper::Mult, 0);
    test_parse_condition("A:0xH1234/8", ConditionType::AddSource, OperandType::Address, Oper::Div, 0);
    test_parse_condition("A:0xH1234&8", ConditionType::AddSource, OperandType::Address, Oper::And, 0);
    test_parse_condition("A:0xH1234^8", ConditionType::AddSource, OperandType::Address, Oper::Xor, 0);
    test_parse_condition("A:0xH1234%8", ConditionType::AddSource, OperandType::Address, Oper::Mod, 0);
    test_parse_condition("A:0xH1234+8", ConditionType::AddSource, OperandType::Address, Oper::Add, 0);
    test_parse_condition("A:0xH1234-8", ConditionType::AddSource, OperandType::Address, Oper::Sub, 0);
    // hit counts
    test_parse_condition("0xH1234=8(1)", ConditionType::Standard, OperandType::Address, Oper::Eq, 1);
    test_parse_condition("0xH1234=8.1.", ConditionType::Standard, OperandType::Address, Oper::Eq, 1);  // legacy format
    test_parse_condition("0xH1234=8(1000)", ConditionType::Standard, OperandType::Address, Oper::Eq, 1000);
}

#[test]
fn test_parse_modifier_cases() {
    test_parse_modifier("A:0xH1234", Oper::None, OperandType::Const, 1);
    test_parse_modifier("A:0xH1234*1", Oper::Mult, OperandType::Const, 1);
    test_parse_modifier("A:0xH1234*3", Oper::Mult, OperandType::Const, 3);
    test_parse_modifier("A:0xH1234*f0.5", Oper::Mult, OperandType::Fp, 0.5);
    test_parse_modifier("A:0xH1234*f.5", Oper::Mult, OperandType::Fp, 0.5);
    test_parse_modifier("A:0xH1234*-1", Oper::Mult, OperandType::Const, -1);
    test_parse_modifier("A:0xH1234*0xH3456", Oper::Mult, OperandType::Address, 0x3456);
    // legacy serializers would include whatever happened to be in the right side before it was converted to a modifier.
    // they should be ignored
    test_parse_modifier("A:0xH1234=0", Oper::None, OperandType::Const, 0);
    test_parse_modifier("A:0xH1234!=0xH1234", Oper::None, OperandType::Const, 0);
    test_parse_modifier("A:0xH1234=0.60.", Oper::None, OperandType::Const, 0);
    test_parse_modifier("A:0xH1234=0(60)", Oper::None, OperandType::Const, 0);
}

#[test]
fn test_parse_operands_cases() {
    // hex value is interpreted as a 16-bit memory reference
    use OperandType::Address;
    test_parse_operands("0xH1234=0x80", Address, Size::Bits8, 0x1234, Address, Size::Bits16, 0x80);
    test_parse_operands("0xL1234=0xU3456", Address, Size::Low, 0x1234, Address, Size::High, 0x3456);
}

#[test]
fn test_parse_modifier_shorthand_cases() {
    // shorthard for modifier conditions
    test_parse_modifier_shorthand("A:0xH1234", ConditionType::AddSource);
    test_parse_modifier_shorthand("B:0xH1234", ConditionType::SubSource);
    test_parse_modifier_shorthand("I:0xH1234", ConditionType::AddAddress);
}

#[test]
fn test_parse_condition_error_cases() {
    // parse errors
    test_parse_condition_error("0xH1234==0", OK);
    test_parse_condition_error("H0x1234==0", Error::InvalidConstOperand);
    test_parse_condition_error("0x1234", Error::InvalidOperator);
    test_parse_condition_error("C:0x1234", Error::InvalidOperator);  // shorthand only valid on modifier conditions
    test_parse_condition_error("N:0x1234", Error::InvalidOperator);
    test_parse_condition_error("O:0x1234", Error::InvalidOperator);
    test_parse_condition_error("P:0x1234", Error::InvalidOperator);
    test_parse_condition_error("R:0x1234", Error::InvalidOperator);
    test_parse_condition_error("M:0x1234", Error::InvalidOperator);
    test_parse_condition_error("G:0x1234", Error::InvalidOperator);
    test_parse_condition_error("Y:0x1234", Error::InvalidConditionType);
    test_parse_condition_error("0x1234=1.2", Error::InvalidRequiredHits);
    test_parse_condition_error("0.1234==0", Error::InvalidOperator);  // period is assumed to be operator
    test_parse_condition_error("0==0.1234", Error::InvalidRequiredHits);  // period is assumed to be start of hit target, no end marker
}

#[test]
fn test_evaluate_condition_cases() {
    // simple evaluations (ram[1] = 18, delta(ram[1]) = 17, ram[2] = 52, delta(ram[2]) = 52)
    test_evaluate_condition("0xH0001!=0", Comparator::MemrefToConst, 1);
    test_evaluate_condition("0xH0001>0", Comparator::MemrefToConst, 1);
    test_evaluate_condition("0xH0001=18", Comparator::MemrefToConst, 1);
    test_evaluate_condition("0xH0001!=18", Comparator::MemrefToConst, 0);
    test_evaluate_condition("0xH0001<=18", Comparator::MemrefToConst, 1);
    test_evaluate_condition("0xH0001>=18", Comparator::MemrefToConst, 1);
    test_evaluate_condition("0xH0001<18", Comparator::MemrefToConst, 0);
    test_evaluate_condition("0xH0001>18", Comparator::MemrefToConst, 0);
    test_evaluate_condition("d0xH0001=18", Comparator::DeltaToConst, 0);
    test_evaluate_condition("d0xH0001!=18", Comparator::DeltaToConst, 1);
    test_evaluate_condition("d0xH0001<=18", Comparator::DeltaToConst, 1);
    test_evaluate_condition("d0xH0001>=18", Comparator::DeltaToConst, 0);
    test_evaluate_condition("d0xH0001<18", Comparator::DeltaToConst, 1);
    test_evaluate_condition("d0xH0001>18", Comparator::DeltaToConst, 0);
    test_evaluate_condition("d0xH0002=52", Comparator::DeltaToConst, 1);
    test_evaluate_condition("d0xH0002!=52", Comparator::DeltaToConst, 0);
    test_evaluate_condition("d0xH0002<=52", Comparator::DeltaToConst, 1);
    test_evaluate_condition("d0xH0002>=52", Comparator::DeltaToConst, 1);
    test_evaluate_condition("d0xH0002<52", Comparator::DeltaToConst, 0);
    test_evaluate_condition("d0xH0002>52", Comparator::DeltaToConst, 0);
    test_evaluate_condition("0xH0001<0xH0002", Comparator::MemrefToMemref, 1);
    test_evaluate_condition("0xH0001>0xH0002", Comparator::MemrefToMemref, 0);
    test_evaluate_condition("0xH0001=0xH0002", Comparator::MemrefToMemref, 0);
    test_evaluate_condition("0xH0001!=0xH0002", Comparator::MemrefToMemref, 1);
    test_evaluate_condition("0xH0001=d0xH0001", Comparator::MemrefToDelta, 0);
    test_evaluate_condition("0xH0001!=d0xH0001", Comparator::MemrefToDelta, 1);
    test_evaluate_condition("0xH0001<=d0xH0001", Comparator::MemrefToDelta, 0);
    test_evaluate_condition("0xH0001>=d0xH0001", Comparator::MemrefToDelta, 1);
    test_evaluate_condition("0xH0001<d0xH0001", Comparator::MemrefToDelta, 0);
    test_evaluate_condition("0xH0001>d0xH0001", Comparator::MemrefToDelta, 1);
    test_evaluate_condition("0xH0002=d0xH0002", Comparator::MemrefToDelta, 1);
    test_evaluate_condition("0xH0002!=d0xH0002", Comparator::MemrefToDelta, 0);
    test_evaluate_condition("0xH0002<=d0xH0002", Comparator::MemrefToDelta, 1);
    test_evaluate_condition("0xH0002>=d0xH0002", Comparator::MemrefToDelta, 1);
    test_evaluate_condition("0xH0002<d0xH0002", Comparator::MemrefToDelta, 0);
    test_evaluate_condition("0xH0002>d0xH0002", Comparator::MemrefToDelta, 0);
    test_evaluate_condition("d0xH0001=0xH0001", Comparator::DeltaToMemref, 0);
    test_evaluate_condition("d0xH0001!=0xH0001", Comparator::DeltaToMemref, 1);
    test_evaluate_condition("d0xH0001<=0xH0001", Comparator::DeltaToMemref, 1);
    test_evaluate_condition("d0xH0001>=0xH0001", Comparator::DeltaToMemref, 0);
    test_evaluate_condition("d0xH0001<0xH0001", Comparator::DeltaToMemref, 1);
    test_evaluate_condition("d0xH0001>0xH0001", Comparator::DeltaToMemref, 0);
    test_evaluate_condition("d0xH0002=0xH0002", Comparator::DeltaToMemref, 1);
    test_evaluate_condition("d0xH0002!=0xH0002", Comparator::DeltaToMemref, 0);
    test_evaluate_condition("d0xH0002<=0xH0002", Comparator::DeltaToMemref, 1);
    test_evaluate_condition("d0xH0002>=0xH0002", Comparator::DeltaToMemref, 1);
    test_evaluate_condition("d0xH0002<0xH0002", Comparator::DeltaToMemref, 0);
    test_evaluate_condition("d0xH0002>0xH0002", Comparator::DeltaToMemref, 0);
    test_evaluate_condition("0xM0001=1", Comparator::MemrefToConstTransformed, 0);
    test_evaluate_condition("0xM0001!=1", Comparator::MemrefToConstTransformed, 1);
    test_evaluate_condition("0xK0001=2", Comparator::MemrefToConstTransformed, 1);
    test_evaluate_condition("0xK0001!=2", Comparator::MemrefToConstTransformed, 0);
    test_evaluate_condition("d0xM0001=1", Comparator::DeltaToConstTransformed, 1);
    test_evaluate_condition("d0xM0001!=1", Comparator::DeltaToConstTransformed, 0);
    test_evaluate_condition("d0xM0002=1", Comparator::DeltaToConstTransformed, 0);
    test_evaluate_condition("d0xM0002!=1", Comparator::DeltaToConstTransformed, 1);
    test_evaluate_condition("0xM0001=0xN0001", Comparator::MemrefToMemrefTransformed, 0);
    test_evaluate_condition("0xM0001!=0xN0001", Comparator::MemrefToMemrefTransformed, 1);
    test_evaluate_condition("0xM0001=0xH0000", Comparator::MemrefToMemrefTransformed, 1);
    test_evaluate_condition("0xM0001!=0xH0000", Comparator::MemrefToMemrefTransformed, 0);
    test_evaluate_condition("0xH0000=0xM0001", Comparator::MemrefToMemrefTransformed, 1);
    test_evaluate_condition("0xH0000!=0xM0001", Comparator::MemrefToMemrefTransformed, 0);
    test_evaluate_condition("0xM0001=d0xN0001", Comparator::MemrefToDeltaTransformed, 1);
    test_evaluate_condition("0xM0001!=d0xN0001", Comparator::MemrefToDeltaTransformed, 0);
    test_evaluate_condition("d0xM0001=0xN0001", Comparator::DeltaToMemrefTransformed, 1);
    test_evaluate_condition("d0xM0001!=0xN0001", Comparator::DeltaToMemrefTransformed, 0);
    test_evaluate_condition("0xH0001=0xH0001", Comparator::AlwaysTrue, 1);
    test_evaluate_condition("0xH0001!=0xH0001", Comparator::AlwaysFalse, 0);
    test_evaluate_condition("1=1", Comparator::AlwaysTrue, 1);
    test_evaluate_condition("0=1", Comparator::AlwaysFalse, 0);
}

#[test]
fn test_default_comparator_cases() {
    test_default_comparator("I:0xH0000_0xH0001=0");  // indirect cannot be optimized
    test_default_comparator("fF0001=f2.0");  // float is not common enough to be optimized
    test_default_comparator("p0xH0001=0");  // prior is not common enough to be optimized
    test_default_comparator("b0xH0001=0");  // bcd is not common enough to be optimized
    test_default_comparator("~0xH0001=0");  // inverted is not common enough to be optimized
    test_default_comparator("d0xH0001=0x 0001");  // delta comparison only optimized for same address, same size
    test_default_comparator("0xH0001=d0x 0001");  // delta comparison only optimized for same address, same size
    test_default_comparator("d0xH0001=0xH0002");  // delta comparison only optimized for same address, same size
    test_default_comparator("0xH0001=d0xH0002");  // delta comparison only optimized for same address, same size
}

#[test]
fn test_evaluate_condition_float_cases() {
    // float evaluations (ram[0] = 2.0, ram[4] = 3.14159
    test_evaluate_condition_float("fF0000=f2.0", 1);
    test_evaluate_condition_float("fF0000!=f2.0", 0);
    test_evaluate_condition_float("fF0000<=f2.0", 1);
    test_evaluate_condition_float("fF0000>=f2.0", 1);
    test_evaluate_condition_float("fF0000<f2.0", 0);
    test_evaluate_condition_float("fF0000>f2.0", 0);
    test_evaluate_condition_float("fF0000<f1.999999", 0);
    test_evaluate_condition_float("fF0000>f1.999999", 1);
    test_evaluate_condition_float("fF0000<f2.000001", 1);
    test_evaluate_condition_float("fF0000>f2.000001", 0);
    test_evaluate_condition_float("fF0000=2", 1);
    test_evaluate_condition_float("fF0000!=2", 0);
    test_evaluate_condition_float("fF0000<=2", 1);
    test_evaluate_condition_float("fF0000>=2", 1);
    test_evaluate_condition_float("fF0000<2", 0);
    test_evaluate_condition_float("fF0000>2", 0);
    test_evaluate_condition_float("fM0004=f6.283185", 1);
    test_evaluate_condition_float("fM0004!=f6.283185", 0);
    test_evaluate_condition_float("fM0004<=f6.283185", 1);
    test_evaluate_condition_float("fM0004>=f6.283185", 1);
    test_evaluate_condition_float("fM0004<f6.283185", 0);
    test_evaluate_condition_float("fM0004>f6.283185", 0);
    test_evaluate_condition_float("fM0004<f6.283183", 0);  // due to rounding during the conversion from
    test_evaluate_condition_float("fM0004>f6.283183", 1);  // binary to float, the last decimal digit may
    test_evaluate_condition_float("fM0004<f6.283187", 1);  // not change. go two digits to either side to
    test_evaluate_condition_float("fM0004>f6.283187", 0);  // ensure we cover an epsilon gap
    test_evaluate_condition_float("fM0004=6", 0);
    test_evaluate_condition_float("fM0004!=6", 1);
    test_evaluate_condition_float("fM0004<=6", 0);
    test_evaluate_condition_float("fM0004>=6", 1);
    test_evaluate_condition_float("fM0004<6", 0);
    test_evaluate_condition_float("fM0004>6", 1);
    test_evaluate_condition_float("fF0000==fF0000", 1);
    test_evaluate_condition_float("fF0000!=fF0000", 0);
    test_evaluate_condition_float("fF0000==fM0004", 0);
    test_evaluate_condition_float("fF0000!=fM0004", 1);
    test_evaluate_condition_float("fF0000<fM0004", 1);
    test_evaluate_condition_float("fF0000>fM0004", 0);
}

#[test]
fn test_condition_compare_delta() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];
    let mut memrefs = Memrefs::default();
    let (cond, end) = parse("0xH0001>d0xH0001", &mut memrefs);
    assert_eq!(end, "0xH0001>d0xH0001".len());

    // initial delta value is 0, 0x12 > 0
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 1);

    // delta value is now 0x12, 0x12 = 0x12
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);

    // delta value is now 0x12, 0x11 < 0x12
    ram[1] = 0x11;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);

    // delta value is now 0x13, 0x12 > 0x11
    ram[1] = 0x12;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 1);
}

#[test]
fn test_condition_delta_24bit() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];
    let mut memrefs = Memrefs::default();
    let (cond, end) = parse("0xW0001>d0xW0001", &mut memrefs);
    assert_eq!(end, "0xW0001>d0xW0001".len());

    // initial delta value is 0x000000, 0xAB3412 > 0x000000
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 1);

    // delta value is now 0xAB3412, 0xAB3412 == 0xAB3412
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);

    // value changes to 0xAB3411, delta value is now 0xAB3412, 0xAB3411 < 0xAB3412
    ram[1] = 0x11;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);

    // value changes to 0xAB3412, delta value is now 0xAB3411, 0xAB3412 > 0xAB3411
    ram[1] = 0x12;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 1);

    // ram[4] should not affect the 24-bit value, 0xAB3412 == 0xAB3412
    ram[4] = 0xAC;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);

    // value changes to 0xAB3411, delta is still 0xAB3412, 0xAB3411 < 0xAB3412
    ram[1] = 0x11;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);

    // ram[4] should not affect the 24-bit value, 0xAB3411 == 0xAB3411
    ram[4] = 0xAD;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);
}

#[test]
fn test_condition_prior_24bit() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];
    let mut memrefs = Memrefs::default();
    let (cond, end) = parse("0xW0001>p0xW0001", &mut memrefs);
    assert_eq!(end, "0xW0001>p0xW0001".len());

    // initial prior value is 0x000000, 0xAB3412 > 0x000000
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 1);

    // delta value is now 0xAB3412, but prior is still 0x000000, 0xAB3412 > 0x000000
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 1);

    // value changes to 0xAB3411, delta and prior values are now 0xAB3412, 0xAB3411 < 0xAB3412
    ram[1] = 0x11;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);

    // value changes to 0xAB3412, delta and prior values are now 0xAB3411, 0xAB3412 > 0xAB3411
    ram[1] = 0x12;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 1);

    // ram[4] should not affect the 24-bit value, 0xAB3412 > 0xAB3411
    ram[4] = 0xAC;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 1);

    // ram[4] should not affect the 24-bit value, 0xAB3412 > 0xAB3411
    ram[4] = 0xAD;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 1);

    // value changes to 0xAB3411, delta and prior values are now 0xAB3412, 0xAB3411 < 0xAB3412
    ram[1] = 0x11;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);

    // ram[4] should not affect the 24-bit value, 0xAB3411 < 0xAB3412
    ram[4] = 0xAE;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);

    // ram[4] should not affect the 24-bit value, 0xAB3411 < 0xAB3412
    ram[4] = 0xAF;
    assert_eq!(evaluate_condition(&cond, &ram, &mut memrefs), 0);
}
