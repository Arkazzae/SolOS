//! One private mapping. Append blocks contiguously to reduce instruction
//! TLB pressure. Publishing switches affected pages RX -> RW -> RX with
//! exclusive access. No pointers to executable code escape the arena.

use crate::cpu::Cpu;
use std::ffi::{c_int, c_void};
use std::ptr::NonNull;

unsafe extern "C" {
    fn getpagesize() -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn __clear_cache(begin: *mut u8, end: *mut u8);
}

const RW: c_int = 1 | 2;
const RX: c_int = 1 | 4;
const MAP_PRIVATE_ANONYMOUS: c_int = 2 | 0x20;
const SIZE: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) struct Code(u32);

pub(super) struct Arena {
    base: NonNull<u8>,
    page_size: usize,
    used: usize,
}

// SAFETY: the mapping belongs solely to the arena. Only exclusive methods
// modify protections or write code. Executions via shared references read
// immutable code and operate on the caller's exclusively borrowed CPU.
unsafe impl Send for Arena {}
unsafe impl Sync for Arena {}

impl Arena {
    pub fn new() -> Option<Self> {
        // SAFETY: Linux returns the host page size, independent of the guest.
        let page_size = unsafe { getpagesize() } as usize;
        if !page_size.is_power_of_two() || !(4096..=SIZE).contains(&page_size) {
            return None;
        }
        // SAFETY: anonymous private mapping, no fixed address. Probe RX now
        // so an executable-memory restriction is visible to set_jit.
        let ptr = unsafe { mmap(std::ptr::null_mut(), SIZE, RX, MAP_PRIVATE_ANONYMOUS, -1, 0) };
        if ptr.addr() == usize::MAX {
            return None;
        }
        let Some(base) = NonNull::new(ptr.cast()) else {
            // SAFETY: a successful mapping at zero cannot back a Rust pointer.
            unsafe { munmap(ptr, SIZE) };
            return None;
        };
        Some(Self {
            base,
            page_size,
            used: 0,
        })
    }

    pub fn clear(&mut self) {
        self.used = 0;
    }

    pub fn install(&mut self, words: &[u32]) -> Result<Option<Code>, ()> {
        let offset = self.used;
        let length = size_of_val(words);
        if length == 0 || length > SIZE - offset {
            return Ok(None);
        }
        let start = offset & !(self.page_size - 1);
        let end = (offset + length).next_multiple_of(self.page_size);
        // SAFETY: the range is page-aligned and contained in this mapping.
        // Writes are u32-aligned and bounded by end. A failed transition
        // disables the recompiler and drops the entire mapping.
        unsafe {
            let ptr = self.base.as_ptr().add(offset);
            let page = self.base.as_ptr().add(start).cast();
            if mprotect(page, end - start, RW) != 0 {
                return Err(());
            }
            std::ptr::copy_nonoverlapping(words.as_ptr(), ptr.cast(), words.len());
            __clear_cache(ptr, ptr.add(length));
            if mprotect(page, end - start, RX) != 0 {
                return Err(());
            }
        }
        self.used += length;
        Ok(Some(Code(offset as u32)))
    }

    /// # Safety
    /// The handle must name a live block generated for the x0/x1 ABI by our
    /// emitter, installed in this arena since its most recent clear.
    pub unsafe fn run(&self, code: Code, cpu: &mut Cpu, input: u64) {
        debug_assert!((code.0 as usize) < self.used);
        // SAFETY: the caller guarantees a live RX block. The emitter uses
        // caller-saved scratch registers and constant CPU offsets, with no
        // host branches other than a final RET.
        unsafe {
            let ptr = self.base.as_ptr().add(code.0 as usize);
            let call: unsafe extern "C" fn(*mut Cpu, u64) = std::mem::transmute(ptr);
            call(cpu, input);
        }
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        // SAFETY: this arena is the unique owner of the mapping.
        unsafe { munmap(self.base.as_ptr().cast(), SIZE) };
    }
}
