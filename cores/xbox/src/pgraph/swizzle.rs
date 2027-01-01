//! Tables for swizzled (Morton-order) surfaces and textures: the offset, in pixels, that each
//! column (or row) of a surface adds, so that a pixel's place is two lookups and an OR instead of
//! a bit deposit. A table depends only on its bit mask, so draws share them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// `offsets(mask)[i]` is `i` with its bits deposited at the set bits of `mask`, for every `i`
/// below `1 << mask.count_ones()`.
pub(super) fn offsets(mask: u32) -> Arc<[u32]> {
    static TABLES: OnceLock<Mutex<HashMap<u32, Arc<[u32]>>>> = OnceLock::new();
    let mut tables = TABLES.get_or_init(Default::default).lock().unwrap();
    tables
        .entry(mask)
        .or_insert_with(|| (0..1u32 << mask.count_ones()).map(|i| super::deposit(i, mask)).collect())
        .clone()
}
