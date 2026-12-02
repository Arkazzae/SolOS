//! test_rc_operand.c: operands parsed, evaluated over memory, and compared.

use super::super::memref::{Memrefs, Size};
use super::super::operand::{parse_operand, Operand, OperandType};
use super::super::parse::{Cursor, Parse};
use super::super::Error;
use super::{assert_float_equals, memory, OK};

/// _assert_parse_operand: an operand that parses to the end of memaddr.
#[track_caller]
fn assert_parse_operand(memaddr: &str, memrefs: &mut Memrefs) -> Operand {
    let mut text = Cursor::new(memaddr);
    let operand = parse_operand(&mut text, &mut Parse::new(memrefs)).unwrap_or_else(|e| panic!("{memaddr}: {e:?}"));
    assert_eq!(text.peek(), 0, "{memaddr}");
    operand
}

#[track_caller]
fn assert_operand(operand: &Operand, memrefs: &Memrefs, expected_type: OperandType, expected_size: Size,
                  expected_address: u32) {
    assert_eq!(expected_type, operand.kind);
    match expected_type {
        OperandType::Address | OperandType::Delta | OperandType::Prior => {
            assert_eq!(expected_size, operand.size);
            assert_eq!(expected_address, memrefs.get(operand.memref.unwrap()).address);
        }
        OperandType::Const => assert_eq!(expected_address, operand.num()),
        _ => {}
    }
}

#[track_caller]
fn test_parse_operand(memaddr: &str, expected_type: OperandType, expected_size: Size, expected_value: u32) {
    let mut memrefs = Memrefs::default();
    let operand = assert_parse_operand(memaddr, &mut memrefs);
    assert_operand(&operand, &memrefs, expected_type, expected_size, expected_value);
}

#[track_caller]
fn test_parse_operand_fp(memaddr: &str, expected_type: OperandType, expected_value: f64) {
    let mut memrefs = Memrefs::default();
    let operand = assert_parse_operand(memaddr, &mut memrefs);
    assert_eq!(expected_type, operand.kind, "{memaddr}");
    match expected_type {
        OperandType::Const => assert_eq!(expected_value, operand.num() as f64, "{memaddr}"),
        OperandType::Fp => assert_eq!(expected_value, operand.dbl(), "{memaddr}"),
        _ => {}
    }
}

#[track_caller]
fn test_parse_error_operand(memaddr: &str, valid_chars: usize, expected_error: impl Into<i32>) {
    let mut memrefs = Memrefs::default();
    let mut text = Cursor::new(memaddr);
    let ret = parse_operand(&mut text, &mut Parse::new(&mut memrefs));
    assert_eq!(expected_error.into(), ret.map_or_else(Error::code, |_| OK), "{memaddr}");
    assert_eq!(text.pos, valid_chars, "{memaddr}");
}

fn evaluate_operand(op: &Operand, ram: &[u8], memrefs: &mut Memrefs) -> u32 {
    memrefs.update(&mut memory(ram), None);
    op.evaluate(memrefs).bits
}

#[track_caller]
fn test_evaluate_operand(memaddr: &str, ram: &[u8], expected_value: u32) {
    let mut memrefs = Memrefs::default();
    let op = parse_operand(&mut Cursor::new(memaddr), &mut Parse::new(&mut memrefs)).unwrap();
    let value = evaluate_operand(&op, ram, &mut memrefs);
    assert_eq!(value, expected_value, "{memaddr}");
}

fn evaluate_operand_float(op: &Operand, ram: &[u8], memrefs: &mut Memrefs) -> f32 {
    memrefs.update(&mut memory(ram), None);
    op.evaluate(memrefs).f32()
}

#[track_caller]
fn test_evaluate_operand_float(memaddr: &str, ram: &[u8], expected_value: f64) {
    let mut memrefs = Memrefs::default();
    let op = parse_operand(&mut Cursor::new(memaddr), &mut Parse::new(&mut memrefs)).unwrap();
    let value = evaluate_operand_float(&op, ram, &mut memrefs);
    assert_float_equals(value, expected_value);
}

#[test]
fn test_parse_memory_references() {
    // sizes
    test_parse_operand("0xH1234", OperandType::Address, Size::Bits8, 0x1234);
    test_parse_operand("0xH1234", OperandType::Address, Size::Bits8, 0x1234);
    test_parse_operand("0x 1234", OperandType::Address, Size::Bits16, 0x1234);
    test_parse_operand("0x1234", OperandType::Address, Size::Bits16, 0x1234);
    test_parse_operand("0xW1234", OperandType::Address, Size::Bits24, 0x1234);
    test_parse_operand("0xX1234", OperandType::Address, Size::Bits32, 0x1234);
    test_parse_operand("0xL1234", OperandType::Address, Size::Low, 0x1234);
    test_parse_operand("0xU1234", OperandType::Address, Size::High, 0x1234);
    test_parse_operand("0xM1234", OperandType::Address, Size::Bit0, 0x1234);
    test_parse_operand("0xN1234", OperandType::Address, Size::Bit1, 0x1234);
    test_parse_operand("0xO1234", OperandType::Address, Size::Bit2, 0x1234);
    test_parse_operand("0xP1234", OperandType::Address, Size::Bit3, 0x1234);
    test_parse_operand("0xQ1234", OperandType::Address, Size::Bit4, 0x1234);
    test_parse_operand("0xR1234", OperandType::Address, Size::Bit5, 0x1234);
    test_parse_operand("0xS1234", OperandType::Address, Size::Bit6, 0x1234);
    test_parse_operand("0xT1234", OperandType::Address, Size::Bit7, 0x1234);
    test_parse_operand("0xK1234", OperandType::Address, Size::BitCount, 0x1234);
    test_parse_operand("0xI1234", OperandType::Address, Size::Bits16Be, 0x1234);
    test_parse_operand("0xJ1234", OperandType::Address, Size::Bits24Be, 0x1234);
    test_parse_operand("0xG1234", OperandType::Address, Size::Bits32Be, 0x1234);
    test_parse_operand("fF1234", OperandType::Address, Size::Float, 0x1234);
    test_parse_operand("fB1234", OperandType::Address, Size::FloatBe, 0x1234);
    test_parse_operand("fM1234", OperandType::Address, Size::Mbf32, 0x1234);
    test_parse_operand("fL1234", OperandType::Address, Size::Mbf32Le, 0x1234);

    // sizes (ignore case)
    test_parse_operand("0Xh1234", OperandType::Address, Size::Bits8, 0x1234);
    test_parse_operand("0xx1234", OperandType::Address, Size::Bits32, 0x1234);
    test_parse_operand("0xl1234", OperandType::Address, Size::Low, 0x1234);
    test_parse_operand("0xu1234", OperandType::Address, Size::High, 0x1234);
    test_parse_operand("0xm1234", OperandType::Address, Size::Bit0, 0x1234);
    test_parse_operand("0xn1234", OperandType::Address, Size::Bit1, 0x1234);
    test_parse_operand("0xo1234", OperandType::Address, Size::Bit2, 0x1234);
    test_parse_operand("0xp1234", OperandType::Address, Size::Bit3, 0x1234);
    test_parse_operand("0xq1234", OperandType::Address, Size::Bit4, 0x1234);
    test_parse_operand("0xr1234", OperandType::Address, Size::Bit5, 0x1234);
    test_parse_operand("0xs1234", OperandType::Address, Size::Bit6, 0x1234);
    test_parse_operand("0xt1234", OperandType::Address, Size::Bit7, 0x1234);
    test_parse_operand("0xk1234", OperandType::Address, Size::BitCount, 0x1234);
    test_parse_operand("0xi1234", OperandType::Address, Size::Bits16Be, 0x1234);
    test_parse_operand("0xj1234", OperandType::Address, Size::Bits24Be, 0x1234);
    test_parse_operand("0xg1234", OperandType::Address, Size::Bits32Be, 0x1234);
    test_parse_operand("ff1234", OperandType::Address, Size::Float, 0x1234);
    test_parse_operand("fb1234", OperandType::Address, Size::FloatBe, 0x1234);
    test_parse_operand("fm1234", OperandType::Address, Size::Mbf32, 0x1234);
    test_parse_operand("fl1234", OperandType::Address, Size::Mbf32Le, 0x1234);

    // addresses
    test_parse_operand("0xH0000", OperandType::Address, Size::Bits8, 0x0000);
    test_parse_operand("0xH12345678", OperandType::Address, Size::Bits8, 0x12345678);
    test_parse_operand("0xHABCD", OperandType::Address, Size::Bits8, 0xABCD);
    test_parse_operand("0xhabcd", OperandType::Address, Size::Bits8, 0xABCD);
    test_parse_operand("fFABCD", OperandType::Address, Size::Float, 0xABCD);

    // doubled up prefix
    test_parse_error_operand("0x0xH1234", 0, Error::InvalidMemoryOperand);
}

#[test]
fn test_parse_delta_memory_references() {
    // sizes
    test_parse_operand("d0xH1234", OperandType::Delta, Size::Bits8, 0x1234);
    test_parse_operand("d0x 1234", OperandType::Delta, Size::Bits16, 0x1234);
    test_parse_operand("d0x1234", OperandType::Delta, Size::Bits16, 0x1234);
    test_parse_operand("d0xW1234", OperandType::Delta, Size::Bits24, 0x1234);
    test_parse_operand("d0xX1234", OperandType::Delta, Size::Bits32, 0x1234);
    test_parse_operand("d0xL1234", OperandType::Delta, Size::Low, 0x1234);
    test_parse_operand("d0xU1234", OperandType::Delta, Size::High, 0x1234);
    test_parse_operand("d0xM1234", OperandType::Delta, Size::Bit0, 0x1234);
    test_parse_operand("d0xN1234", OperandType::Delta, Size::Bit1, 0x1234);
    test_parse_operand("d0xO1234", OperandType::Delta, Size::Bit2, 0x1234);
    test_parse_operand("d0xP1234", OperandType::Delta, Size::Bit3, 0x1234);
    test_parse_operand("d0xQ1234", OperandType::Delta, Size::Bit4, 0x1234);
    test_parse_operand("d0xR1234", OperandType::Delta, Size::Bit5, 0x1234);
    test_parse_operand("d0xS1234", OperandType::Delta, Size::Bit6, 0x1234);
    test_parse_operand("d0xT1234", OperandType::Delta, Size::Bit7, 0x1234);
    test_parse_operand("d0xK1234", OperandType::Delta, Size::BitCount, 0x1234);
    test_parse_operand("d0xI1234", OperandType::Delta, Size::Bits16Be, 0x1234);
    test_parse_operand("d0xJ1234", OperandType::Delta, Size::Bits24Be, 0x1234);
    test_parse_operand("d0xG1234", OperandType::Delta, Size::Bits32Be, 0x1234);
    test_parse_operand("dfF1234", OperandType::Delta, Size::Float, 0x1234);
    test_parse_operand("dfB1234", OperandType::Delta, Size::FloatBe, 0x1234);
    test_parse_operand("dfM1234", OperandType::Delta, Size::Mbf32, 0x1234);
    test_parse_operand("dfL1234", OperandType::Delta, Size::Mbf32Le, 0x1234);

    // ignores case
    test_parse_operand("D0Xh1234", OperandType::Delta, Size::Bits8, 0x1234);

    // addresses
    test_parse_operand("d0xH0000", OperandType::Delta, Size::Bits8, 0x0000);
    test_parse_operand("d0xH12345678", OperandType::Delta, Size::Bits8, 0x12345678);
    test_parse_operand("d0xHABCD", OperandType::Delta, Size::Bits8, 0xABCD);
    test_parse_operand("d0xhabcd", OperandType::Delta, Size::Bits8, 0xABCD);
}

#[test]
fn test_parse_prior_memory_references() {
    // sizes
    test_parse_operand("p0xH1234", OperandType::Prior, Size::Bits8, 0x1234);
    test_parse_operand("p0x 1234", OperandType::Prior, Size::Bits16, 0x1234);
    test_parse_operand("p0x1234", OperandType::Prior, Size::Bits16, 0x1234);
    test_parse_operand("p0xW1234", OperandType::Prior, Size::Bits24, 0x1234);
    test_parse_operand("p0xX1234", OperandType::Prior, Size::Bits32, 0x1234);
    test_parse_operand("p0xL1234", OperandType::Prior, Size::Low, 0x1234);
    test_parse_operand("p0xU1234", OperandType::Prior, Size::High, 0x1234);
    test_parse_operand("p0xM1234", OperandType::Prior, Size::Bit0, 0x1234);
    test_parse_operand("p0xN1234", OperandType::Prior, Size::Bit1, 0x1234);
    test_parse_operand("p0xO1234", OperandType::Prior, Size::Bit2, 0x1234);
    test_parse_operand("p0xP1234", OperandType::Prior, Size::Bit3, 0x1234);
    test_parse_operand("p0xQ1234", OperandType::Prior, Size::Bit4, 0x1234);
    test_parse_operand("p0xR1234", OperandType::Prior, Size::Bit5, 0x1234);
    test_parse_operand("p0xS1234", OperandType::Prior, Size::Bit6, 0x1234);
    test_parse_operand("p0xT1234", OperandType::Prior, Size::Bit7, 0x1234);
    test_parse_operand("p0xK1234", OperandType::Prior, Size::BitCount, 0x1234);
    test_parse_operand("p0xI1234", OperandType::Prior, Size::Bits16Be, 0x1234);
    test_parse_operand("p0xJ1234", OperandType::Prior, Size::Bits24Be, 0x1234);
    test_parse_operand("p0xG1234", OperandType::Prior, Size::Bits32Be, 0x1234);
    test_parse_operand("pfF1234", OperandType::Prior, Size::Float, 0x1234);
    test_parse_operand("pfB1234", OperandType::Prior, Size::FloatBe, 0x1234);
    test_parse_operand("pfM1234", OperandType::Prior, Size::Mbf32, 0x1234);
    test_parse_operand("pfL1234", OperandType::Prior, Size::Mbf32Le, 0x1234);

    // ignores case
    test_parse_operand("P0Xh1234", OperandType::Prior, Size::Bits8, 0x1234);

    // addresses
    test_parse_operand("p0xH0000", OperandType::Prior, Size::Bits8, 0x0000);
    test_parse_operand("p0xH12345678", OperandType::Prior, Size::Bits8, 0x12345678);
    test_parse_operand("p0xHABCD", OperandType::Prior, Size::Bits8, 0xABCD);
    test_parse_operand("p0xhabcd", OperandType::Prior, Size::Bits8, 0xABCD);
}

#[test]
fn test_parse_bcd_memory_references() {
    // sizes
    test_parse_operand("b0xH1234", OperandType::Bcd, Size::Bits8, 0x1234);
    test_parse_operand("b0x 1234", OperandType::Bcd, Size::Bits16, 0x1234);
    test_parse_operand("b0x1234", OperandType::Bcd, Size::Bits16, 0x1234);
    test_parse_operand("b0xW1234", OperandType::Bcd, Size::Bits24, 0x1234);
    test_parse_operand("b0xX1234", OperandType::Bcd, Size::Bits32, 0x1234);
    test_parse_operand("b0xI1234", OperandType::Bcd, Size::Bits16Be, 0x1234);
    test_parse_operand("b0xJ1234", OperandType::Bcd, Size::Bits24Be, 0x1234);
    test_parse_operand("b0xG1234", OperandType::Bcd, Size::Bits32Be, 0x1234);
    test_parse_operand("bfF1234", OperandType::Bcd, Size::Float, 0x1234);
    test_parse_operand("bfB1234", OperandType::Bcd, Size::FloatBe, 0x1234);
    test_parse_operand("bfM1234", OperandType::Bcd, Size::Mbf32, 0x1234);
    test_parse_operand("bfL1234", OperandType::Bcd, Size::Mbf32Le, 0x1234);

    // sizes less than 8-bit technically don't need a BCD conversion
    test_parse_operand("b0xL1234", OperandType::Bcd, Size::Low, 0x1234);
    test_parse_operand("b0xU1234", OperandType::Bcd, Size::High, 0x1234);
    test_parse_operand("b0xM1234", OperandType::Bcd, Size::Bit0, 0x1234);
    test_parse_operand("b0xN1234", OperandType::Bcd, Size::Bit1, 0x1234);
    test_parse_operand("b0xO1234", OperandType::Bcd, Size::Bit2, 0x1234);
    test_parse_operand("b0xP1234", OperandType::Bcd, Size::Bit3, 0x1234);
    test_parse_operand("b0xQ1234", OperandType::Bcd, Size::Bit4, 0x1234);
    test_parse_operand("b0xR1234", OperandType::Bcd, Size::Bit5, 0x1234);
    test_parse_operand("b0xS1234", OperandType::Bcd, Size::Bit6, 0x1234);
    test_parse_operand("b0xT1234", OperandType::Bcd, Size::Bit7, 0x1234);
}

#[test]
fn test_parse_inverted_memory_references() {
    test_parse_operand("~0xH1234", OperandType::Inverted, Size::Bits8, 0x1234);
    test_parse_operand("~0x 1234", OperandType::Inverted, Size::Bits16, 0x1234);
    test_parse_operand("~0x1234", OperandType::Inverted, Size::Bits16, 0x1234);
    test_parse_operand("~0xW1234", OperandType::Inverted, Size::Bits24, 0x1234);
    test_parse_operand("~0xX1234", OperandType::Inverted, Size::Bits32, 0x1234);
    test_parse_operand("~0xI1234", OperandType::Inverted, Size::Bits16Be, 0x1234);
    test_parse_operand("~0xJ1234", OperandType::Inverted, Size::Bits24Be, 0x1234);
    test_parse_operand("~0xG1234", OperandType::Inverted, Size::Bits32Be, 0x1234);
    test_parse_operand("~fF1234", OperandType::Inverted, Size::Float, 0x1234);
    test_parse_operand("~fB1234", OperandType::Inverted, Size::FloatBe, 0x1234);
    test_parse_operand("~fM1234", OperandType::Inverted, Size::Mbf32, 0x1234);
    test_parse_operand("~fL1234", OperandType::Inverted, Size::Mbf32Le, 0x1234);

    test_parse_operand("~0xL1234", OperandType::Inverted, Size::Low, 0x1234);
    test_parse_operand("~0xU1234", OperandType::Inverted, Size::High, 0x1234);
    test_parse_operand("~0xM1234", OperandType::Inverted, Size::Bit0, 0x1234);
    test_parse_operand("~0xN1234", OperandType::Inverted, Size::Bit1, 0x1234);
    test_parse_operand("~0xO1234", OperandType::Inverted, Size::Bit2, 0x1234);
    test_parse_operand("~0xP1234", OperandType::Inverted, Size::Bit3, 0x1234);
    test_parse_operand("~0xQ1234", OperandType::Inverted, Size::Bit4, 0x1234);
    test_parse_operand("~0xR1234", OperandType::Inverted, Size::Bit5, 0x1234);
    test_parse_operand("~0xS1234", OperandType::Inverted, Size::Bit6, 0x1234);
    test_parse_operand("~0xT1234", OperandType::Inverted, Size::Bit7, 0x1234);
}

#[test]
fn test_parse_unsigned_values() {
    // unsigned integers - no prefix
    // values don't actually have size, default is RC_MEMSIZE_8_BITS
    test_parse_operand("123", OperandType::Const, Size::Bits8, 123);
    test_parse_operand("123456", OperandType::Const, Size::Bits8, 123456);
    test_parse_operand("0", OperandType::Const, Size::Bits8, 0);
    test_parse_operand("0000000000", OperandType::Const, Size::Bits8, 0);
    test_parse_operand("0123456", OperandType::Const, Size::Bits8, 123456);
    test_parse_operand("4294967295", OperandType::Const, Size::Bits8, 4294967295);

    // more than 32-bits (error), will be constrained to 32-bits
    test_parse_operand("4294967296", OperandType::Const, Size::Bits8, 4294967295);
}

#[test]
fn test_parse_signed_values() {
    // signed integers - 'V' prefix
    test_parse_operand("v100", OperandType::Const, Size::Bits8, 100);
    test_parse_operand("V100", OperandType::Const, Size::Bits8, 100);
    test_parse_operand("V+1", OperandType::Const, Size::Bits8, 1);
    test_parse_operand("V-1", OperandType::Const, Size::Bits8, 0xFFFFFFFF);
    test_parse_operand("V-2", OperandType::Const, Size::Bits8, 0xFFFFFFFE);
    test_parse_operand("V9876543210", OperandType::Const, Size::Bits8, 0x7FFFFFFF);
    test_parse_operand("V-9876543210", OperandType::Const, Size::Bits8, 0x80000001);

    // no prefix, sign
    test_parse_operand("-1", OperandType::Const, Size::Bits8, 4294967295);
    test_parse_operand("+1", OperandType::Const, Size::Bits8, 1);
    test_parse_operand("+9876543210", OperandType::Const, Size::Bits8, 0x7FFFFFFF);
    test_parse_operand("-9876543210", OperandType::Const, Size::Bits8, 0x80000001);

    // prefix, no value
    test_parse_error_operand("v", 0, Error::InvalidConstOperand);

    // signed integer prefix, hex value
    test_parse_error_operand("vabcd", 0, Error::InvalidConstOperand);
}

#[test]
fn test_parse_hex_values() {
    // hex - 'H' prefix, not '0x'!
    test_parse_operand("H123", OperandType::Const, Size::Bits8, 0x123);
    test_parse_operand("HABCD", OperandType::Const, Size::Bits8, 0xABCD);
    test_parse_operand("h123", OperandType::Const, Size::Bits8, 0x123);
    test_parse_operand("habcd", OperandType::Const, Size::Bits8, 0xABCD);
    test_parse_operand("HFFFFFFFF", OperandType::Const, Size::Bits8, 4294967295);

    // hex without prefix
    test_parse_error_operand("ABCD", 0, Error::InvalidMemoryOperand);

    // '0x' is an address
    test_parse_operand("0x123", OperandType::Address, Size::Bits16, 0x123);
}

#[test]
fn test_parse_float_values() {
    // floating point - 'F' prefix
    test_parse_operand_fp("f0.5", OperandType::Fp, 0.5);
    test_parse_operand_fp("F0.5", OperandType::Fp, 0.5);
    test_parse_operand_fp("f+0.5", OperandType::Fp, 0.5);
    test_parse_operand_fp("f-0.5", OperandType::Fp, -0.5);
    test_parse_operand_fp("f1.0", OperandType::Fp, 1.0);
    test_parse_operand_fp("f1.000000", OperandType::Fp, 1.0);
    test_parse_operand_fp("f1.000001", OperandType::Fp, 1.000001);
    test_parse_operand_fp("f1", OperandType::Const, 1.0);
    test_parse_operand_fp("f0.666666", OperandType::Fp, 0.666666);
    test_parse_operand_fp("f0.001", OperandType::Fp, 0.001);
    test_parse_operand_fp("f0.100", OperandType::Fp, 0.1);
    test_parse_operand_fp("f.12345", OperandType::Fp, 0.12345);

    // prefix, no value
    test_parse_error_operand("f", 0, Error::InvalidFpOperand);

    // float prefix, hex value
    test_parse_error_operand("fabcd", 0, Error::InvalidFpOperand);

    // float prefix, hex value, no period, parser will stop after valid numbers
    test_parse_error_operand("f1d", 2, OK);

    // non-numeric decimal part
    test_parse_error_operand("f1.d", 0, Error::InvalidFpOperand);
    test_parse_error_operand("f1..0", 0, Error::InvalidFpOperand);

    // non-C locale - parser will stop at comma
    test_parse_error_operand("f1,23", 2, OK);
    test_parse_error_operand("f-1,23", 3, OK);

    // no prefix - parser will stop at period
    test_parse_error_operand("0.5", 1, OK);
    test_parse_error_operand("-0.5", 2, OK);
}

#[test]
fn test_evaluate_memory_references() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];

    // value
    test_evaluate_operand("0", &ram, 0x00);

    // eight-bit
    test_evaluate_operand("0xh0", &ram, 0x00);
    test_evaluate_operand("0xh1", &ram, 0x12);
    test_evaluate_operand("0xh4", &ram, 0x56);
    test_evaluate_operand("0xh5", &ram, 0x00);  // out of range
    test_evaluate_operand("~0xh4", &ram, 0xA9);

    // sixteen-bit
    test_evaluate_operand("0x 0", &ram, 0x1200);
    test_evaluate_operand("0x 3", &ram, 0x56AB);
    test_evaluate_operand("0x 4", &ram, 0x0056);  // out of range
    test_evaluate_operand("~0x 3", &ram, 0xA954);

    // twenty-four-bit
    test_evaluate_operand("0xw0", &ram, 0x341200);
    test_evaluate_operand("0xw2", &ram, 0x56AB34);
    test_evaluate_operand("0xw3", &ram, 0x0056AB);  // out of range
    test_evaluate_operand("~0xw2", &ram, 0xA954CB);

    // thirty-two-bit
    test_evaluate_operand("0xx0", &ram, 0xAB341200);
    test_evaluate_operand("0xx1", &ram, 0x56AB3412);
    test_evaluate_operand("0xx3", &ram, 0x000056AB);  // out of range
    test_evaluate_operand("~0xx1", &ram, 0xA954CBED);
    test_evaluate_operand("~0xx3", &ram, 0xFFFFA954);  // out of range

    // sixteen-bit big endian
    test_evaluate_operand("0xi0", &ram, 0x0012);
    test_evaluate_operand("0xi3", &ram, 0xAB56);
    test_evaluate_operand("0xi4", &ram, 0x5600);  // out of range
    test_evaluate_operand("~0xi3", &ram, 0x54A9);

    // twenty-four-bit big endian
    test_evaluate_operand("0xj0", &ram, 0x001234);
    test_evaluate_operand("0xj1", &ram, 0x1234AB);
    test_evaluate_operand("0xj3", &ram, 0xAB5600);  // out of range
    test_evaluate_operand("~0xj1", &ram, 0xEDCB54);
    test_evaluate_operand("~0xj3", &ram, 0x54A9FF);  // out of range

    // thirty-two-bit big endian
    test_evaluate_operand("0xg0", &ram, 0x001234AB);
    test_evaluate_operand("0xg1", &ram, 0x1234AB56);
    test_evaluate_operand("0xg3", &ram, 0xAB560000);  // out of range
    test_evaluate_operand("~0xg1", &ram, 0xEDCB54A9);
    test_evaluate_operand("~0xg3", &ram, 0x54A9FFFF);  // out of range

    // nibbles
    test_evaluate_operand("0xu0", &ram, 0x0);
    test_evaluate_operand("0xu1", &ram, 0x1);
    test_evaluate_operand("0xu4", &ram, 0x5);
    test_evaluate_operand("0xu5", &ram, 0x0);  // out of range
    test_evaluate_operand("~0xu4", &ram, 0xA);

    test_evaluate_operand("0xl0", &ram, 0x0);
    test_evaluate_operand("0xl1", &ram, 0x2);
    test_evaluate_operand("0xl4", &ram, 0x6);
    test_evaluate_operand("0xl5", &ram, 0x0);  // out of range
    test_evaluate_operand("~0xl4", &ram, 0x9);

    // bits
    test_evaluate_operand("0xm0", &ram, 0x0);
    test_evaluate_operand("0xm3", &ram, 0x1);
    test_evaluate_operand("0xn3", &ram, 0x1);
    test_evaluate_operand("0xo3", &ram, 0x0);
    test_evaluate_operand("0xp3", &ram, 0x1);
    test_evaluate_operand("0xq3", &ram, 0x0);
    test_evaluate_operand("0xr3", &ram, 0x1);
    test_evaluate_operand("0xs3", &ram, 0x0);
    test_evaluate_operand("0xt3", &ram, 0x1);
    test_evaluate_operand("0xm5", &ram, 0x0);  // out of range
    test_evaluate_operand("~0xm0", &ram, 0x1);
    test_evaluate_operand("~0xm3", &ram, 0x0);
    test_evaluate_operand("~0xn3", &ram, 0x0);
    test_evaluate_operand("~0xo3", &ram, 0x1);
    test_evaluate_operand("~0xp3", &ram, 0x0);
    test_evaluate_operand("~0xq3", &ram, 0x1);
    test_evaluate_operand("~0xr3", &ram, 0x0);
    test_evaluate_operand("~0xs3", &ram, 0x1);
    test_evaluate_operand("~0xt3", &ram, 0x0);

    // bit count
    test_evaluate_operand("0xk00", &ram, 0);  // 0 bits in 0x00
    test_evaluate_operand("0xk01", &ram, 2);  // 2 bits in 0x12
    test_evaluate_operand("0xk02", &ram, 3);  // 3 bits in 0x34
    test_evaluate_operand("0xk03", &ram, 5);  // 5 bits in 0xAB
    test_evaluate_operand("0xk04", &ram, 4);  // 4 bits in 0x56

    // BCD
    test_evaluate_operand("b0xh3", &ram, 111);  // 0xAB not technically valid in BCD

    ram[3] = 0x56; // 0xAB not valid in BCD
    ram[4] = 0x78;
    test_evaluate_operand("b0xh0", &ram, 00);
    test_evaluate_operand("b0xh1", &ram, 12);
    test_evaluate_operand("b0x 1", &ram, 3412);
    test_evaluate_operand("b0xw1", &ram, 563412);
    test_evaluate_operand("b0xx1", &ram, 78563412);
    test_evaluate_operand("b0xi1", &ram, 1234);
    test_evaluate_operand("b0xj1", &ram, 123456);
    test_evaluate_operand("b0xg1", &ram, 12345678);
}

#[test]
fn test_evaluate_delta_memory_reference() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];
    let mut memrefs = Memrefs::default();
    let op = parse_operand(&mut Cursor::new("d0xh1"), &mut Parse::new(&mut memrefs)).unwrap();

    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x00); // first call gets uninitialized value
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x12); // second gets current value

    // RC_OPERAND_DELTA is always one frame behind
    ram[1] = 0x13;
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x12);

    ram[1] = 0x14;
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x13);

    ram[1] = 0x15;
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x14);

    ram[1] = 0x16;
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x15);

    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x16);
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x16);
}

#[test]
fn test_evaluate_prior_memory_reference() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];
    let mut memrefs = Memrefs::default();
    let op = parse_operand(&mut Cursor::new("p0xh1"), &mut Parse::new(&mut memrefs)).unwrap();

    // RC_OPERAND_PRIOR only updates when the memory value changes
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x00); // first call gets uninitialized value
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x00); // value only changes when memory changes

    ram[1] = 0x13;
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x12);
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x12);
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x12);
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x12);

    ram[1] = 0x14;
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x13);

    ram[1] = 0x15;
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x14);

    ram[1] = 0x16;
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x15);
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x15);
    assert_eq!(evaluate_operand(&op, &ram, &mut memrefs), 0x15);
}

#[test]
fn test_evaluate_memory_references_float() {
    let mut ram: Vec<u8> = vec![0x00, 0x00, 0x80, 0x3F, 0x81, 0x00, 0x00, 0x00, 0x00, 0x81];

    test_evaluate_operand_float("fF0", &ram, 1.0);  // IEE754 float
    test_evaluate_operand_float("fM4", &ram, 1.0);  // MBF32 float
    test_evaluate_operand_float("fL6", &ram, 1.0);  // MBF32_LE float

    // BCD and inversion are not supported for floats - behaves as if the prefix wasn't present
    test_evaluate_operand_float("bfF0", &ram, 1.0);  // IEE754 float
    test_evaluate_operand_float("bfM4", &ram, 1.0);  // MBF32 float
    test_evaluate_operand_float("bfL6", &ram, 1.0);  // MBF32_LE float
    test_evaluate_operand_float("~fF0", &ram, 1.0);  // IEE754 float
    test_evaluate_operand_float("~fM4", &ram, 1.0);  // MBF32 float
    test_evaluate_operand_float("~fL6", &ram, 1.0);  // MBF32_LE float

    ram[2] = 0x00; ram[3] = 0x40; // set IEE754 float to 2.0
    ram[4] = 0x83; ram[5] = 0x40; // set MBF32 float to 6.0
    ram[9] = 0x83; ram[8] = 0x00; // set MBF32_LE float to 4.0

    test_evaluate_operand_float("fF0", &ram, 2.0);  // IEE754 float
    test_evaluate_operand_float("fM4", &ram, 6.0);  // MBF32 float
    test_evaluate_operand_float("fL6", &ram, 4.0);  // MBF32_LE float
    test_evaluate_operand_float("bfF0", &ram, 2.0);  // IEE754 float
    test_evaluate_operand_float("bfM4", &ram, 6.0);  // MBF32 float
    test_evaluate_operand_float("bfL6", &ram, 4.0);  // MBF32_LE float
    test_evaluate_operand_float("~fF0", &ram, 2.0);  // IEE754 float
    test_evaluate_operand_float("~fM4", &ram, 6.0);  // MBF32 float
    test_evaluate_operand_float("~fL6", &ram, 4.0);  // MBF32_LE float
}

#[test]
fn test_evaluate_delta_memory_reference_float() {
    let mut ram: Vec<u8> = vec![0x00, 0x00, 0x80, 0x3F];
    let mut memrefs = Memrefs::default();
    let op = parse_operand(&mut Cursor::new("dff0"), &mut Parse::new(&mut memrefs)).unwrap();

    assert_eq!(evaluate_operand_float(&op, &ram, &mut memrefs), 0.0); // first call gets uninitialized value
    assert_eq!(evaluate_operand_float(&op, &ram, &mut memrefs), 1.0); // second gets current value

    // RC_OPERAND_DELTA is always one frame behind
    ram[3] = 0x40;
    assert_eq!(evaluate_operand_float(&op, &ram, &mut memrefs), 1.0);

    ram[3] = 0x41;
    assert_eq!(evaluate_operand_float(&op, &ram, &mut memrefs), 4.0);

    ram[3] = 0x42;
    assert_eq!(evaluate_operand_float(&op, &ram, &mut memrefs), 16.0);

    ram[3] = 0x43;
    assert_eq!(evaluate_operand_float(&op, &ram, &mut memrefs), 64.0);

    assert_eq!(evaluate_operand_float(&op, &ram, &mut memrefs), 256.0);
    assert_eq!(evaluate_operand_float(&op, &ram, &mut memrefs), 256.0);
}

#[test]
fn test_operands_are_equal_const() {
    let memrefs = Memrefs::default();
    let one = Operand::constant(1);
    let two = Operand::constant(2);
    let one_b = Operand::constant(1);
    let two_b = Operand::constant(2);
    let one_float = Operand::float(1.0);

    assert!(one.equals(&one, &memrefs));
    assert!(one.equals(&one_b, &memrefs));
    assert!(!one.equals(&two, &memrefs));
    assert!(!one.equals(&two_b, &memrefs));
    assert!(!one.equals(&one_float, &memrefs));

    assert!(two.equals(&two, &memrefs));
    assert!(two.equals(&two_b, &memrefs));
    assert!(!two.equals(&one, &memrefs));
    assert!(!two.equals(&one_b, &memrefs));
    assert!(!two.equals(&one_float, &memrefs));
}

#[test]
fn test_operands_are_equal_float_const() {
    let memrefs = Memrefs::default();
    let one = Operand::float(1.0);
    let two = Operand::float(2.16);
    let one_b = Operand::float(1.0);
    let two_b = Operand::float(2.16);
    let one_neg = Operand::float(-1.0);
    let one_num = Operand::constant(1);

    assert!(one.equals(&one, &memrefs));
    assert!(one.equals(&one_b, &memrefs));
    assert!(!one.equals(&two, &memrefs));
    assert!(!one.equals(&two_b, &memrefs));
    assert!(!one.equals(&one_neg, &memrefs));
    assert!(!one.equals(&one_num, &memrefs));

    assert!(two.equals(&two, &memrefs));
    assert!(two.equals(&two_b, &memrefs));
    assert!(!two.equals(&one, &memrefs));
    assert!(!two.equals(&one_b, &memrefs));
    assert!(!two.equals(&one_neg, &memrefs));
    assert!(!two.equals(&one_num, &memrefs));
}

#[test]
fn test_operands_are_equal_memref() {
    let mut memrefs = Memrefs::default();
    let mut parse = Parse::new(&mut memrefs);
    let mut operand = |memaddr: &str| parse_operand(&mut Cursor::new(memaddr), &mut parse).unwrap();
    let one = operand("0xH0001");
    let two = operand("0xH0002");
    let one_b = operand("0xH0001");
    let two_b = operand("0xH0002");
    let one_large = operand("0xX0001");
    let one_const = Operand::constant(1);

    assert!(one.equals(&one, &memrefs));
    assert!(one.equals(&one_b, &memrefs));
    assert!(!one.equals(&two, &memrefs));
    assert!(!one.equals(&two_b, &memrefs));
    assert!(!one.equals(&one_large, &memrefs));
    assert!(!one.equals(&one_const, &memrefs));

    assert!(two.equals(&two, &memrefs));
    assert!(two.equals(&two_b, &memrefs));
    assert!(!two.equals(&one, &memrefs));
    assert!(!two.equals(&one_b, &memrefs));
    assert!(!two.equals(&one_large, &memrefs));
    assert!(!two.equals(&one_const, &memrefs));
}

#[test]
fn test_operands_are_equal_recall() {
    let mut memrefs = Memrefs::default();
    let mut parse = Parse::new(&mut memrefs);
    let operand = |memaddr: &str, parse: &mut Parse| parse_operand(&mut Cursor::new(memaddr), parse).unwrap();

    let none = operand("{recall}", &mut parse);
    let none_b = operand("{recall}", &mut parse);

    parse.remember = operand("1", &mut parse);
    let one_const = operand("{recall}", &mut parse);

    parse.remember = operand("2", &mut parse);
    let two_const = operand("{recall}", &mut parse);

    parse.remember = operand("1", &mut parse);
    let one_const_b = operand("{recall}", &mut parse);

    parse.remember = operand("f1.0", &mut parse);
    let one_float = operand("{recall}", &mut parse);

    parse.remember = operand("0xH0001", &mut parse);
    let one_memref = operand("{recall}", &mut parse);

    parse.remember = operand("0xH0002", &mut parse);
    let two_memref = operand("{recall}", &mut parse);

    assert!(one_const.equals(&one_const, &memrefs));
    assert!(one_const.equals(&one_const_b, &memrefs));
    assert!(!one_const.equals(&two_const, &memrefs));
    assert!(!one_const.equals(&one_float, &memrefs));
    assert!(!one_const.equals(&one_memref, &memrefs));
    assert!(!one_const.equals(&two_memref, &memrefs));
    assert!(!one_const.equals(&none, &memrefs));

    assert!(!one_float.equals(&one_const, &memrefs));
    assert!(!one_float.equals(&one_const_b, &memrefs));
    assert!(!one_float.equals(&two_const, &memrefs));
    assert!(one_float.equals(&one_float, &memrefs));
    assert!(!one_float.equals(&one_memref, &memrefs));
    assert!(!one_float.equals(&two_memref, &memrefs));
    assert!(!one_float.equals(&none, &memrefs));

    assert!(!one_memref.equals(&one_const, &memrefs));
    assert!(!one_memref.equals(&one_const_b, &memrefs));
    assert!(!one_memref.equals(&two_const, &memrefs));
    assert!(!one_memref.equals(&one_float, &memrefs));
    assert!(one_memref.equals(&one_memref, &memrefs));
    assert!(!one_memref.equals(&two_memref, &memrefs));
    assert!(!one_memref.equals(&none, &memrefs));

    assert!(!none.equals(&one_const, &memrefs));
    assert!(!none.equals(&one_const_b, &memrefs));
    assert!(!none.equals(&two_const, &memrefs));
    assert!(!none.equals(&one_float, &memrefs));
    assert!(!none.equals(&one_memref, &memrefs));
    assert!(!none.equals(&two_memref, &memrefs));
    assert!(!none.equals(&none_b, &memrefs)); // don't match unknown remembers
    assert!(none.equals(&none, &memrefs)); // unless it's the same pointer
}
