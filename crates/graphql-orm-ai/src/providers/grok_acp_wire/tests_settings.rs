//! Reports of the session's settings during a prompt. Only an exact repeat of
//! the registered settings continues the turn.
//!
//! No recording of these messages exists. The accepted shapes follow the
//! audited Grok source: `notify_model_changed`, `notify_config_options` and
//! `build_acp_config_options`.

use std::sync::Arc;

use futures::StreamExt;
use serde_json::{Value, json};

use super::tests_support::{NoTools, fixture, new_session_reads, response, usage};
use crate::providers::grok_acp_provider::AiGrokAcpRunProcess;
use crate::{AiProviderFailureCategory as Failure, ProviderError, ProviderEvent};

fn frame(method: &str, update: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": { "sessionId": "session-1", "update": update },
    })
}

fn model_changed() -> Value {
    frame(
        "_x.ai/session_notification",
        json!({
            "sessionUpdate": "model_changed",
            "model_id": "grok-4.7",
            "reasoning_effort": "low",
        }),
    )
}

fn config_options() -> Value {
    frame(
        "session/update",
        json!({
            "sessionUpdate": "config_option_update",
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "grok-4.7",
                    "options": [
                        { "value": "grok-4.7", "name": "Grok 4.7" },
                        { "value": "grok-other", "name": "Grok Other" },
                    ],
                },
                {
                    "id": "reasoning_effort",
                    "name": "Reasoning Effort",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": "low",
                    "options": [
                        { "value": "low", "name": "Low", "description": "Faster" },
                        { "value": "high", "name": "High" },
                    ],
                },
            ],
        }),
    )
}

fn mode(id: &str) -> Value {
    frame(
        "session/update",
        json!({ "sessionUpdate": "current_mode_update", "currentModeId": id }),
    )
}

/// Runs one prompt in which `report` arrives before a complete ending.
async fn turn(report: Value) -> Result<(), ProviderError> {
    let mut reads = new_session_reads();
    reads.push(report);
    reads.push(response(
        9,
        json!({ "stopReason": "end_turn", "_meta": { "usage": usage() } }),
    ));
    let (process, _wire) = fixture(reads);
    process.create_empty_session().await.unwrap();
    let mut stream = process
        .prompt(vec!["synthetic".into()], Arc::new(NoTools))
        .await
        .unwrap();
    let mut completed = false;
    while let Some(event) = stream.next().await {
        completed |= matches!(event?, ProviderEvent::ResponseCompleted { .. });
    }
    assert!(completed);
    Ok(())
}

#[track_caller]
fn refused(result: Result<(), ProviderError>, expected: Failure, label: &str) {
    let error = result.expect_err(label);
    assert_eq!(error.safe_category(), expected, "{label}");
}

/// `report` with `change` applied to it.
fn changed(report: &Value, change: impl FnOnce(&mut Value)) -> Value {
    let mut report = report.clone();
    change(&mut report);
    report
}

#[tokio::test]
async fn exact_repeats_of_the_registered_settings_continue_the_turn() {
    turn(model_changed()).await.expect("model and effort");
    turn(config_options()).await.expect("model and effort");
    // Grok builds the same list in either order.
    let swapped = changed(&config_options(), |report| {
        report["params"]["update"]["configOptions"]
            .as_array_mut()
            .unwrap()
            .swap(0, 1);
    });
    turn(swapped).await.expect("order carries no meaning");
}

#[tokio::test]
async fn changed_models_and_efforts_are_refused() {
    for value in [json!("other"), json!(null), json!(1), json!(["grok-4.7"])] {
        for field in ["model_id", "reasoning_effort"] {
            let report = changed(&model_changed(), |report| {
                report["params"]["update"][field] = value.clone();
            });
            let label = format!("{field} {value}");
            refused(turn(report).await, Failure::ProtocolModelMismatch, &label);
        }
        for option in [0, 1] {
            let report = changed(&config_options(), |report| {
                report["params"]["update"]["configOptions"][option]["currentValue"] = value.clone();
            });
            let label = format!("option {option} {value}");
            refused(turn(report).await, Failure::ProtocolModelMismatch, &label);
        }
    }
    for field in ["model_id", "reasoning_effort"] {
        let report = changed(&model_changed(), |report| {
            let update = report["params"]["update"].as_object_mut().unwrap();
            update.remove(field);
        });
        refused(turn(report).await, Failure::ProtocolModelMismatch, field);
    }
    let duplicate = changed(&config_options(), |report| {
        let options = report["params"]["update"]["configOptions"]
            .as_array_mut()
            .unwrap();
        options.push(options[0].clone());
    });
    refused(
        turn(duplicate).await,
        Failure::ProtocolModelMismatch,
        "duplicate",
    );
}

#[tokio::test]
async fn settings_beyond_the_registered_ones_are_refused() {
    for report in [model_changed(), config_options()] {
        for (key, value) in [
            ("isolation", json!("none")),
            ("isolationMode", json!("full_access")),
            ("permissionMode", json!("unrestricted")),
            ("yoloMode", json!(true)),
            ("currentValue", json!("other")),
            ("zzUnknown", json!(null)),
            ("_meta", json!({})),
        ] {
            for path in ["/params/update", "/params", ""] {
                let report = changed(&report, |report| {
                    report.pointer_mut(path).unwrap()[key] = value.clone();
                });
                let label = format!("{path} {key}");
                refused(turn(report).await, Failure::ProtocolViolation, &label);
            }
        }
        let version = changed(&report, |report| report["jsonrpc"] = json!(2.0));
        refused(turn(version).await, Failure::ProtocolViolation, "version");
        let request = changed(&report, |report| report["id"] = json!(1));
        refused(turn(request).await, Failure::ProtocolViolation, "request");
    }
}

#[tokio::test]
async fn unexpected_configuration_options_are_refused() {
    type Change = fn(&mut Value);
    let changes: [(&str, Change); 10] = [
        ("extra option", |options| {
            options.as_array_mut().unwrap().push(
                json!({ "id": "permission_mode", "name": "Mode", "category": "mode",
                    "type": "select", "currentValue": "unrestricted", "options": [] }),
            );
        }),
        ("second model option", |options| {
            let mut second = options[0].clone();
            second["currentValue"] = json!("other");
            options.as_array_mut().unwrap().push(second);
        }),
        ("extra option field", |options| {
            options[0]["isolation"] = json!("none");
        }),
        ("missing option field", |options| {
            options[0].as_object_mut().unwrap().remove("type");
        }),
        ("boolean option", |options| {
            options[1]["type"] = json!("boolean");
        }),
        ("other category", |options| {
            options[1]["category"] = json!("mode");
        }),
        ("name type", |options| options[0]["name"] = json!({})),
        ("choices type", |options| options[0]["options"] = json!({})),
        ("extra choice field", |options| {
            options[0]["options"][0]["isolation"] = json!("none");
        }),
        ("choice value type", |options| {
            options[0]["options"][0]["value"] = json!(1);
        }),
    ];
    for (label, change) in changes {
        let report = changed(&config_options(), |report| {
            change(&mut report["params"]["update"]["configOptions"]);
        });
        refused(turn(report).await, Failure::ProtocolViolation, label);
    }
}

/// Grok reports a mode only when it enters or leaves plan mode, so even a
/// report of the default mode means that the session had left it.
#[tokio::test]
async fn mode_changes_are_refused() {
    for id in ["plan", "ask", "default", "unrestricted"] {
        refused(turn(mode(id)).await, Failure::ProtocolViolation, id);
    }
}

#[tokio::test]
async fn reports_for_another_session_are_refused() {
    for report in [model_changed(), config_options(), mode("default")] {
        for session in [json!("session-2"), json!(null), json!(1)] {
            let report = changed(&report, |report| {
                report["params"]["sessionId"] = session.clone();
            });
            refused(
                turn(report).await,
                Failure::ProtocolSessionMismatch,
                &session.to_string(),
            );
        }
    }
}
