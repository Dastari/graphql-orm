//! Attachment cleanup candidate selection, leasing, storage deletion, and completion.

mod candidates;
mod claim;
mod eligibility;
mod finish;
mod service;

pub(super) use eligibility::cleanup_retry_facts;
