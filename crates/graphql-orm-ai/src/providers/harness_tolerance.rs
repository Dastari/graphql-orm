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
//! 3. **An unknown field is dropped when its name is informational.** A name
//!    is split into tokens at case changes, separators and digits, and each
//!    token is compared whole: `createdAt` is `created` and `at`, and
//!    `contextWindow` contains no `text`. A short list of known one-word
//!    compounds, such as `inputtokens` or `threadid`, is split as well. The
//!    field is refused when a token of its name, or of a nested name, is a
//!    word for an effect, a permission or approval, a tool, model input or
//!    output, a destination, a model or configuration change, accounting, an
//!    outcome, or a turn or item; or when the name is a reference (`fooId`,
//!    `fooKey`, `fooRef`, `threadIdV2`) or names a thread, session,
//!    conversation or chat. Values are free text, except under a
//!    discriminator key such as `type`, `status`, `phase` or `stopReason`,
//!    whose value is compared with the same words except those for model
//!    input and output. An explicit `null` is the same as an absent optional
//!    field.
//! 4. **An unknown notification is dropped under the same rule**, and only
//!    when it is small, has an object payload, and its name describes neither
//!    a turn or item nor the start or end of an activity. The adapter limits
//!    how many it drops and checks the session that the message names.
//! 5. **An unknown token counter is refused.** Its name has the token
//!    `tokens`. The adapter cannot prove that the reported total contains it.
//!
//! This is a heuristic on names and discriminator values. It cannot read
//! meaning into a name such as `widget` that is not on its lists; the pinned
//! and admitted harness version is the primary guard. An unrecognized token is
//! informational.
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

/// Tokens for effects on the machine or the session, tools, and what
/// executes under which settings.
#[rustfmt::skip]
const EFFECT_TOKENS: &[&str] = &[
    "action", "actions", "agent", "agents", "arg", "args", "argument", "arguments", "background",
    "call", "callback", "callbacks", "called", "calls", "command", "commands", "compact",
    "compacted", "compaction", "config", "configuration", "configured", "cwd", "delete",
    "deleted", "diff", "diffs", "directory", "disable", "disabled", "download", "downloaded",
    "edit", "edited", "edits", "effect", "effects", "effort", "enable", "enabled", "exec",
    "execute", "executed", "execution", "fallback", "file", "files", "fork", "forked",
    "function", "functions", "hook", "hooks", "install", "installed", "instruction",
    "instructions", "invocation", "invoke", "invoked", "job", "jobs", "mcp", "mode", "model",
    "models", "override", "overrides", "patch", "patches", "path", "paths", "plugin", "plugins",
    "policy", "process", "processes", "remove", "removed", "reroute", "rerouted", "run", "runs",
    "sandbox", "script", "scripts", "setting", "settings", "shell", "skill", "skills", "spawn",
    "spawned", "subagent", "subagents", "task", "tasks", "terminal", "tool", "tools", "upload",
    "uploaded", "worker", "workers", "write", "writes", "written",
];

/// Tokens for permissions, identity, secrets and questions to the user.
#[rustfmt::skip]
const PERMISSION_TOKENS: &[&str] = &[
    "access", "account", "accounts", "allow", "allowed", "allowlist", "approval", "approvals",
    "approve", "approved", "approver", "auth", "authenticated", "authentication",
    "authorization", "authorize", "authorized", "auto", "block", "blocked", "bypass", "consent",
    "control", "credential", "credentials", "danger", "dangerous", "decision", "deny", "denylist",
    "elevate", "elevated", "elevation", "elicit", "elicitation", "escalate", "escalated",
    "escalation", "grant", "granted", "login", "logout", "password", "permission",
    "permissions", "permit", "privilege", "privileged", "privileges", "prompt", "prompts",
    "question", "questions", "remote", "reply", "request", "requested", "requests", "secret",
    "secrets", "sudo", "token", "trust", "trusted", "unsafe", "verdict", "yolo",
];

/// Tokens for model input and output, which must not be lost unseen.
#[rustfmt::skip]
const MODEL_IO_TOKENS: &[&str] = &[
    "answer", "answers", "artifact", "artifacts", "assistant", "attachment", "attachments",
    "audio", "body", "candidate", "candidates", "choice", "choices", "chunk", "chunks",
    "citation", "citations", "commentary", "completion", "completions", "content", "contents",
    "delta", "deltas", "image", "images", "input", "inputs", "markdown", "media", "message",
    "messages", "output", "outputs", "payload", "plan", "plans", "reasoning", "response",
    "responses", "result", "results", "stderr", "stdout", "summaries", "summary", "text",
    "thinking", "thought", "thoughts", "transcript", "transcripts",
];

/// Tokens for destinations.
#[rustfmt::skip]
const DESTINATION_TOKENS: &[&str] = &[
    "destination", "destinations", "domain", "domains", "endpoint", "endpoints", "host", "hosts",
    "network", "proxy", "uri", "uris", "url", "urls",
];

/// Tokens for accounting. `tokens` makes every unknown token counter one.
#[rustfmt::skip]
const ACCOUNTING_TOKENS: &[&str] = &[
    "balance", "bill", "billable", "billed", "billing", "budget", "budgets", "cents", "charge",
    "charged", "charges", "cost", "costs", "credit", "credits", "dollars", "fee", "fees",
    "invoice", "limit", "limited", "limits", "metered", "overage", "payment", "price", "prices",
    "pricing", "quota", "quotas", "spend", "spent", "tokens", "usage", "usd",
];

/// Tokens for outcomes that change how a known message must be read, and for
/// the bound lifecycles of turns and items.
#[rustfmt::skip]
const OUTCOME_TOKENS: &[&str] = &[
    "abort", "aborted", "cancel", "canceled", "cancellation", "cancelled", "crash", "crashed",
    "denied", "error", "errors", "exhausted", "exit", "exited", "expire", "expired", "fail",
    "failed", "failure", "failures", "fatal", "filter", "filtered", "filters", "forbidden",
    "incomplete", "interrupt",
    "interrupted", "item", "items", "killed", "outcome", "partial", "redacted", "refusal",
    "refused", "reject", "rejected", "replace", "replaced", "reset", "retries", "retry",
    "retrying", "rewrite", "rewritten", "rollback", "safety", "stopped", "supersede",
    "superseded", "terminated", "throttled", "timed", "timeout", "timeouts", "truncated",
    "truncation", "turn", "turns", "undo",
];

/// Tokens that make an unknown *message* the lifecycle of an activity. They
/// are harmless in field names such as `startedAtMs`.
#[rustfmt::skip]
const LIFECYCLE_TOKENS: &[&str] = &[
    "archived", "began", "begin", "close", "closed", "complete", "completed", "end", "ended",
    "exit", "exited", "expired", "finished", "killed", "pending", "resolved", "shutdown", "start",
    "started", "stop", "stopped", "terminated", "unloaded", "waiting",
];

/// Last tokens of a key whose string value names a kind rather than free text.
#[rustfmt::skip]
const DISCRIMINATOR_TOKENS: &[&str] = &[
    "category", "code", "decision", "disposition", "event", "finish", "flag", "flags", "kind",
    "level", "method", "outcome", "phase", "reason", "result", "severity", "stage", "state",
    "status", "stop", "type", "update", "verdict",
];

/// Tokens of what a message is bound to.
#[rustfmt::skip]
const BINDING_TOKENS: &[&str] = &[
    "chat", "chats", "conversation", "conversations", "parent", "parents", "session", "sessions",
    "thread", "threads",
];

/// Tokens of a reference to another object, anywhere in a name.
#[rustfmt::skip]
const REFERENCE_TOKENS: &[&str] = &[
    "cursor", "cursors", "guid", "guids", "handle", "handles", "id", "identifier",
    "identifiers", "ids", "key", "keys", "ref", "reference", "references", "refs", "uid", "uids",
    "uuid", "uuids",
];

/// Trailing tokens that version a name, such as `threadIdV2`.
const VERSION_TOKENS: &[&str] = &["legacy", "new", "next", "old", "prev", "previous", "v"];

/// One-word compounds that harnesses use, split into their tokens. This is
/// the only matching inside a token.
#[rustfmt::skip]
const COMPOUNDS: &[(&str, &[&str])] = &[
    ("accesstoken", &["access", "token"]),
    ("accountid", &["account", "id"]),
    ("apikey", &["api", "key"]),
    ("autoapprove", &["auto", "approve"]),
    ("autoapproved", &["auto", "approved"]),
    ("cachedtokens", &["cached", "tokens"]),
    ("callid", &["call", "id"]),
    ("chatid", &["chat", "id"]),
    ("conversationid", &["conversation", "id"]),
    ("errorcode", &["error", "code"]),
    ("errormessage", &["error", "message"]),
    ("errortype", &["error", "type"]),
    ("exitcode", &["exit", "code"]),
    ("finishreason", &["finish", "reason"]),
    ("inputtokens", &["input", "tokens"]),
    ("itemid", &["item", "id"]),
    ("messageid", &["message", "id"]),
    ("outputtokens", &["output", "tokens"]),
    ("parentid", &["parent", "id"]),
    ("ratelimit", &["rate", "limit"]),
    ("ratelimited", &["rate", "limited"]),
    ("ratelimits", &["rate", "limits"]),
    ("reasoningtokens", &["reasoning", "tokens"]),
    ("requestid", &["request", "id"]),
    ("responseid", &["response", "id"]),
    ("runid", &["run", "id"]),
    ("sessionid", &["session", "id"]),
    ("stopreason", &["stop", "reason"]),
    ("tenantid", &["tenant", "id"]),
    ("threadid", &["thread", "id"]),
    ("toolcall", &["tool", "call"]),
    ("toolcalls", &["tool", "calls"]),
    ("toolname", &["tool", "name"]),
    ("totalcost", &["total", "cost"]),
    ("totaltokens", &["total", "tokens"]),
    ("turnid", &["turn", "id"]),
    ("userid", &["user", "id"]),
];

/// Splits a name at separators, case changes and digits, in lower case, and
/// expands the known compounds.
fn tokens(text: &str) -> Vec<String> {
    let characters = text.chars().collect::<Vec<_>>();
    let mut tokens = vec![String::new()];
    for (index, character) in characters.iter().enumerate() {
        let previous = index.checked_sub(1).map(|index| characters[index]);
        let starts_token = !character.is_alphanumeric()
            || previous
                .is_some_and(|previous| previous.is_ascii_digit() != character.is_ascii_digit())
            || (character.is_uppercase()
                && previous.is_some_and(|previous| {
                    !previous.is_uppercase()
                        || characters
                            .get(index + 1)
                            .is_some_and(|next| next.is_lowercase())
                }));
        if starts_token && tokens.last().is_some_and(|token| !token.is_empty()) {
            tokens.push(String::new());
        }
        if character.is_alphanumeric()
            && let Some(token) = tokens.last_mut()
        {
            token.extend(character.to_lowercase());
        }
    }
    tokens
        .into_iter()
        .filter(|token| !token.is_empty())
        .flat_map(|token| {
            COMPOUNDS
                .iter()
                .find(|(compound, _)| *compound == token)
                .map_or_else(
                    || vec![token.clone()],
                    |(_, parts)| parts.iter().map(|part| (*part).to_owned()).collect(),
                )
        })
        .collect()
}

fn has_token(tokens: &[String], list: &[&str]) -> bool {
    tokens.iter().any(|token| list.contains(&token.as_str()))
}

/// Whether a name has a token for something that must not be dropped unseen.
fn names_effect(tokens: &[String]) -> bool {
    [
        EFFECT_TOKENS,
        PERMISSION_TOKENS,
        MODEL_IO_TOKENS,
        DESTINATION_TOKENS,
        ACCOUNTING_TOKENS,
        OUTCOME_TOKENS,
    ]
    .iter()
    .any(|list| has_token(tokens, list))
}

/// Whether a discriminator value names an effect or an outcome. Model input
/// and output words are allowed here, so `mimeType: "text/plain"` is a label.
fn value_names_effect(text: &str) -> bool {
    let tokens = tokens(text);
    [
        EFFECT_TOKENS,
        PERMISSION_TOKENS,
        DESTINATION_TOKENS,
        ACCOUNTING_TOKENS,
        OUTCOME_TOKENS,
    ]
    .iter()
    .any(|list| has_token(&tokens, list))
}

/// Returns the last token after stripping trailing version words and digit
/// tokens, so `threadV2` resolves to `thread` and `statusV2` to `status`.
fn unversioned_last(tokens: &[String]) -> Option<&str> {
    tokens
        .iter()
        .rev()
        .find(|token| {
            !VERSION_TOKENS.contains(&token.as_str())
                && !token.bytes().all(|byte| byte.is_ascii_digit())
        })
        .map(String::as_str)
}

/// Whether a field such as `threadId`, `sessionId2` or `parentConversation`
/// says what its message belongs to. Every reference token counts, because
/// the adapter cannot tell what an unknown reference refers to. A display
/// field such as `threadName` does not.
fn names_binding(tokens: &[String]) -> bool {
    if has_token(tokens, REFERENCE_TOKENS) {
        return true;
    }
    unversioned_last(tokens).is_some_and(|token| BINDING_TOKENS.contains(&token))
}

fn informational_field_name(name: &str) -> bool {
    let tokens = tokens(name);
    !names_effect(&tokens) && !names_binding(&tokens)
}

/// Whether an unknown message with this name may be dropped.
fn informational_message_name(name: &str) -> bool {
    let tokens = tokens(name);
    valid_name(name) && !names_effect(&tokens) && !has_token(&tokens, LIFECYCLE_TOKENS)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAXIMUM_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/'))
        && name.bytes().any(|byte| byte.is_ascii_alphabetic())
}

/// Whether `name` is one of `known` spelled with another case or other
/// separators, such as `TextDelta` or `text-delta` for `text_delta`. Such a
/// name is a malformed known message, never an unknown one.
#[cfg_attr(
    not(feature = "local-harness"),
    allow(
        dead_code,
        reason = "only the JSON Lines adapter has a list of known types"
    )
)]
pub(crate) fn names_known(name: &str, known: &[&str]) -> bool {
    let name = tokens(name).concat();
    known.iter().any(|known| tokens(known).concat() == name)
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
        // (including versioned forms such as `statusV2`) is a code that says
        // what the field means.
        Value::String(text) => {
            !unversioned_last(&tokens(name))
                .is_some_and(|token| DISCRIMINATOR_TOKENS.contains(&token))
                || !value_names_effect(text)
        }
        Value::Array(values) => values
            .iter()
            .all(|value| informational_value(name, value, depth + 1)),
        Value::Object(fields) => fields.iter().all(|(name, value)| {
            value.is_null()
                || (valid_name(name)
                    && informational_field_name(name)
                    && informational_value(name, value, depth + 1))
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
/// keeps nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DroppedFields;

impl<'de> Deserialize<'de> for DroppedFields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;

        impl<'de> Visitor<'de> for Fields {
            type Value = DroppedFields;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("informational protocol fields")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Self::Value, A::Error> {
                while let Some((name, value)) = fields.next_entry::<String, Value>()? {
                    if !informational_field(&name, &value) {
                        // Deliberately without the peer-provided name.
                        return Err(A::Error::custom("protocol field refused"));
                    }
                }
                Ok(DroppedFields)
            }
        }

        deserializer.deserialize_map(Fields)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn fields(value: Value) -> Map<String, Value> {
        value.as_object().expect("test object").clone()
    }

    fn notification(name: &str, payload: Value) -> bool {
        let bytes = serde_json::to_vec(&payload).expect("payload").len();
        tolerates_unknown_notification(name, &fields(payload), &["threadId"], bytes)
    }

    #[test]
    fn names_split_into_tokens() {
        assert_eq!(tokens("startedAtMs"), ["started", "at", "ms"]);
        assert_eq!(tokens("MCPServerName"), ["mcp", "server", "name"]);
        assert_eq!(
            tokens("_x.ai/queue-changed"),
            ["x", "ai", "queue", "changed"]
        );
        assert_eq!(tokens("threadIdV2"), ["thread", "id", "v", "2"]);
        assert_eq!(tokens("sessionId2"), ["session", "id", "2"]);
        assert_eq!(tokens("INPUTTOKENS"), ["input", "tokens"]);
        assert_eq!(tokens("ratelimited"), ["rate", "limited"]);
        assert_eq!(tokens("RATELIMITED"), ["rate", "limited"]);
        assert_eq!(tokens("forKind"), ["for", "kind"]);
        assert!(tokens("--").is_empty());
    }

    /// Fields and values of the kind that supported Codex, Grok and JSON
    /// Lines harness versions add as display metadata, and names that share
    /// letters with a listed word. Every one is dropped.
    #[test]
    fn benign_corpus_is_dropped() {
        for value in [
            // Timestamps, durations and versions.
            json!({"createdAt": 1, "createdAtMs": 1, "created_at": "2026-01-01T00:00:00Z"}),
            json!({"updatedAt": 1, "startedAtMs": 1, "completedAtMs": 2, "durationMs": 3}),
            json!({"elapsedMs": 1, "timestamp": 1, "cliVersion": "1.2.3", "version": "2"}),
            json!({"emittedBy": {"release": "1.2.3", "labels": ["a", "b"]}}),
            // Display metadata.
            json!({"description": "x", "title": "x", "subtitle": "x", "banner": "x"}),
            json!({"displayLabel": "Thinking", "label": "Planning", "icon": "spark"}),
            json!({"displayTitle": "Run the tool with approval"}),
            json!({"tips": ["edit the file"], "locale": "en", "color": "blue"}),
            json!({"servedBy": "codex-host-1", "origin": "automatic", "source": "cli"}),
            json!({"mimeType": "text/plain", "phaseKind": "warmup"}),
            json!({"progress": 0.5, "percent": 50, "sequence": 3}),
            // Context, profile and author metadata.
            json!({"contextWindow": 1, "contextPercent": 50, "contextSize": 1}),
            json!({"profileName": "x", "displayProfile": "x", "preset": "x"}),
            json!({"authorName": "x", "editorName": "x", "editable": true}),
            json!({"forKind": "x", "explanation": "x", "different": true}),
            json!({"returned": true, "balanced": true, "locally": true}),
            json!({"intermediate": true, "immediate": true, "processing": true}),
            // Names of the session itself, not references to it.
            json!({"threadName": "Summary", "sessionTitle": "Plan", "threadId": null}),
            // Discriminators with informational values.
            json!({"status": "active", "state": "idle", "kind": "info", "level": "info"}),
            json!({"severity": "warning", "phase": "warmup", "stage": "indexing"}),
            json!({"finishReason": "length", "status": "thinking", "statusV2": "active"}),
            json!({"statusV2": "thinking", "displayTitleV2": "Run the tool with approval"}),
            // Grok `_meta` with namespaced names.
            json!({"_meta": {"x.ai/version": "1.2", "x.ai/build": 7}}),
            // Absent optional values.
            json!({"approvalId": null, "error": null}),
        ] {
            assert!(
                tolerates_unknown_fields(&fields(value.clone()), &[]),
                "{value}"
            );
        }
        for name in ["Summary", "Profile", "Context", "Plan", "Auth", "fix-error"] {
            assert!(
                notification(
                    "thread/name/updated",
                    json!({"threadId": "t", "threadName": name})
                ),
                "{name}"
            );
        }
        assert!(notification(
            "thread/name/updated",
            json!({"threadId": "t", "name": "Run a tool"})
        ));
        assert!(notification(
            "_x.ai/tips/update",
            json!({"tips": ["edit the file"]})
        ));
        assert!(tolerates_unknown_fields(
            &fields(json!({"tool": "x"})),
            &["tool"]
        ));
    }

    /// Fields that could carry an effect, model output, an outcome,
    /// accounting or a reference. Every one is refused.
    #[test]
    fn risky_corpus_is_refused() {
        for value in [
            // Tools, effects and settings.
            json!({"toolCall": {}}),
            json!({"toolcall": false}),
            json!({"commandLine": "x"}),
            json!({"changedFiles": []}),
            json!({"searchEnabled": true}),
            json!({"reroutedModel": "x"}),
            json!({"detail": {"nested": {"mcpServer": 1}}}),
            json!({"detail": {"nested": {"Tool": 1}}}),
            json!({"detail": [{"kind": "toolCall"}]}),
            // Permissions and approvals.
            json!({"approvalRequired": true}),
            json!({"autoApproved": true}),
            json!({"permissionProfile": "x"}),
            json!({"accessToken": "x"}),
            json!({"decision": "approved"}),
            json!({"allow": true}),
            json!({"allowAll": true}),
            json!({"deny": true}),
            json!({"bypass": true}),
            json!({"yolo": true}),
            json!({"trusted": true}),
            json!({"elevated": true}),
            json!({"detail": [{"status": "waitingOnApproval"}]}),
            json!({"activeFlags": ["waitingOnApproval"]}),
            // Model input and output.
            json!({"rawOutput": "x"}),
            json!({"content": []}),
            json!({"message": "the model's answer"}),
            json!({"text": "x"}),
            json!({"delta": "x"}),
            json!({"summary": "x"}),
            json!({"transcript": "x"}),
            json!({"completion": "x"}),
            json!({"chunk": "x"}),
            json!({"image": "x"}),
            json!({"attachments": [{"name": "a"}]}),
            json!({"commentary": "Let me explain this step"}),
            json!({"body": "Here is the full model answer"}),
            json!({"markdown": "x"}),
            json!({"stdout": "x"}),
            json!({"stderr": "x"}),
            json!({"candidates": []}),
            json!({"choices": []}),
            // Destinations.
            json!({"additionalUrls": []}),
            // Outcomes, also as discriminator values.
            json!({"outcome": "failed"}),
            json!({"lastError": "x"}),
            json!({"Error": "x"}),
            json!({"errormessage": "x"}),
            json!({"ERROR_MESSAGE": "x"}),
            json!({"exitCode": 1}),
            json!({"phase": "aborted"}),
            json!({"severity": "error"}),
            json!({"status": "failed"}),
            json!({"stopReason": "timeout"}),
            json!({"finishReason": "safety"}),
            json!({"stopReason": "end_turn"}),
            json!({"status": "killed"}),
            json!({"status": "terminated"}),
            json!({"status": "expired"}),
            json!({"status": "exhausted"}),
            json!({"status": "crashed"}),
            json!({"status": "throttled"}),
            json!({"status": "forbidden"}),
            json!({"status": "filtered"}),
            json!({"status": "redacted"}),
            json!({"status": "timed_out"}),
            json!({"finishReason": "content_filter"}),
            json!({"filters": ["a"]}),
            json!({"category": "filters"}),
            json!({"status": "rate_limited"}),
            json!({"status": "ratelimited"}),
            json!({"ratelimited": true}),
            json!({"severity": "fatal"}),
            json!({"statusV2": "failed"}),
            json!({"status2": "aborted"}),
            json!({"finishReasonV2": "content_filter"}),
            json!({"severity_legacy": "fatal"}),
            // Accounting.
            json!({"priceUsd": 50}),
            json!({"price": 3}),
            json!({"costs": 3}),
            json!({"credit": 3}),
            json!({"charged": 3}),
            json!({"spend": 3}),
            json!({"balance": 3}),
            json!({"budgetRemaining": 0}),
            json!({"budgetUsd": "12.50"}),
            json!({"amountUsd": "3.50"}),
            json!({"overage": true}),
            json!({"cents": 3}),
            json!({"dollars": 3}),
            json!({"metered": true}),
            json!({"inputtokens": 5}),
            json!({"INPUTTOKENS": 5}),
            json!({"cachedSearchTokens": 900}),
            json!({"cacheWriteLongInputTokens": 3}),
            json!({"ratelimit": 1}),
            json!({"totalcost": 1}),
            // References and bindings.
            json!({"id": 7}),
            json!({"threadId": "other"}),
            json!({"threadid": "other"}),
            json!({"conversationId": "other"}),
            json!({"chatId": "other"}),
            json!({"parentConversation": "other"}),
            json!({"conversations": ["other"]}),
            json!({"sessionKey": "other"}),
            json!({"threadRef": "other"}),
            json!({"widgetUuid": "x"}),
            json!({"threadIdV2": "other"}),
            json!({"sessionId2": "other"}),
            json!({"thread_id_v2": "other"}),
            json!({"sessionIdentifier": "other"}),
            json!({"userid": "other"}),
            json!({"parentThreadIdOld": "other"}),
            json!({"threadGuid": "other"}),
            json!({"sessionUid": "other"}),
            json!({"conversationCursor": "other"}),
            json!({"tenantid": "other"}),
            json!({"runid": "other"}),
            json!({"threadV2": "other"}),
            json!({"detail": {"parent_session_id": "other"}}),
            json!({"detail": {"nested": {"chatRef": "x"}}}),
            // Malformed names and depth.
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
        for (name, payload) in [
            ("item/futureThing", json!({})),
            ("turn/plan/updated", json!({})),
            ("thread/closed", json!({})),
            ("thread/realtime/started", json!({})),
            ("thread/tokenUsage/future", json!({})),
            ("model/rerouted", json!({})),
            ("hook/ran", json!({})),
            ("serverRequest/resolved", json!({})),
            ("approval/future", json!({})),
            ("thread/name/updated\nforged", json!({})),
            ("", json!({})),
            ("message/delta", json!({"threadId": "t", "delta": "answer"})),
            ("assistant/delta", json!({"threadId": "t"})),
            ("message/text", json!({"threadId": "t"})),
            ("assistant/text", json!({"text": "answer"})),
            ("TextDelta", json!({})),
            ("plan/updated", json!({})),
            ("summary/delta", json!({})),
            ("conversation/renamed", json!({"conversationId": "other"})),
            (
                "display/label",
                json!({"conversationId": "other", "label": "x"}),
            ),
            ("account/rateLimits/updated", json!({})),
            ("filters/updated", json!({})),
            ("x/outcome", json!({})),
            ("x/decision", json!({})),
            ("thread/name/updated", json!({"turnId": "turn-1"})),
            ("thread/name/updated", json!({"sessionId": "session-1"})),
            ("thread/name/updated", json!({"name": "x".repeat(8 * 1024)})),
        ] {
            assert!(!notification(name, payload), "{name}");
        }
    }

    #[test]
    fn a_known_name_in_another_spelling_is_known() {
        let known = ["text_delta", "tool_call_started"];
        for name in [
            "TextDelta",
            "textDelta",
            "text-delta",
            "TEXT_DELTA",
            "toolCallStarted",
        ] {
            assert!(names_known(name, &known), "{name}");
        }
        for name in ["text_delta_v2", "display_label", "text"] {
            assert!(!names_known(name, &known), "{name}");
        }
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
        assert!(serde_json::from_value::<DroppedFields>(json!({"createdAt": 1})).is_ok());
    }
}
