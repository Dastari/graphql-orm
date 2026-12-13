//! Keeps a public WebSocket usable after an operation panicked.
//!
//! The gateway forwards operations over one private WebSocket to Hive, whose
//! message handler this crate cannot wrap. Where a panic in Hive ends up
//! depends on what else runs on the private connection:
//!
//! * If nothing else is in progress, it ends the private connection. The
//!   gateway answers every operation that was using it and connects again
//!   ([`replace_private_connection`]).
//! * Otherwise only the operation ends, without any answer. The gateway finds
//!   it by watching the request identifiers Hive holds for each operation
//!   ([`answer_vanished_operations`]).
//!
//! Panics in the gateway's own code are contained where they happen.

use std::{cell::RefCell, future::Future, rc::Weak, time::Duration};

use hive_router::{
    ntex::{rt, web::ws},
    telemetry::logging::request_id::RequestIdentifiers,
    tokio::{self, sync::oneshot},
};
use serde_json::{Value, json};

use super::{
    ConnectionPhase, ConnectionState, ControlSink, Operation, PublicWsSink, SharedConnectionState,
    close_message, connect_internal, continuity_error, forward_subscribe, send_best_effort,
};
use crate::containment::{INTERNAL_ERROR, contain};

/// How often a connection looks for operations that ended without an answer.
pub(super) const VANISHED_OPERATION_CHECK: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(5)
};

/// Lives as long as Hive works on one operation.
pub(crate) type OperationLife = std::sync::Weak<RequestIdentifiers>;

/// What a connection keeps to recover its private transport.
#[derive(Default)]
pub(super) struct Recovery {
    /// Opens a replacement private connection. Kept in memory until the public
    /// connection ends, and never logged.
    pub(super) bearer: Option<String>,
    /// Set while a replacement connection waits for its acknowledgement, which
    /// the client must not see.
    pub(super) acknowledged: Option<oneshot::Sender<()>>,
    probe: Option<Probe>,
    /// The last operation sent over an earlier private connection.
    replaced_after: u64,
    /// Hive's side can no longer shut the private connection down by itself,
    /// because an operation on it never finished.
    pub(super) stalled: bool,
}

/// Operations that Hive has stopped working on while the gateway still waits
/// for their last message. That message is in transit for an operation that
/// ended normally, so a ping that follows it settles the question.
struct Probe {
    operations: Vec<(String, String)>,
    answered: bool,
}

/// The private side of a connection that is being closed.
pub(super) struct PrivateSink {
    pub(super) sink: ws::WsSink,
    /// Operations to end first, because Hive will not do so itself.
    pub(super) open: Vec<String>,
}

impl ControlSink for PrivateSink {
    async fn send_control(&self, message: ws::Message) -> bool {
        for internal_id in &self.open {
            let complete = json!({"id": internal_id, "type": "complete"});
            let complete = ws::Message::Text(complete.to_string().into());
            if !self.sink.send_control(complete).await {
                return false;
            }
        }
        self.sink.send_control(message).await
    }
}

impl Operation {
    fn ended_in_hive(&self) -> bool {
        self.life
            .as_ref()
            .is_some_and(|life| life.strong_count() == 0)
    }
}

fn internal_error(id: &str) -> Value {
    let (message, code) = INTERNAL_ERROR;
    json!({"id": id, "type": "error", "payload": [{
        "message": message, "extensions": {"code": code}
    }]})
}

/// Runs one task of a connection. A task that panics closes the connection,
/// because it can no longer enforce what it was watching.
pub(super) fn spawn_connection_task(
    stage: &'static str,
    state: Weak<RefCell<ConnectionState>>,
    sink: PublicWsSink,
    task: impl Future<Output = ()> + 'static,
) {
    rt::spawn(async move {
        if contain(stage, task).await.is_none()
            && let Some(state) = state.upgrade()
        {
            let close = state.borrow_mut().close_after_panic();
            if let Some(close) = close {
                // The peer may already have gone.
                let _ = sink.send(close).await;
            }
        }
    });
}

impl ConnectionState {
    pub(super) fn close_after_panic(&mut self) -> Option<ws::Message> {
        self.terminate_with_public_close(1011, "Internal server error")
    }
}

/// Forwards a `subscribe` message. If that panics, the client gets an error for
/// the operation, its slot is released and the connection stays open.
pub(super) async fn forward_subscribe_contained(
    message: Value,
    state: SharedConnectionState,
) -> Option<ws::Message> {
    let id = message.get("id").and_then(Value::as_str).map(str::to_owned);
    let previous = state.borrow().next_operation;
    let forwarded = forward_subscribe(message, state.clone());
    if let Some(reply) = contain("WebSocket operation", forwarded).await {
        return reply;
    }
    let Some(id) = id else {
        return state.borrow_mut().close_after_panic();
    };
    let private = {
        let mut state = state.borrow_mut();
        // Remove only what this message inserted.
        let internal_id = state
            .operations
            .get(&id)
            .filter(|operation| {
                let sequence = operation.internal_id.parse::<u64>();
                sequence.is_ok_and(|sequence| sequence > previous)
            })
            .map(|operation| operation.internal_id.clone());
        internal_id.and_then(|internal_id| {
            state.remove_operation(&id);
            let metrics = state.gateway.metrics.clone();
            Some((state.internal_sink.clone()?, internal_id, metrics))
        })
    };
    if let Some((private, internal_id, metrics)) = private {
        let complete = json!({"id": internal_id, "type": "complete"});
        let complete = ws::Message::Text(complete.to_string().into());
        send_best_effort(&private, complete, &metrics).await;
    }
    Some(ws::Message::Text(internal_error(&id).to_string().into()))
}

/// Takes a private message that concerns recovery only.
pub(super) fn recovery_message(kind: Option<&str>, state: &mut ConnectionState) -> bool {
    match kind {
        Some("connection_ack") => state
            .recovery
            .acknowledged
            .take()
            .is_some_and(|acknowledged| acknowledged.send(()).is_ok()),
        Some("pong") => state.recovery.probe.as_mut().is_some_and(|probe| {
            probe.answered = true;
            true
        }),
        _ => false,
    }
}

/// Answers operations that ended in Hive without a last message.
pub(super) async fn answer_vanished_operations(
    private: &ws::WsSink,
    public: &PublicWsSink,
    state: &SharedConnectionState,
) {
    let (vanished, ask, metrics) = {
        let mut state = state.borrow_mut();
        if state.phase != ConnectionPhase::Ready {
            return;
        }
        let mut vanished = Vec::new();
        if state
            .recovery
            .probe
            .as_ref()
            .is_some_and(|probe| probe.answered)
            && let Some(probe) = state.recovery.probe.take()
        {
            for (id, internal_id) in probe.operations {
                // The client may have used the ID again in the meantime.
                let waiting = state.operations.get(&id);
                if waiting.is_some_and(|operation| operation.internal_id == internal_id) {
                    state.remove_operation(&id);
                    vanished.push(id);
                }
            }
            state.recovery.stalled |= !vanished.is_empty();
        }
        let mut ask = false;
        if state.recovery.probe.is_none() {
            let operations = state
                .operations
                .iter()
                .filter(|(_, operation)| operation.ended_in_hive())
                .map(|(id, operation)| (id.clone(), operation.internal_id.clone()))
                .collect::<Vec<_>>();
            if !operations.is_empty() {
                ask = true;
                state.recovery.probe = Some(Probe {
                    operations,
                    answered: false,
                });
            }
        }
        (vanished, ask, state.gateway.metrics.clone())
    };
    for id in vanished {
        hive_router::tracing::error!("a WebSocket operation ended without a result");
        let error = ws::Message::Text(internal_error(&id).to_string().into());
        send_best_effort(public, error, &metrics).await;
    }
    if ask {
        let ping = ws::Message::Text(json!({"type": "ping"}).to_string().into());
        send_best_effort(private, ping, &metrics).await;
    }
}

/// Opens a new private connection after the previous one ended without a
/// close message, and answers the operations it ran. Returns `false` if the public
/// connection cannot go on.
///
/// Each replacement needs an operation that the previous connection was given,
/// so a transport that keeps failing by itself ends the public connection
/// instead.
pub(super) async fn replace_private_connection(
    public: &PublicWsSink,
    state: &SharedConnectionState,
) -> bool {
    let gate = state.borrow().subscribe_gate.clone();
    // Held until the new connection is ready, so that later operations wait.
    let _gate = gate.lock().await;
    let (gateway, bearer, answers) = {
        let mut state = state.borrow_mut();
        let given = state.next_operation;
        if state.phase != ConnectionPhase::Ready || given == state.recovery.replaced_after {
            return false;
        }
        let Some(bearer) = state.recovery.bearer.clone() else {
            return false;
        };
        let answers = state
            .operations
            .iter()
            .map(|(id, operation)| {
                // Only an operation that Hive still held can be started again
                // safely: the others include the one that failed.
                let answer = if operation.subscription && !operation.ended_in_hive() {
                    continuity_error(id)
                } else {
                    internal_error(id)
                };
                (id.clone(), answer)
            })
            .collect::<Vec<_>>();
        for (id, _) in &answers {
            state.remove_operation(id);
        }
        state.internal_sink = None;
        state.recovery.probe = None;
        state.recovery.stalled = false;
        state.recovery.replaced_after = given;
        (state.gateway.clone(), bearer, answers)
    };
    hive_router::tracing::error!(
        operations = answers.len(),
        "the private subscription transport ended unexpectedly; opening another one"
    );
    for (_, answer) in answers {
        let answer = ws::Message::Text(answer.to_string().into());
        send_best_effort(public, answer, &gateway.metrics).await;
    }
    let (acknowledged, acknowledgement) = oneshot::channel();
    state.borrow_mut().recovery.acknowledged = Some(acknowledged);
    let connected = connect_internal(&gateway, &bearer, public.clone(), state.clone());
    if connected.await.is_err() {
        return false;
    }
    let timeout = gateway.config.connection_init_timeout;
    matches!(
        tokio::time::timeout(timeout, acknowledgement).await,
        Ok(Ok(()))
    )
}

/// Waits for a private connection that refused a message to end. Its
/// operations are then answered by [`replace_private_connection`] or by
/// closing the public connection.
pub(super) async fn private_connection_ended(state: &SharedConnectionState) -> bool {
    let (closed, timeout) = {
        let state = state.borrow();
        let timeout = state.gateway.config.connection_init_timeout;
        (state.internal_closed.clone(), timeout)
    };
    let Some(mut closed) = closed else {
        return false;
    };
    let ended = closed.wait_for(|closed| *closed);
    tokio::time::timeout(timeout, ended).await.is_ok()
}

/// Ends a private connection that was opened but never acknowledged.
pub(super) async fn abandon_private_connection(
    private: Option<PrivateSink>,
    metrics: &crate::metrics::RouterMetrics,
) {
    if let Some(private) = private {
        let close = close_message(1000, "Client disconnected");
        send_best_effort(&private, close, metrics).await;
    }
}
