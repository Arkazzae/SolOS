//! NV097 stencil operations on the low byte of Z24S8.
//! The comparison masks both operands. The write mask applies only after
//! computing the new byte, including carries from protected bits.

use super::{Error, Registers, compare};

pub(super) struct Stencil {
    function: u32,
    reference: u8,
    read_mask: u8,
    write_mask: u8,
    fail: u32,
    depth_fail: u32,
    pass: u32,
}

impl Stencil {
    pub(super) fn new(r: &Registers, zeta_format: u32) -> Result<Option<Self>, Error> {
        if r.get(0x032c) == 0 {
            return Ok(None);
        }
        if zeta_format != 2 {
            return Err(Error::Unsupported("stencil requires Z24S8"));
        }
        let function = r.get(0x0364);
        if !(0x200..=0x207).contains(&function) {
            return Err(Error::Unsupported("stencil comparison"));
        }
        let op = |method| match r.get(method) {
            n @ (0 | 0x150a | 0x1e00..=0x1e03 | 0x8507 | 0x8508) => Ok(n),
            _ => Err(Error::Unsupported("stencil operation")),
        };
        Ok(Some(Self {
            function,
            reference: r.get(0x0368) as u8,
            read_mask: r.get(0x036c) as u8,
            write_mask: r.get(0x0360) as u8,
            fail: op(0x0370)?,
            depth_fail: op(0x0374)?,
            pass: op(0x0378)?,
        }))
    }

    pub(super) fn test(&self, stored: u8) -> Result<bool, Error> {
        compare(
            self.function,
            u32::from(self.reference & self.read_mask),
            u32::from(stored & self.read_mask),
        )
    }

    pub(super) fn update(&self, stored: u8, stencil_ok: bool, depth_ok: bool) -> u8 {
        let op = if !stencil_ok { self.fail } else if !depth_ok { self.depth_fail } else { self.pass };
        let next = match op {
            0 => 0,
            0x1e00 => stored,
            0x1e01 => self.reference,
            0x1e02 => stored.saturating_add(1),
            0x1e03 => stored.saturating_sub(1),
            0x150a => !stored,
            0x8507 => stored.wrapping_add(1),
            0x8508 => stored.wrapping_sub(1),
            _ => unreachable!(),
        };
        (next & self.write_mask) | (stored & !self.write_mask)
    }
}
