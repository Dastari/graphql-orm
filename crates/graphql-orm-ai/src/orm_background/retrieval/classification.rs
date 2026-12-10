//! Timeout budgeting and redacted failure classification for OpenAI background retrieval.

use time::{Duration, OffsetDateTime};

use crate::{AiError, ProviderError};

use super::super::types::{
    AiOpenAiBackgroundReconciliationClaim, AiOpenAiBackgroundRetrievalAttempt,
    AiOpenAiBackgroundRetrievalFailure, BackgroundRetrievalFailureDisposition,
};

pub(super) fn retrieval_timeout(
    now: OffsetDateTime,
    claim_expiry: OffsetDateTime,
    configured_maximum: Duration,
) -> Result<std::time::Duration, AiError> {
    let remaining = claim_expiry - now;
    let safety_margin = Duration::milliseconds(1);
    if remaining <= safety_margin {
        return Err(AiError::Conflict);
    }
    let timeout = std::cmp::min(configured_maximum, remaining - safety_margin);
    if timeout <= Duration::ZERO {
        return Err(AiError::Conflict);
    }
    Ok(timeout.unsigned_abs())
}

pub(super) fn classify_background_retrieval_error(
    claim: AiOpenAiBackgroundReconciliationClaim,
    error: &ProviderError,
) -> AiOpenAiBackgroundRetrievalAttempt {
    match error {
        ProviderError::RateLimited => {
            AiOpenAiBackgroundRetrievalAttempt::Retryable(background_retrieval_failure(
                claim,
                BackgroundRetrievalFailureDisposition::Retryable,
                "provider_response_retrieval_rate_limited",
            ))
        }
        ProviderError::Unavailable => {
            AiOpenAiBackgroundRetrievalAttempt::Retryable(background_retrieval_failure(
                claim,
                BackgroundRetrievalFailureDisposition::Retryable,
                "provider_response_retrieval_unavailable",
            ))
        }
        ProviderError::CredentialUnavailable => {
            AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(background_retrieval_failure(
                claim,
                BackgroundRetrievalFailureDisposition::RecoveryRequired,
                "provider_response_credential_unavailable",
            ))
        }
        #[cfg(feature = "provider-codex-app-server")]
        ProviderError::CodexVersionRefused(_) => {
            AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(background_retrieval_failure(
                claim,
                BackgroundRetrievalFailureDisposition::RecoveryRequired,
                "provider_response_retrieval_rejected",
            ))
        }
        ProviderError::InvalidConfiguration(_)
        | ProviderError::InvalidEndpointPath(_)
        | ProviderError::InvalidRequest
        | ProviderError::EgressDenied
        | ProviderError::BudgetDenied
        | ProviderError::Unsupported
        | ProviderError::Rejected
        | ProviderError::ToolSourceUnavailable
        | ProviderError::StatelessNativeItemRejected
        | ProviderError::NewlyBoundTurnRejected(_)
        | ProviderError::RetainedTurnRejected(_)
        | ProviderError::Cancelled
        | ProviderError::Classified(_) => {
            AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(background_retrieval_failure(
                claim,
                BackgroundRetrievalFailureDisposition::RecoveryRequired,
                "provider_response_retrieval_rejected",
            ))
        }
    }
}

pub(super) fn background_retrieval_failure(
    claim: AiOpenAiBackgroundReconciliationClaim,
    disposition: BackgroundRetrievalFailureDisposition,
    safe_error_code: &'static str,
) -> AiOpenAiBackgroundRetrievalFailure {
    AiOpenAiBackgroundRetrievalFailure {
        claim,
        disposition,
        safe_error_code,
    }
}
