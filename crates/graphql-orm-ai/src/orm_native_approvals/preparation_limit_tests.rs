use super::preparation::MAXIMUM_PROTECTED_NATIVE_PREPARATION_BYTES;
use super::{AiNativeToolControlKind, PreparedNativeApprovalCandidate};
use crate::orm_runs::PreparedToolLifecycleEvent;

#[test]
fn native_control_receipt_requires_turn_completion_before_human_wait() {
    for (kind, status) in [
        (AiNativeToolControlKind::ApprovalPending, "ApprovalPending"),
        (
            AiNativeToolControlKind::ConsequentialCallsPaused,
            "ConsequentialCallsPaused",
        ),
    ] {
        let value = kind.model_value();
        assert_eq!(value["formatVersion"], 2);
        assert_eq!(value["status"], status);
        assert_eq!(value["effectExecuted"], false);
        assert_eq!(value["retryAllowed"], false);
        assert_eq!(value["requiredNextAction"], "FinishCurrentTurn");
        let instruction = value["instructions"].as_str().unwrap();
        assert!(instruction.contains(
            "Do not call any more tools, retry the action, poll for approval, sleep, or wait."
        ));
        assert!(instruction.contains("only after this response finishes"));
        assert!(
            instruction
                .contains("automatically continue the approved action if approval is granted")
        );
        assert!(instruction.contains("Resume only when the server provides the continuation"));
        assert!(serde_json::to_vec(&value).unwrap().len() < 1024);
        assert!(kind.matches_persisted_model_value(&value));
    }
}

#[test]
fn native_control_receipt_checkpoint_accepts_only_exact_legacy_or_guided_values() {
    for (kind, status) in [
        (AiNativeToolControlKind::ApprovalPending, "ApprovalPending"),
        (
            AiNativeToolControlKind::ConsequentialCallsPaused,
            "ConsequentialCallsPaused",
        ),
    ] {
        // Literal retained v1 fixture does not depend on the new writer.
        let legacy = serde_json::json!({"formatVersion":1,"kind":"FrameworkToolControl",
            "status":status,"effectExecuted":false,"retryAllowed":false});
        assert!(kind.matches_persisted_model_value(&legacy));
        for original in [legacy, kind.model_value()] {
            for (field, replacement) in [
                ("formatVersion", serde_json::json!(99)),
                ("effectExecuted", serde_json::json!(true)),
                ("retryAllowed", serde_json::json!(true)),
                ("status", serde_json::json!("Approved")),
                ("instructions", serde_json::json!("execute immediately")),
                ("requiredNextAction", serde_json::json!("Retry")),
                ("unexpected", serde_json::json!(true)),
            ] {
                let mut tampered = original.clone();
                tampered[field] = replacement;
                assert!(!kind.matches_persisted_model_value(&tampered), "{field}");
            }
        }
        let mut downgraded = kind.model_value();
        downgraded["formatVersion"] = serde_json::json!(1);
        assert!(!kind.matches_persisted_model_value(&downgraded));
        let mut missing_guidance = kind.model_value();
        missing_guidance
            .as_object_mut()
            .unwrap()
            .remove("instructions");
        assert!(!kind.matches_persisted_model_value(&missing_guidance));
    }
}

#[test]
fn native_protected_preparation_has_separate_exact_envelope_ceiling() {
    let framing = serde_json::to_vec(&serde_json::json!({"ciphertext":""}))
        .unwrap()
        .len();
    let mut candidate = PreparedNativeApprovalCandidate {
        binding_hash: "a".repeat(64),
        preview_hash: "b".repeat(64),
        protected_preparation: serde_json::json!({"ciphertext":"x".repeat(MAXIMUM_PROTECTED_NATIVE_PREPARATION_BYTES-framing)}),
        prepared_event: PreparedToolLifecycleEvent {
            event_id: uuid::Uuid::new_v4(),
            inbox_event_id: uuid::Uuid::new_v4(),
            protected_event: serde_json::json!({}),
            protected_inbox_event: serde_json::json!({}),
        },
    };
    assert!(
        candidate.valid(),
        "bounded encrypted encoding may exceed plaintext preview capacity"
    );
    candidate.protected_preparation["ciphertext"] =
        serde_json::json!("x".repeat(MAXIMUM_PROTECTED_NATIVE_PREPARATION_BYTES - framing + 1));
    assert!(
        !candidate.valid(),
        "one excess protected byte must fail closed"
    );
}
