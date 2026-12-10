//! Webhook receipt matching, terminal processing, and recovery closure for background runs.

mod matching;
mod query;
mod recovery;
mod terminal;
mod validation;

pub(super) use matching::match_background_receipt;
pub(super) use query::background_receipt_filter;
pub(super) use recovery::close_matched_receipt_recovery;
pub(super) use terminal::{close_duplicate_terminal_receipts, commit_matched_terminal_receipt};
pub(super) use validation::expected_receipt_kind;
