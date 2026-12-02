//! test_rc_memref.c: sizes, masks and transforms of memory references, their sharing, and their update.

// the C tests' float literals, as they are
#![allow(clippy::excessive_precision)]

use super::super::condition::Oper;
use super::super::memref::{transform, MemrefId, Memrefs, Size};
use super::super::operand::{Operand, OperandType};
use super::super::typed_value::{TypedValue, ValueType};
use super::{assert_float_equals, memory};

#[track_caller]
fn test_mask(size: Size, expected: u32) {
    assert_eq!(size.mask(), expected, "{size:?}");
}

#[track_caller]
fn test_shared_size(size: Size, expected: Size) {
    assert_eq!(size.shared(), expected, "{size:?}");
}

#[track_caller]
fn test_transform(value: u32, size: Size, expected: u32) {
    let mut typed_value = TypedValue::unsigned(value);
    transform(&mut typed_value, size);
    assert_eq!(typed_value.bits, expected, "{value:#x} {size:?}");
}

#[track_caller]
fn test_transform_float(value: u32, size: Size, expected: f64) {
    let mut typed_value = TypedValue::unsigned(value);
    transform(&mut typed_value, size);
    assert_float_equals(typed_value.f32(), expected);
}

/// C's rc_round: floor(n + 0.5), as C89 has no round().
fn rc_round(n: f64) -> f64 {
    (n + 0.5).floor()
}

#[track_caller]
fn test_transform_double32(value: u32, size: Size, mut expected: f64) {
    let mut typed_value = TypedValue::unsigned(value);
    transform(&mut typed_value, size);
    // a 20-bit mantissa has only 6 digits of precision: both rounded to 6 digits, then compared as floats
    let mut found = typed_value.f32();
    if expected.abs() != 0.0 {
        let digits = expected.abs().log10().floor() + 1.0;
        let expected_pow = 10f64.powf(6.0 - digits);
        expected = rc_round(expected * expected_pow) / expected_pow;
        found = (rc_round(found as f64 * expected_pow) / expected_pow) as f32;
    }
    assert_float_equals(found, expected);
}

#[track_caller]
fn test_transform_float_inf(value: u32, size: Size) {
    let mut typed_value = TypedValue::unsigned(value);
    transform(&mut typed_value, size);
    // infinity is greater than the greatest float (NaN would not be)
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    let infinite = !(typed_value.f32() < f32::MAX);
    assert!(infinite, "result of transform is not infinity");
}

#[track_caller]
fn test_transform_float_nan(value: u32, size: Size) {
    let mut typed_value = TypedValue::unsigned(value);
    transform(&mut typed_value, size);
    assert!(typed_value.f32().is_nan(), "result of transform is not NaN");
}

#[test]
fn test_shared_masks() {
    test_mask(Size::Bits8, 0x000000ff);
    test_mask(Size::Bit0, 0x00000001);
    test_mask(Size::Bit1, 0x00000002);
    test_mask(Size::Bit2, 0x00000004);
    test_mask(Size::Bit3, 0x00000008);
    test_mask(Size::Bit4, 0x00000010);
    test_mask(Size::Bit5, 0x00000020);
    test_mask(Size::Bit6, 0x00000040);
    test_mask(Size::Bit7, 0x00000080);
    test_mask(Size::Low, 0x0000000f);
    test_mask(Size::High, 0x000000f0);
    test_mask(Size::BitCount, 0x000000ff);
    test_mask(Size::Bits16, 0x0000ffff);
    test_mask(Size::Bits16Be, 0x0000ffff);
    test_mask(Size::Bits24, 0x00ffffff);
    test_mask(Size::Bits24Be, 0x00ffffff);
    test_mask(Size::Bits32, 0xffffffff);
    test_mask(Size::Bits32Be, 0xffffffff);
    test_mask(Size::Float, 0xffffffff);
    test_mask(Size::FloatBe, 0xffffffff);
    test_mask(Size::Double32, 0xffffffff);
    test_mask(Size::Double32Be, 0xffffffff);
    test_mask(Size::Mbf32, 0xffffffff);
    test_mask(Size::Variable, 0xffffffff);
}

#[test]
fn test_shared_sizes() {
    test_shared_size(Size::Bits8, Size::Bits8);
    test_shared_size(Size::Bit0, Size::Bits8);
    test_shared_size(Size::Bit1, Size::Bits8);
    test_shared_size(Size::Bit2, Size::Bits8);
    test_shared_size(Size::Bit3, Size::Bits8);
    test_shared_size(Size::Bit4, Size::Bits8);
    test_shared_size(Size::Bit5, Size::Bits8);
    test_shared_size(Size::Bit6, Size::Bits8);
    test_shared_size(Size::Bit7, Size::Bits8);
    test_shared_size(Size::Low, Size::Bits8);
    test_shared_size(Size::High, Size::Bits8);
    test_shared_size(Size::BitCount, Size::Bits8);
    test_shared_size(Size::Bits16, Size::Bits16);
    test_shared_size(Size::Bits16Be, Size::Bits16);
    test_shared_size(Size::Bits24, Size::Bits32);
    test_shared_size(Size::Bits24Be, Size::Bits32);
    test_shared_size(Size::Bits32, Size::Bits32);
    test_shared_size(Size::Bits32Be, Size::Bits32);
    test_shared_size(Size::Float, Size::Bits32);
    test_shared_size(Size::FloatBe, Size::Bits32);
    test_shared_size(Size::Double32, Size::Bits32);
    test_shared_size(Size::Double32Be, Size::Bits32);
    test_shared_size(Size::Mbf32, Size::Bits32);
    test_shared_size(Size::Mbf32Le, Size::Bits32);
    test_shared_size(Size::Variable, Size::Bits32);
}

#[test]
fn test_transforms() {
    test_transform(0x12345678, Size::Bits8, 0x00000078);
    test_transform(0x12345678, Size::Bits16, 0x00005678);
    test_transform(0x12345678, Size::Bits24, 0x00345678);
    test_transform(0x12345678, Size::Bits32, 0x12345678);
    test_transform(0x12345678, Size::Low, 0x00000008);
    test_transform(0x12345678, Size::High, 0x00000007);
    test_transform(0x12345678, Size::BitCount, 0x00000004);  // only counts bits in lowest byte
    test_transform(0x12345678, Size::Bits16Be, 0x00007856);
    test_transform(0x12345678, Size::Bits24Be, 0x00785634);
    test_transform(0x12345678, Size::Bits32Be, 0x78563412);

    test_transform(0x00000001, Size::Bit0, 0x00000001);
    test_transform(0x00000002, Size::Bit1, 0x00000001);
    test_transform(0x00000004, Size::Bit2, 0x00000001);
    test_transform(0x00000008, Size::Bit3, 0x00000001);
    test_transform(0x00000010, Size::Bit4, 0x00000001);
    test_transform(0x00000020, Size::Bit5, 0x00000001);
    test_transform(0x00000040, Size::Bit6, 0x00000001);
    test_transform(0x00000080, Size::Bit7, 0x00000001);

    test_transform(0x000000FE, Size::Bit0, 0x00000000);
    test_transform(0x000000FD, Size::Bit1, 0x00000000);
    test_transform(0x000000FB, Size::Bit2, 0x00000000);
    test_transform(0x000000F7, Size::Bit3, 0x00000000);
    test_transform(0x000000EF, Size::Bit4, 0x00000000);
    test_transform(0x000000DF, Size::Bit5, 0x00000000);
    test_transform(0x000000BF, Size::Bit6, 0x00000000);
    test_transform(0x0000007F, Size::Bit7, 0x00000000);

    test_transform_float(0x3F800000, Size::Float, 1.0);
    test_transform_float(0x41460000, Size::Float, 12.375);
    test_transform_float(0x42883EFA, Size::Float, 68.123);
    test_transform_float(0x00000000, Size::Float, 0.0);
    test_transform_float(0x80000000, Size::Float, -0.0);
    test_transform_float(0xC0000000, Size::Float, -2.0);
    test_transform_float(0x40490FDB, Size::Float, 3.14159274101257324);
    test_transform_float(0x3EAAAAAB, Size::Float, 0.333333334326744076);
    test_transform_float(0x429A4492, Size::Float, 77.133926);
    test_transform_float(0x4350370A, Size::Float, 208.214996);
    test_transform_float(0x45AE36E9, Size::Float, 5574.863770);
    test_transform_float(0x58635FA9, Size::Float, 1000000000000000.0);
    test_transform_float(0x24E69595, Size::Float, 0.0000000000000001);
    test_transform_float(0x000042B4, Size::Float, 2.39286e-41);
    test_transform_float_inf(0x7F800000, Size::Float);
    test_transform_float_nan(0x7FFFFFFF, Size::Float);

    test_transform_double32(0x3FF00000, Size::Double32, 1.0);
    test_transform_double32(0x4028C000, Size::Double32, 12.375);
    test_transform_double32(0x405107DF, Size::Double32, 68.123);
    test_transform_double32(0x00000000, Size::Double32, 0.0);
    test_transform_double32(0x80000000, Size::Double32, -0.0);
    test_transform_double32(0xC0000000, Size::Double32, -2.0);
    test_transform_double32(0x400921FB, Size::Double32, 3.14159274101257324);
    test_transform_double32(0x3FD55555, Size::Double32, 0.333333334326744076);
    test_transform_double32(0x40534892, Size::Double32, 77.133926);
    test_transform_double32(0x406A06E1, Size::Double32, 208.214996);
    test_transform_double32(0x40B5C6DD, Size::Double32, 5574.863770);
    test_transform_double32(0x430C6BF5, Size::Double32, 1000000000000000.0);
    test_transform_double32(0x3C9CD2B2, Size::Double32, 0.0000000000000001);
    test_transform_double32(0x3780AD01, Size::Double32, 2.39286e-41);
    test_transform_double32(0x3FF3C0CA, Size::Double32, 1.234568);
    test_transform_float_inf(0x7FF00000, Size::Double32);
    test_transform_float_nan(0x7FFFFFFF, Size::Double32);

    test_transform_double32(0x000000C0, Size::Double32Be, -2.0);
    test_transform_double32(0x00003840, Size::Double32Be, 24.0);
    test_transform_double32(0xCAC0F33F, Size::Double32Be, 1.234568);
    test_transform_double32(0xFB210940, Size::Double32Be, 3.14159274101257324);

    test_transform_float(0x0000803F, Size::FloatBe, 1.0);
    test_transform_float(0x00004641, Size::FloatBe, 12.375);
    test_transform_float(0xFA3E8842, Size::FloatBe, 68.123);
    test_transform_float(0x00000000, Size::FloatBe, 0.0);
    test_transform_float(0x00000080, Size::FloatBe, -0.0);
    test_transform_float(0x000000C0, Size::FloatBe, -2.0);
    test_transform_float(0xDB0F4940, Size::FloatBe, 3.14159274101257324);
    test_transform_float(0xABAAAA3E, Size::FloatBe, 0.333333334326744076);
    test_transform_float(0x92449A42, Size::FloatBe, 77.133926);
    test_transform_float(0x0A375043, Size::FloatBe, 208.214996);
    test_transform_float(0xE936AE45, Size::FloatBe, 5574.863770);
    test_transform_float(0xA95F6358, Size::FloatBe, 1000000000000000.0);
    test_transform_float(0x9595E624, Size::FloatBe, 0.0000000000000001);
    test_transform_float(0xB4420000, Size::FloatBe, 2.39286e-41);
    test_transform_float_inf(0x0000807F, Size::FloatBe);
    test_transform_float_nan(0xFFFFFF7F, Size::FloatBe);

    // MBF values are stored big endian (at least on Apple II), so will be byteswapped
      // when passed to rc_transform_memref_value. MBF doesn't support infinity or NaN. */
    test_transform_float(0x00000081, Size::Mbf32, 1.0);  // 81 00 00 00
    test_transform_float(0x00002084, Size::Mbf32, 10.0);  // 84 20 00 00
    test_transform_float(0x00004687, Size::Mbf32, 99.0);  // 87 46 00 00
    test_transform_float(0x00000000, Size::Mbf32, 0.0);  // 00 00 00 00
    test_transform_float(0x00000080, Size::Mbf32, 0.5);  // 80 00 00 00
    test_transform_float(0x00008082, Size::Mbf32, -2.0);  // 82 80 00 00
    test_transform_float(0xF3043581, Size::Mbf32, 1.41421354);  // 81 34 04 F3
    test_transform_float(0xDA0F4982, Size::Mbf32, 3.14159256);  // 82 49 0F DA
    test_transform_float(0xDB0F4983, Size::Mbf32, 6.28318548);  // 83 49 0F DB

    // Some flavors of BASIC (notably Locomotive BASIC on the Amstrad CPC) use the native endian-ness of
      // the system for their MBF values, so we support both MBF32 (big endian) and MBF32_LE (little endian).
      // Also note that Amstrad BASIC and Apple II BASIC both use MBF40, but since MBF40 just adds 8 extra bits
      // of significance as the end of the MBF32 value, we can discard those as we convert to a 32-bit float. */
    test_transform_float(0x81000000, Size::Mbf32Le, 1.0);  // 00 00 00 81
    test_transform_float(0x84200000, Size::Mbf32Le, 10.0);  // 00 00 20 84
    test_transform_float(0x87460000, Size::Mbf32Le, 99.0);  // 00 00 46 87
    test_transform_float(0x00000000, Size::Mbf32Le, 0.0);  // 00 00 00 00
    test_transform_float(0x80000000, Size::Mbf32Le, 0.5);  // 00 00 00 80
    test_transform_float(0x82800000, Size::Mbf32Le, -2.0);  // 00 00 80 82
    test_transform_float(0x813504F3, Size::Mbf32Le, 1.41421354);  // F3 04 34 81
    test_transform_float(0x82490FDA, Size::Mbf32Le, 3.14159256);  // DA 0F 49 82
    test_transform_float(0x83490FDB, Size::Mbf32Le, 6.28318548);  // DB 0F 49 83
}

fn get_memref_count(memrefs: &Memrefs) -> usize {
    memrefs.direct.len() + memrefs.modified.len()
}

#[test]
fn test_allocate_shared_address() {
    let mut memrefs = Memrefs::default();

    memrefs.alloc(1, Size::Bits8);
    assert_eq!(get_memref_count(&memrefs), 1);

    memrefs.alloc(1, Size::Bits16); // differing size will not match
    assert_eq!(get_memref_count(&memrefs), 2);

    memrefs.alloc(1, Size::Low); // differing size will not match
    assert_eq!(get_memref_count(&memrefs), 3);

    memrefs.alloc(1, Size::Bit2); // differing size will not match
    assert_eq!(get_memref_count(&memrefs), 4);

    memrefs.alloc(2, Size::Bits8); // differing address will not match
    assert_eq!(get_memref_count(&memrefs), 5);

    memrefs.alloc(1, Size::Bits8); // match
    assert_eq!(get_memref_count(&memrefs), 5);

    memrefs.alloc(1, Size::Bits16); // match
    assert_eq!(get_memref_count(&memrefs), 5);

    memrefs.alloc(1, Size::Bit2); // match
    assert_eq!(get_memref_count(&memrefs), 5);

    memrefs.alloc(2, Size::Bits8); // match
    assert_eq!(get_memref_count(&memrefs), 5);
}

#[test]
fn test_allocate_shared_address2() {
    let mut memrefs = Memrefs::default();

    let memref1 = memrefs.alloc(1, Size::Bits8);
    assert!(matches!(memref1, MemrefId::Direct(_)));
    let memref = memrefs.get(memref1);
    assert_eq!(memref.address, 1);
    assert_eq!(memref.value.size, Size::Bits8);
    assert_eq!(memref.value.kind, ValueType::Unsigned);
    assert_eq!(memref.value.value, 0);
    assert!(!memref.value.changed);
    assert_eq!(memref.value.prior, 0);

    let memref2 = memrefs.alloc(1, Size::Bits16); // differing size will not match
    let memref3 = memrefs.alloc(1, Size::Low); // differing size will not match
    let memref4 = memrefs.alloc(1, Size::Bit2); // differing size will not match
    let memref5 = memrefs.alloc(2, Size::Bits8); // differing address will not match

    assert_eq!(memrefs.alloc(1, Size::Bits8), memref1); // match
    assert_eq!(memrefs.alloc(1, Size::Bits16), memref2); // match
    assert_eq!(memrefs.alloc(1, Size::Low), memref3); // match
    assert_eq!(memrefs.alloc(1, Size::Bit2), memref4); // match
    assert_eq!(memrefs.alloc(2, Size::Bits8), memref5); // match
}

#[test]
fn test_allocate_shared_indirect_address() {
    let mut memrefs = Memrefs::default();
    let offset0 = Operand::constant(0);
    let offset4 = Operand::constant(4);
    let indirect = Oper::IndirectRead;

    let parent_memref1 = memrefs.alloc(88, Size::Bits16);
    let address = |memref| Operand { memref: Some(memref), kind: OperandType::Address, ..Operand::none() };
    let parent1 = Operand { size: Size::Bits16, ..address(parent_memref1) };
    let parent_memref2 = memrefs.alloc(99, Size::Bits16);
    let parent2 = Operand { size: Size::Bits16, ..address(parent_memref2) };
    let delta1 = Operand { memref: Some(parent_memref1), kind: OperandType::Delta, ..Operand::none() };
    assert_eq!(get_memref_count(&memrefs), 2);

    let child1 = memrefs.alloc_modified(Size::Bits8, &parent1, indirect, &offset0);
    assert_eq!(get_memref_count(&memrefs), 3);

    // differing size will not match
    let child2 = memrefs.alloc_modified(Size::Bits16, &parent1, indirect, &offset0);
    assert_eq!(get_memref_count(&memrefs), 4);

    // differing parent will not match
    let child3 = memrefs.alloc_modified(Size::Bits8, &parent2, indirect, &offset0);
    assert_eq!(get_memref_count(&memrefs), 5);

    // differing parent type will not match
    memrefs.alloc_modified(Size::Bits8, &delta1, indirect, &offset0);
    assert_eq!(get_memref_count(&memrefs), 6);

    // differing offset will not match
    let child4 = memrefs.alloc_modified(Size::Bits8, &parent1, indirect, &offset4);
    assert_eq!(get_memref_count(&memrefs), 7);

    // exact match to first
    assert_eq!(memrefs.alloc_modified(Size::Bits8, &parent1, indirect, &offset0), child1);
    assert_eq!(get_memref_count(&memrefs), 7);

    // exact match to differing parent
    assert_eq!(memrefs.alloc_modified(Size::Bits8, &parent2, indirect, &offset0), child3);
    assert_eq!(get_memref_count(&memrefs), 7);

    // exact match to differing offset
    assert_eq!(memrefs.alloc_modified(Size::Bits8, &parent1, indirect, &offset4), child4);
    assert_eq!(get_memref_count(&memrefs), 7);

    // intermediate parent
    let intermediate2 = Operand {
        memref: Some(child2),
        kind: OperandType::Address,
        size: Size::Bits32,
        access: OperandType::Address,
        ..Operand::none()
    };
    let child4 = memrefs.alloc_modified(Size::Bits8, &intermediate2, indirect, &offset0);
    assert_eq!(get_memref_count(&memrefs), 8);

    assert_eq!(memrefs.alloc_modified(Size::Bits8, &intermediate2, indirect, &offset0), child4);
    assert_eq!(get_memref_count(&memrefs), 8);
}

#[test]
fn test_sizing_mode_grow_buffer() {
    let mut memrefs = Memrefs::default();

    // memrefs are allocated 16 at a time
    for i in 0..100 {
        memrefs.alloc(i, Size::Bits8);
    }
    assert_eq!(get_memref_count(&memrefs), 100);

    // 100 have been allocated, make sure we can still access items at various addresses without allocating more
    memrefs.alloc(1, Size::Bits8);
    assert_eq!(get_memref_count(&memrefs), 100);

    memrefs.alloc(25, Size::Bits8);
    assert_eq!(get_memref_count(&memrefs), 100);

    memrefs.alloc(50, Size::Bits8);
    assert_eq!(get_memref_count(&memrefs), 100);

    memrefs.alloc(75, Size::Bits8);
    assert_eq!(get_memref_count(&memrefs), 100);

    memrefs.alloc(99, Size::Bits8);
    assert_eq!(get_memref_count(&memrefs), 100);
}

#[test]
fn test_update_memref_values() {
    let mut ram: Vec<u8> = vec![0x00, 0x12, 0x34, 0xAB, 0x56];
    let mut memrefs = Memrefs::default();

    let memref1 = memrefs.alloc(1, Size::Bits8);
    let memref2 = memrefs.alloc(2, Size::Bits8);

    #[track_caller]
    fn check(memrefs: &Memrefs, id: MemrefId, value: u32, changed: bool, prior: u32) {
        let memref = memrefs.value(id);
        assert_eq!((memref.value, memref.changed, memref.prior), (value, changed, prior));
    }

    memrefs.update(&mut memory(&ram), None);

    check(&memrefs, memref1, 0x12, true, 0);
    check(&memrefs, memref2, 0x34, true, 0);

    ram[1] = 3;
    memrefs.update(&mut memory(&ram), None);

    check(&memrefs, memref1, 3, true, 0x12);
    check(&memrefs, memref2, 0x34, false, 0);

    ram[1] = 5;
    memrefs.update(&mut memory(&ram), None);

    check(&memrefs, memref1, 5, true, 3);
    check(&memrefs, memref2, 0x34, false, 0);

    ram[2] = 7;
    memrefs.update(&mut memory(&ram), None);

    check(&memrefs, memref1, 5, false, 3);
    check(&memrefs, memref2, 7, true, 0x34);
}
