use std::{
    collections::BTreeSet,
    num::NonZeroU32,
    sync::Mutex,
    time::{Duration, Instant},
};

use hive_router::{
    GraphQLError, sonic_rs::JsonValueTrait, telemetry::logging::request_id::REQUEST_IDENTIFIERS,
};
use serde::Deserialize;
use subtle::ConstantTimeEq as _;

use crate::{RouterError, RouterErrorKind};

const LOG_TARGET: &str = "graphql_orm_router::subgraph_errors";
const OPERATION_NAME_CORRELATION: &str = "client_operation_name";
const WINDOW: Duration = Duration::from_secs(1);
const MASKED_MESSAGE: &str = "Unexpected error";

/// Client-facing message policy for GraphQL errors returned by a downstream fetch.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum SubgraphErrorMasking {
    /// Keep the engine's existing masking and response format.
    #[default]
    All,
    /// Pass through every downstream GraphQL error message. For trusted deployments only.
    None,
    /// Pass through messages only when the subgraph supplied an exact matching error code.
    AllowlistByCode {
        /// Subgraph `extensions.code` values whose messages are safe to disclose.
        codes: BTreeSet<String>,
    },
}

/// Per-runtime subgraph error masker holding unforgeable internal markers so
/// error paths that bypass `on_subgraph_execute` cannot supply a marker key to
/// disable downstream error masking.
#[derive(Clone)]
pub(crate) struct SubgraphErrorMasker {
    policy: SubgraphErrorMasking,
    marker_key: String,
    allow_token: String,
    mask_token: String,
}

impl SubgraphErrorMasker {
    pub(crate) fn new(policy: SubgraphErrorMasking) -> Result<Self, RouterError> {
        let mut key_bytes = [0_u8; 16];
        let mut allow_bytes = [0_u8; 32];
        let mut mask_bytes = [0_u8; 32];
        getrandom::fill(&mut key_bytes)
            .and_then(|()| getrandom::fill(&mut allow_bytes))
            .and_then(|()| getrandom::fill(&mut mask_bytes))
            .map_err(|_| {
                RouterError::new(
                    RouterErrorKind::Runtime,
                    "failed to initialize subgraph error masking state",
                )
            })?;
        let hex = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        Ok(Self {
            policy,
            marker_key: format!("__graphqlOrmRouterSubgraphError_{}", hex(&key_bytes)),
            allow_token: hex(&allow_bytes),
            mask_token: hex(&mask_bytes),
        })
    }

    pub(crate) fn prepare(&self, error: &mut GraphQLError) {
        let allow_message = match &self.policy {
            SubgraphErrorMasking::All => return,
            SubgraphErrorMasking::None => true,
            SubgraphErrorMasking::AllowlistByCode { codes } => error
                .extensions
                .code
                .as_ref()
                .is_some_and(|code| codes.contains(code)),
        };
        if !allow_message {
            error.message = MASKED_MESSAGE.to_owned();
        }
        // Carry the decision through Hive's entity error normalization, which
        // can clone the error, using an unforgeable per-runtime marker.
        error.extensions.extensions.clear();
        let token = if allow_message {
            &self.allow_token
        } else {
            &self.mask_token
        };
        error
            .extensions
            .extensions
            .insert(self.marker_key.clone(), token.as_str().into());
    }

    pub(crate) fn finish(&self, error: &mut GraphQLError) -> bool {
        if self.policy == SubgraphErrorMasking::All {
            return false;
        }
        let Some(marker) = error.extensions.extensions.remove(&self.marker_key) else {
            return false;
        };
        let Some(token) = marker.as_str() else {
            return false;
        };
        let allowed = bool::from(token.as_bytes().ct_eq(self.allow_token.as_bytes()));
        let masked = bool::from(token.as_bytes().ct_eq(self.mask_token.as_bytes()));
        if !allowed && !masked {
            return false;
        }
        if !allowed {
            error.message = MASKED_MESSAGE.to_owned();
        }
        // Hive masks errors with a service marker immediately after this
        // hook. The explicit policies own these messages and keep only code.
        error.extensions.service_name = None;
        error.extensions.affected_path = None;
        true
    }
}

/// How much of a downstream GraphQL error message to include in logs.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum SubgraphErrorLogMessage {
    /// Log the original message in full.
    Full,
    /// Log at most the first 256 Unicode characters.
    #[default]
    Truncated,
    /// Replace the message with a fixed placeholder.
    Redacted,
}

/// Per-router logging policy for downstream GraphQL errors.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct SubgraphErrorLogConfig {
    message: SubgraphErrorLogMessage,
    max_events_per_second: NonZeroU32,
}

impl Default for SubgraphErrorLogConfig {
    fn default() -> Self {
        Self {
            message: SubgraphErrorLogMessage::default(),
            max_events_per_second: NonZeroU32::new(20).unwrap(),
        }
    }
}

impl SubgraphErrorLogConfig {
    /// Creates the default policy of 20 events per second and truncated messages.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets how much of the downstream error message goes into the log.
    #[must_use]
    pub fn with_message(mut self, message: SubgraphErrorLogMessage) -> Self {
        self.message = message;
        self
    }

    /// Sets the shared limit on individual error events per one-second interval.
    #[must_use]
    pub fn with_max_events_per_second(mut self, maximum: NonZeroU32) -> Self {
        self.max_events_per_second = maximum;
        self
    }
}

pub(crate) fn record_client_operation_name(operation_name: Option<&str>) {
    if let Some(name) = operation_name.map(|name| prefix(name, 128))
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && tracing::enabled!(target: LOG_TARGET, tracing::Level::WARN)
    {
        // Hive's generic plugin context is shared by all operations on a
        // WebSocket. The identifiers are task-local to a single operation.
        let _ = REQUEST_IDENTIFIERS.try_with(|ids| {
            ids.set_correlation(OPERATION_NAME_CORRELATION, name);
        });
    }
}

pub(crate) struct SubgraphErrorLogger {
    config: SubgraphErrorLogConfig,
    window: Mutex<LogWindow>,
}

struct LogWindow {
    start: Instant,
    logged: u32,
    dropped: u64,
}

impl SubgraphErrorLogger {
    pub(crate) fn new(config: SubgraphErrorLogConfig) -> Self {
        Self {
            config,
            window: Mutex::new(LogWindow {
                start: Instant::now(),
                logged: 0,
                dropped: 0,
            }),
        }
    }

    pub(crate) fn log(&self, subgraph: &str, error: &GraphQLError) {
        if !tracing::enabled!(target: LOG_TARGET, tracing::Level::WARN) {
            return;
        }
        {
            let mut window = self.window.lock().expect("subgraph error log window");
            let now = Instant::now();
            if now.duration_since(window.start) >= WINDOW {
                window.start = now;
                window.logged = 0;
            }
            if window.logged == self.config.max_events_per_second.get() {
                window.dropped = window.dropped.saturating_add(1);
                return;
            }
            window.logged += 1;
        }

        let identifiers = REQUEST_IDENTIFIERS.try_with(std::sync::Arc::clone).ok();
        let operation_name = identifiers.as_ref().and_then(|ids| {
            ids.correlations
                .lock()
                .ok()?
                .get(OPERATION_NAME_CORRELATION)
                .cloned()
        });
        let message = match self.config.message {
            SubgraphErrorLogMessage::Full => &error.message,
            SubgraphErrorLogMessage::Truncated => prefix(&error.message, 256),
            SubgraphErrorLogMessage::Redacted => "[redacted]",
        };
        let response_path =
            serde_json::to_string(&error.path).expect("a GraphQL error path always serializes");
        tracing::warn!(
            target: LOG_TARGET,
            // Hive also adds `request_id` when it formats the event.
            graphql_request_id = identifiers.as_deref().map(|ids| ids.req_id()),
            operation_name = operation_name.as_deref(),
            subgraph,
            response_path = response_path.as_str(),
            "extensions.code" = error.extensions.code.as_deref(),
            subgraph_error_message = message,
            "downstream GraphQL error"
        );
    }

    pub(crate) async fn report_drops(&self) {
        let mut ticks = hive_router::tokio::time::interval(WINDOW);
        loop {
            ticks.tick().await;
            self.flush_drops();
        }
    }

    pub(crate) fn flush_drops(&self) {
        let dropped = std::mem::take(
            &mut self
                .window
                .lock()
                .expect("subgraph error log window")
                .dropped,
        );
        log_dropped(dropped);
    }
}

fn log_dropped(dropped: u64) {
    if dropped > 0 {
        tracing::warn!(target: LOG_TARGET, dropped, "downstream GraphQL error logs rate limited");
    }
}

fn prefix(text: &str, max_chars: usize) -> &str {
    text.char_indices()
        .nth(max_chars)
        .map_or(text, |(end, _)| &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unprepared_error_carrying_fixed_marker_key_is_not_trusted() {
        let policy = SubgraphErrorMasking::AllowlistByCode {
            codes: BTreeSet::from(["INVALID_INPUT".to_owned()]),
        };
        let masker = SubgraphErrorMasker::new(policy.clone()).unwrap();
        let other_masker = SubgraphErrorMasker::new(policy).unwrap();

        let mut spoofed =
            GraphQLError::from_message_and_code("internal failure detail", "INTERNAL_ERROR");
        spoofed.extensions.service_name = Some("products".to_owned());
        spoofed
            .extensions
            .extensions
            .insert("graphqlOrmRouterSubgraphError".to_owned(), true.into());

        assert!(
            !masker.finish(&mut spoofed),
            "unprepared error carrying a fixed extension key must not bypass masking"
        );
        assert_eq!(
            spoofed.extensions.service_name.as_deref(),
            Some("products"),
            "service marker must remain intact so downstream masking still applies"
        );

        // Prepared errors carry a per-instance marker that another masker
        // instance cannot accept, and disallowed codes are masked immediately.
        let mut disallowed =
            GraphQLError::from_message_and_code("internal failure detail", "INTERNAL_ERROR");
        disallowed.extensions.service_name = Some("products".to_owned());
        masker.prepare(&mut disallowed);
        assert_eq!(disallowed.message, MASKED_MESSAGE);
        assert!(!other_masker.finish(&mut disallowed));
        assert!(masker.finish(&mut disallowed));
        assert_eq!(disallowed.message, MASKED_MESSAGE);
        assert!(disallowed.extensions.service_name.is_none());

        let mut allowed = GraphQLError::from_message_and_code("bad input", "INVALID_INPUT");
        allowed.extensions.service_name = Some("products".to_owned());
        masker.prepare(&mut allowed);
        assert!(masker.finish(&mut allowed));
        assert_eq!(allowed.message, "bad input");
        assert!(allowed.extensions.service_name.is_none());
    }
}
