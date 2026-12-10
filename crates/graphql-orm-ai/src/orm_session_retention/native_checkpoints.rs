//! Metadata-only proof for atomic expiry of a closed native checkpoint graph.

mod binding;
mod cohort;
mod group;
mod lifecycle;
mod records;
mod validate;

pub(super) use group::{OUTCOME, SOURCE, group, is_native};
pub(super) use validate::validate;
