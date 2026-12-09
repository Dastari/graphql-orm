use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum ClientMethod {
    Initialize,
    ThreadStart,
    ThreadResume,
    ThreadDelete,
    ThreadList,
    TurnStart,
    TurnInterrupt,
}

#[derive(Clone)]
pub(in super::super) struct ThreadAbsenceScanState {
    pub(in super::super) target_fingerprint: String,
    pub(in super::super) archived: bool,
    pub(in super::super) next_cursor: Option<String>,
    pub(in super::super) seen_cursor_fingerprints: BTreeSet<String>,
    pub(in super::super) pages: usize,
    pub(in super::super) records: usize,
    pub(in super::super) awaiting_response: bool,
}

impl std::fmt::Debug for ThreadAbsenceScanState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ThreadAbsenceScanState")
            .field("target", &"<opaque-reference-fingerprint>")
            .field("archived", &self.archived)
            .field(
                "next_cursor",
                &self.next_cursor.as_ref().map(|_| "<opaque>"),
            )
            .field("seen_cursor_count", &self.seen_cursor_fingerprints.len())
            .field("pages", &self.pages)
            .field("records", &self.records)
            .field("awaiting_response", &self.awaiting_response)
            .finish()
    }
}

/// Internal response/notification observation phase for one thread lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum ThreadLifecyclePhase {
    Ready,
    AwaitingResponseAndStarted,
    AwaitingResponse,
    AwaitingStarted,
    Complete,
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum ThreadLifecycleOperation {
    Start,
    Resume,
}

pub(in super::super) fn client_method_name(method: ClientMethod) -> &'static str {
    match method {
        ClientMethod::Initialize => "initialize",
        ClientMethod::ThreadStart => "thread/start",
        ClientMethod::ThreadResume => "thread/resume",
        ClientMethod::ThreadDelete => "thread/delete",
        ClientMethod::ThreadList => "thread/list",
        ClientMethod::TurnStart => "turn/start",
        ClientMethod::TurnInterrupt => "turn/interrupt",
    }
}
