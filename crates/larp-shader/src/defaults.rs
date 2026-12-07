//! The layer's startup report reads the switches through these wrappers.
//! Keep its additions out of the translation fingerprint: the real
//! switch definitions, and the lowering that reads them, stay hashed.

use crate::emit;

/// Whether the upload-heap slot shift load is skipped where the heap's
/// bytes say it can be (`LARP_SKIP_HEAP_SHIFT`; on by default).
pub fn skip_heap_shift() -> bool {
    emit::skip_heap_shift()
}

/// Whether constant and nested `UMin`/`UMax` clamps are folded in
/// `bitcode::opt` (`LARP_FOLD_CLAMPS`; on by default).
pub fn fold_clamps() -> bool {
    emit::fold_clamps()
}

/// Whether loop-invariant pure and fixed-read ops are hoisted in
/// `bitcode::opt` (off by default; `LARP_SHADER_LICM=1` enables).
pub fn shader_licm() -> bool {
    emit::shader_licm()
}
