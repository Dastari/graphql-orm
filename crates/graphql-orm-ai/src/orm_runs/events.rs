//! Fenced session events and run-event metadata.

mod metadata;
mod proposal;
mod stream_events;
mod terminal;
mod ui_intent;

#[cfg(all(test, feature = "sqlite"))]
pub(super) use metadata::TERMINAL_EVENT_METADATA_FORMAT_V2;
pub(crate) use metadata::{
    PROVIDER_SESSION_REBOUND_EVENT, PROVIDER_SESSION_RESET_EVENT, open_metadata_only_event,
    open_terminal_event_metadata, provider_session_event_metadata,
};
#[cfg(feature = "provider-openai-core")]
pub(crate) use terminal::session_accepts_terminal_event;
pub(crate) use terminal::{
    append_attempt_outcome, append_terminal_run_event, append_terminal_run_event_with_filtering,
    append_terminal_run_event_with_step_policy, terminal_event_session,
};
