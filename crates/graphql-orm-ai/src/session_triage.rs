//! Per-principal session triage and lightweight visit/unread tracking contracts.
//!
//! Triage state (settle/unsettle, pin, snooze) and visit/unread cursors are
//! stored independently from [`crate::AiSessionView`] so existing session
//! shells stay backwards-compatible, and marking a session visited or unread
//! never bumps conversation timestamps, appends session events, or contends
//! with concurrent runs.

mod inputs;
mod service;
mod views;
mod wakeup;

pub use inputs::{
    AiSessionTriageFilterInput, MarkAiSessionUnreadInput, MarkAiSessionVisitedInput,
    PinAiSessionInput, SettleAiSessionInput, SnoozeAiSessionInput, UnpinAiSessionInput,
    UnsettleAiSessionInput, UnsnoozeAiSessionInput,
};
pub use service::AiSessionTriageService;
pub use views::{
    AiSessionSettledOverride, AiSessionTriageEntry, AiSessionTriagePage, AiSessionTriageView,
    AiSessionVisitView,
};
pub use wakeup::{AiSessionSnoozeWakeupReport, AiSessionSnoozeWakeupService};
