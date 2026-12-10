//! Durable ORM-backed per-principal session triage and visit/unread service.

mod events;
mod hooks;
mod limits;
mod mutations;
mod reads;
mod service;
mod snooze_wakeup;
mod views;
mod visits;

pub(crate) use events::open_triage_inbox_event_metadata;
#[allow(unused_imports)]
pub(crate) use events::{SESSION_SNOOZE_WOKE_EVENT, SESSION_TRIAGE_CHANGED_EVENT};
pub(crate) use hooks::{
    on_pending_approval, on_run_terminal, on_session_archived, on_user_input_queued,
};
pub use limits::AiSessionTriageLimits;
pub use service::OrmAiSessionTriageService;
#[allow(unused_imports)]
pub(crate) use views::{triage_record_id, visit_record_id};
