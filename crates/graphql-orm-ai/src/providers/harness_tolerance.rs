//! The one rule for content that a local harness adds to its protocol.
//!
//! A harness gains optional fields and notifications between releases. Most of
//! them are display metadata, and refusing them ends a healthy run. Some of
//! them report an effect, a permission or a changed meaning, and ignoring
//! those would hide something that the runtime must account for. This module
//! decides between the two by name and shape only:
//!
//! 1. **Requests are never tolerated.** A message that expects an answer is
//!    refused unless the adapter knows it. So is every unknown field on a
//!    known tool request. Nothing here is called for requests.
//! 2. **A reviewed message keeps its own rule.** This module is asked only
//!    about names the adapter does not know. Unknown values of a known
//!    discriminator, such as a new item type, stay refused.
//! 3. **An unknown field is dropped when its name is informational.** It is
//!    refused when the name, a nested name, or a nested discriminator value
//!    contains a word for an effect, a permission, a tool, model input or
//!    output, a destination, a model or configuration change, accounting, or a
//!    failed outcome. It is also refused when it names a thread or session,
//!    because that binds the message. An explicit `null` is the same as an
//!    absent optional field.
//! 4. **An unknown notification is dropped under the same rule**, and only
//!    when it is small, has an object payload, and its name describes neither
//!    a turn or item nor the start or end of an activity. The adapter limits
//!    how many it drops and checks the session that the message names.
//!
//! An unrecognized word is informational. The lists are therefore deliberately
//! broad: a false refusal costs one run, and a false acceptance hides an event.
//!
//! Nothing that this module looks at leaves it. The result is accept or
//! refuse, without the name or the value.

use serde::de::{Deserialize, Deserializer, Error as _, MapAccess, Visitor};
use serde_json::{Map, Value};

/// Largest unknown notification that is dropped, in bytes.
pub(crate) const MAXIMUM_UNKNOWN_NOTIFICATION_BYTES: usize = 8 * 1024;
/// Most unknown notifications that are dropped in one turn.
pub(crate) const MAXIMUM_UNKNOWN_NOTIFICATIONS: u16 = 256;

const MAXIMUM_NAME_BYTES: usize = 128;
const MAXIMUM_DEPTH: usize = 8;

/// Matched anywhere in a name, so `toolcall` and `autoApproved` are found too.
const EFFECT_STEMS: &[&str] = &[
    "agent",
    "approv",
    "callback",
    "command",
    "compact",
    "config",
    "consent",
    "credential",
    "download",
    "elicit",
    "exec",
    "hook",
    "install",
    "instruct",
    "invoc",
    "invok",
    "mcp",
    "password",
    "permiss",
    "plugin",
    "sandbox",
    "secret",
    "shell",
    "skill",
    "spawn",
    "terminal",
    "tool",
    "upload",
];

/// Matched as complete words of a name.
#[rustfmt::skip]
const EFFECT_WORDS: &[&str] = &[
    // Effects on the machine or the session.
    "action", "actions", "argument", "arguments", "background", "call", "called", "calls", "create", "created", "cwd",
    "delete", "deleted", "diff", "directory", "edit", "edited", "edits", "effect", "effects", "file", "files", "fork",
    "forked", "function", "functions", "job", "jobs", "patch", "patches", "path", "paths",
    "process", "processes", "remove", "removed", "run", "runs", "script", "scripts", "task",
    "tasks", "worker", "workers", "write", "writes", "written",
    // Permissions, identity and questions to the user.
    "access", "account", "answer", "auth", "authorization", "authorize", "authorized", "control",
    "grant", "granted", "login", "logout", "prompt", "question", "questions", "remote", "reply",
    "request", "requested", "requests", "token", "tokens",
    // Model input and output, which must not be lost unseen.
    "citation", "citations", "content", "contents", "input", "inputs", "output", "outputs",
    "payload", "reasoning", "response", "responses", "result", "results", "thinking", "thought",
    "thoughts",
    // Destinations.
    "destination", "domain", "domains", "endpoint", "host", "hosts", "network", "proxy", "uri",
    "uris", "url", "urls",
    // What executes, and under which settings.
    "disable", "disabled", "effort", "enable", "enabled", "fallback", "mode", "model", "models", "override", "overrides", "policy", "reroute",
    "rerouted", "setting", "settings",
    // Accounting.
    "billing", "cost", "credits", "limit", "limits", "quota", "usage",
    // Outcomes that change how a known message must be read.
    "abort", "aborted", "cancel", "canceled", "cancelled", "denied", "error", "errors", "fail",
    "failed", "failure", "incomplete", "interrupt", "interrupted", "partial", "refusal",
    "refused", "reject", "rejected", "replace", "replaced", "reset", "retries", "retry",
    "retrying", "rewrite", "rewritten", "rollback", "supersede", "superseded", "supersedes",
    "truncated", "truncation", "undo",
    // Bound lifecycles.
    "item", "items", "turn", "turns",
];

/// Words that make an unknown *message* the lifecycle of an activity. They
/// are harmless in field names such as `startedAtMs`.
#[rustfmt::skip]
const LIFECYCLE_WORDS: &[&str] = &[
    "archived", "began", "begin", "close", "closed", "complete", "completed", "end", "ended",
    "exit", "exited", "expired", "finished", "killed", "pending", "resolved", "shutdown", "start",
    "started", "stop", "stopped", "terminated", "unloaded", "waiting",
];

/// Last word of a key whose string value names a kind rather than free text.
const DISCRIMINATOR_WORDS: &[&str] = &[
    "event", "flag", "flags", "kind", "method", "reason", "state", "status", "type", "update",
];

/// Words for what a message is bound to.
const BINDING_WORDS: &[&str] = &["session", "sessions", "thread", "threads"];

/// Whether a field such as `threadId` says what its message belongs to. A
/// display field such as `threadName` does not.
fn names_binding(name: &str) -> bool {
    let words = words(name);
    words
        .iter()
        .any(|word| BINDING_WORDS.contains(&word.as_str()))
        && words.last().is_some_and(|word| {
            BINDING_WORDS.contains(&word.as_str()) || matches!(word.as_str(), "id" | "ids")
        })
}

fn informational_field_name(name: &str) -> bool {
    informational_words(name) && !names_binding(name)
}

/// Whether an unknown message with this name may be described at all.
fn informational_name(name: &str) -> bool {
    valid_name(name) && informational_words(name)
}

/// Whether an unknown message with this name may be dropped.
fn informational_message_name(name: &str) -> bool {
    informational_name(name)
        && !words(name)
            .iter()
            .any(|word| LIFECYCLE_WORDS.contains(&word.as_str()))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAXIMUM_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/'))
        && name.bytes().any(|byte| byte.is_ascii_alphabetic())
}

fn informational_words(text: &str) -> bool {
    let words = words(text);
    let joined = words.concat();
    !EFFECT_STEMS.iter().any(|stem| joined.contains(stem))
        && !words
            .iter()
            .any(|word| EFFECT_WORDS.contains(&word.as_str()))
}

/// Splits a name at separators and at camel-case boundaries, in lower case.
fn words(text: &str) -> Vec<String> {
    let characters = text.chars().collect::<Vec<_>>();
    let mut words = vec![String::new()];
    for (index, character) in characters.iter().enumerate() {
        let starts_word = !character.is_alphanumeric()
            || (character.is_uppercase()
                && index > 0
                && (!characters[index - 1].is_uppercase()
                    || characters
                        .get(index + 1)
                        .is_some_and(|next| next.is_lowercase())));
        if starts_word && words.last().is_some_and(|word| !word.is_empty()) {
            words.push(String::new());
        }
        if character.is_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.extend(character.to_lowercase());
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

fn informational_field(name: &str, value: &Value) -> bool {
    valid_name(name)
        && (value.is_null()
            || (informational_field_name(name) && informational_value(name, value, 0)))
}

fn informational_value(name: &str, value: &Value, depth: usize) -> bool {
    if depth > MAXIMUM_DEPTH {
        return false;
    }
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
        // Free text can contain any word. Only the value of a discriminator
        // says what the field means.
        Value::String(text) => {
            !words(name)
                .last()
                .is_some_and(|word| DISCRIMINATOR_WORDS.contains(&word.as_str()))
                || informational_words(text)
        }
        Value::Array(values) => values
            .iter()
            .all(|value| informational_value(name, value, depth + 1)),
        Value::Object(fields) => fields.iter().all(|(name, value)| {
            value.is_null()
                || (informational_field_name(name) && informational_value(name, value, depth + 1))
        }),
    }
}

/// Whether every field outside `known` may be dropped.
pub(crate) fn tolerates_unknown_fields(fields: &Map<String, Value>, known: &[&str]) -> bool {
    fields
        .iter()
        .all(|(name, value)| known.contains(&name.as_str()) || informational_field(name, value))
}

/// Whether a notification that the adapter does not know may be dropped.
///
/// `name` is the method or event type. `frame_bytes` is the size of the
/// complete message. `checked` are the binding fields of `payload`, such as
/// `threadId`, that the caller has compared. The caller has also proven that
/// the message is no request, and applies [`MAXIMUM_UNKNOWN_NOTIFICATIONS`].
pub(crate) fn tolerates_unknown_notification(
    name: &str,
    payload: &Map<String, Value>,
    checked: &[&str],
    frame_bytes: usize,
) -> bool {
    frame_bytes <= MAXIMUM_UNKNOWN_NOTIFICATION_BYTES
        && informational_message_name(name)
        && tolerates_unknown_fields(payload, checked)
}

/// Flattened remainder of a typed protocol object.
///
/// Deserializing fails when an unknown field may not be dropped. The value
/// keeps nothing but whether a field was dropped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DroppedFields;

impl<'de> Deserialize<'de> for DroppedFields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        read_unknown_fields(deserializer, informational_field).map(|_| Self)
    }
}

/// Like [`DroppedFields`] for a token-usage object, which may also gain token
/// counters. The owner must prove that its total still equals its parts when
/// [`Self::any`] is true, because an added counter could be charged separately.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DroppedUsageFields {
    any: bool,
}

impl DroppedUsageFields {
    pub(crate) const fn any(self) -> bool {
        self.any
    }
}

impl<'de> Deserialize<'de> for DroppedUsageFields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        read_unknown_fields(deserializer, |name, value| {
            informational_field(name, value)
                || (valid_name(name)
                    && value.is_u64()
                    && words(name).last().is_some_and(|word| word == "tokens"))
        })
        .map(|any| Self { any })
    }
}

fn read_unknown_fields<'de, D: Deserializer<'de>>(
    deserializer: D,
    tolerated: impl Fn(&str, &Value) -> bool,
) -> Result<bool, D::Error> {
    struct Fields<F>(F);

    impl<'de, F: Fn(&str, &Value) -> bool> Visitor<'de> for Fields<F> {
        type Value = bool;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("informational protocol fields")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<bool, A::Error> {
            let mut any = false;
            while let Some((name, value)) = fields.next_entry::<String, Value>()? {
                if !(self.0)(&name, &value) {
                    // Deliberately without the peer-provided name.
                    return Err(A::Error::custom("protocol field refused"));
                }
                any = true;
            }
            Ok(any)
        }
    }

    deserializer.deserialize_map(Fields(tolerated))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn fields(value: Value) -> Map<String, Value> {
        value.as_object().expect("test object").clone()
    }

    #[test]
    fn names_split_into_words() {
        assert_eq!(words("startedAtMs"), ["started", "at", "ms"]);
        assert_eq!(words("MCPServerName"), ["mcp", "server", "name"]);
        assert_eq!(
            words("_x.ai/queue-changed"),
            ["x", "ai", "queue", "changed"]
        );
        assert!(words("--").is_empty());
    }

    #[test]
    fn informational_fields_are_dropped() {
        for value in [
            json!({"displayTitle": "Run the tool with approval"}),
            json!({"threadName": "x", "sessionTitle": "x", "threadId": null}),
            json!({"startedAtMs": 1, "completedAtMs": 2}),
            json!({"emittedBy": {"release": "1.2.3", "labels": ["a", "b"]}}),
            json!({"approvalId": null, "error": null}),
            json!({"phaseKind": "warmup"}),
        ] {
            assert!(
                tolerates_unknown_fields(&fields(value.clone()), &[]),
                "{value}"
            );
        }
        assert!(tolerates_unknown_fields(
            &fields(json!({"tool": "x"})),
            &["tool"]
        ));
    }

    #[test]
    fn fields_that_can_carry_an_effect_or_another_meaning_are_refused() {
        for value in [
            json!({"toolCall": {}}),
            json!({"threadId": "other"}),
            json!({"detail": {"parent_session_id": "other"}}),
            json!({"rawOutput": "x"}),
            json!({"content": []}),
            json!({"searchEnabled": true}),
            json!({"toolcall": false}),
            json!({"autoApproved": true}),
            json!({"commandLine": "x"}),
            json!({"changedFiles": []}),
            json!({"permissionProfile": "x"}),
            json!({"additionalUrls": []}),
            json!({"reroutedModel": "x"}),
            json!({"lastError": "x"}),
            json!({"accessToken": "x"}),
            json!({"detail": {"nested": {"mcpServer": 1}}}),
            json!({"detail": [{"status": "waitingOnApproval"}]}),
            json!({"activeFlags": ["waitingOnApproval"]}),
            json!({"status": "failed"}),
            json!({"": 1}),
            json!({"na\nme": 1}),
            json!({"n\u{e4}me": 1}),
            json!({"x".repeat(129): null}),
        ] {
            assert!(
                !tolerates_unknown_fields(&fields(value.clone()), &[]),
                "{value}"
            );
        }
        let mut deep = json!(1);
        for _ in 0..12 {
            deep = json!({"detail": deep});
        }
        assert!(!tolerates_unknown_fields(&fields(deep), &[]));
    }

    #[test]
    fn only_small_informational_notifications_are_dropped() {
        let tolerated = |name: &str, payload: Value| {
            let bytes = serde_json::to_vec(&payload).expect("payload").len();
            tolerates_unknown_notification(name, &fields(payload), &["threadId"], bytes)
        };
        assert!(tolerated(
            "thread/name/updated",
            json!({"threadId": "t", "name": "Run a tool"})
        ));
        assert!(tolerated(
            "_x.ai/tips/update",
            json!({"tips": ["edit the file"]})
        ));
        for name in [
            "item/futureThing",
            "turn/plan/updated",
            "thread/closed",
            "thread/realtime/started",
            "thread/tokenUsage/future",
            "model/rerouted",
            "hook/ran",
            "serverRequest/resolved",
            "approval/future",
            "thread/name/updated\nforged",
            "",
        ] {
            assert!(!tolerated(name, json!({})), "{name}");
        }
        assert!(!tolerated(
            "thread/name/updated",
            json!({"turnId": "turn-1"})
        ));
        assert!(!tolerated(
            "thread/name/updated",
            json!({"sessionId": "session-1"})
        ));
        assert!(!tolerated(
            "thread/name/updated",
            json!({"name": "x".repeat(8 * 1024)})
        ));
    }

    #[test]
    fn a_refusal_carries_no_peer_content() {
        let error = serde_json::from_value::<DroppedFields>(json!({"toolSensitive": "sensitive"}))
            .expect_err("an unknown tool field is refused");
        assert!(
            !format!("{error:?} {error}")
                .to_lowercase()
                .contains("sensitive")
        );
        let usage = |value: Value| serde_json::from_value::<DroppedUsageFields>(value);
        assert!(!usage(json!({})).expect("no fields").any());
        assert!(
            usage(json!({"cacheWriteLongInputTokens": 3}))
                .expect("counter")
                .any()
        );
        assert!(usage(json!({"cacheWriteLongInputTokens": -3})).is_err());
        assert!(usage(json!({"costUsd": 3})).is_err());
    }
}
