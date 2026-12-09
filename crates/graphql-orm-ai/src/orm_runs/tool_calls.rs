//! Fenced tool-call lifecycle, native approval preparation, and receipt persistence.

mod finish;
mod native_approvals;
mod start;

pub(super) use native_approvals::load_native_candidate;
