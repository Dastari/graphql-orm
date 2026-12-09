use time::OffsetDateTime;
use uuid::Uuid;

use super::*;
use crate::{AiBudgetReservationId, AiRunId, ModelReasoningEffort, ProviderError, ProviderKind};

#[test]
fn budget_authorization_is_fenced_to_exact_reasoning_effort() {
    let run_id = AiRunId::new();
    let attempt_id = Uuid::new_v4();
    let now = OffsetDateTime::now_utc();
    let reservation = AiBudgetReservation::new_reserved_with_reasoning_effort(
        AiBudgetReservationId::new(),
        run_id,
        attempt_id,
        7,
        ProviderKind::OpenAi,
        "reviewed-model",
        ModelReasoningEffort::High,
        "pricing-v1",
        AiBudgetAmounts {
            output_tokens: 128,
            runs: 1,
            ..AiBudgetAmounts::default()
        },
        now + time::Duration::minutes(1),
    )
    .expect("effort-bound reservation should validate");
    reservation
        .authorize_provider_call_with_reasoning_effort(
            run_id,
            attempt_id,
            7,
            &ProviderKind::OpenAi,
            "reviewed-model",
            ModelReasoningEffort::High,
            128,
            0,
            now,
        )
        .expect("exact effort should authorize");
    for effort in [
        ModelReasoningEffort::Unspecified,
        ModelReasoningEffort::None,
        ModelReasoningEffort::Medium,
        ModelReasoningEffort::Max,
    ] {
        assert!(matches!(
            reservation.authorize_provider_call_with_reasoning_effort(
                run_id,
                attempt_id,
                7,
                &ProviderKind::OpenAi,
                "reviewed-model",
                effort,
                128,
                0,
                now,
            ),
            Err(ProviderError::BudgetDenied)
        ));
    }
    assert!(matches!(
        reservation.authorize_provider_call(
            run_id,
            attempt_id,
            7,
            &ProviderKind::OpenAi,
            "reviewed-model",
            128,
            0,
            now,
        ),
        Err(ProviderError::BudgetDenied)
    ));
}
