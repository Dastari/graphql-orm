use super::helpers::{application_tool_failure_code, extract_safe_failure};
use crate::{AiApplicationToolFailureCode, AiApplicationToolFailureEnvelope, AiError};

#[test]
fn safe_failure_preview_accepts_only_the_exact_content_free_envelope() {
    let code = AiApplicationToolFailureCode::AuthorizationDenied;
    let envelope = AiApplicationToolFailureEnvelope::new(code).to_json();
    assert_eq!(application_tool_failure_code(code.as_str()), Some(code));
    assert_eq!(
        extract_safe_failure(&envelope, code).expect("exact safe envelope should validate"),
        envelope
    );

    let mut mismatched =
        AiApplicationToolFailureEnvelope::new(AiApplicationToolFailureCode::ToolUnavailable)
            .to_json();
    assert!(matches!(
        extract_safe_failure(&mismatched, code),
        Err(AiError::PersistenceFailed)
    ));
    mismatched["code"] = serde_json::Value::String(code.as_str().to_owned());
    mismatched["detail"] = serde_json::Value::String("must not cross".to_owned());
    assert!(matches!(
        extract_safe_failure(&mismatched, code),
        Err(AiError::PersistenceFailed)
    ));
}
