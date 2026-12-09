//! Non-executable preparation of consequential native callbacks.

mod continuation;
mod pause;
mod preparation;
mod prepare_receipt;
mod types;

#[cfg(test)]
mod preparation_limit_tests;

pub(crate) use preparation::{
    PreparedNativeApprovalCandidate, PreparedNativeApprovalReceipt, PreparedNativeBlockedReceipt,
    StoredNativeControlReceipt, native_receipt_hash,
};
pub use types::{AiNativeToolControlKind, AiNativeToolControlReceipt, AiPreparedNativeApproval};
