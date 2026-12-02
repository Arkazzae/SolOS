//! rcheevos's tests of its runtime (test/runtime at 0aea57b), ported case for case: a test is named after its C
//! function, and the TEST_PARAMS list of a parameterized C helper is the helper's `_cases` test, in the C order.
//! What C checks of its buffers (sizes, writes past the end) has no Rust counterpart and is left out.

mod condition;
mod condset;
mod memref;
mod operand;
mod runtime;
mod trigger;

use super::memref::Memory;

/// rcheevos's mock_memory.h: the bytes of ram as the memory, a read past its end short, the missing bytes 0.
pub(super) struct Ram<'a> {
    pub ram: &'a [u8],
    /// The memory's size, which a test may make less than ram's.
    pub size: usize,
}

pub(super) fn memory(ram: &[u8]) -> Ram<'_> {
    Ram { ram, size: ram.len() }
}

impl Memory for Ram<'_> {
    fn peek(&mut self, address: u32, num_bytes: u32) -> Option<u32> {
        let address = address as usize;
        if address >= self.size {
            return Some(0);
        }
        let end = self.size.min(address + num_bytes as usize);
        Some(self.ram[address..end].iter().rev().fold(0, |value, &byte| value << 8 | byte as u32))
    }
}

/// test_framework.h's ASSERT_FLOAT_EQUALS: both as floats, within 0.0000002.
#[track_caller]
pub(super) fn assert_float_equals(value: f32, expected: f64) {
    let (v, e) = (value as f64, expected as f32 as f64);
    let diff = if v > e { v - e } else { e - v };
    assert!(diff < 0.0000002, "expected {value} = {expected}");
}

/// RC_OK, against which error codes are compared.
pub(super) const OK: i32 = 0;

impl From<super::Error> for i32 {
    fn from(error: super::Error) -> i32 {
        error.code()
    }
}
