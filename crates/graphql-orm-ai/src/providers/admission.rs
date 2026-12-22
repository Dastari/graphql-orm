//! How a local harness adapter says that it did not start a process for a turn.
//!
//! [`ProviderError::RetainedSessionUnused`] keeps a user's stored session, so
//! only the adapter's own admission check may state it. Every other error, one
//! returned by a host-supplied process factory or process included, passes
//! through [`From<ProviderError>`] and loses such a statement there. A `?` is
//! therefore always the closed direction.

use crate::{AiProviderUnusedSessionReason, ProviderError};

/// Refusal of one turn or session creation inside an adapter.
#[derive(Debug)]
pub(crate) enum AdmissionRefusal {
    /// The turn would have resumed a stored session. No process was started
    /// for it, nothing was sent and no file of the session was changed.
    SessionUnused(AiProviderUnusedSessionReason),
    /// Anything else. Never holds [`ProviderError::RetainedSessionUnused`].
    Other(ProviderError),
}

impl AdmissionRefusal {
    /// No process slot is free. Use this only where nothing was started yet.
    pub(crate) const fn at_capacity(resumes_stored_session: bool) -> Self {
        if resumes_stored_session {
            Self::SessionUnused(AiProviderUnusedSessionReason::AtCapacity)
        } else {
            Self::Other(ProviderError::RateLimited)
        }
    }
}

impl From<ProviderError> for AdmissionRefusal {
    fn from(error: ProviderError) -> Self {
        Self::Other(match error {
            ProviderError::RetainedSessionUnused(_) => ProviderError::RateLimited,
            error => error,
        })
    }
}

impl From<AdmissionRefusal> for ProviderError {
    fn from(refusal: AdmissionRefusal) -> Self {
        match refusal {
            AdmissionRefusal::SessionUnused(reason) => Self::RetainedSessionUnused(reason),
            AdmissionRefusal::Other(error) => error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a host-supplied factory or process returns is not evidence.
    #[test]
    fn a_passed_on_error_cannot_state_that_the_session_is_unused() {
        for reason in [
            AiProviderUnusedSessionReason::AtCapacity,
            AiProviderUnusedSessionReason::SessionBusy,
        ] {
            let forged = AdmissionRefusal::from(ProviderError::RetainedSessionUnused(reason));
            assert!(matches!(
                ProviderError::from(forged),
                ProviderError::RateLimited
            ));
            assert!(matches!(
                ProviderError::from(AdmissionRefusal::SessionUnused(reason)),
                ProviderError::RetainedSessionUnused(stated) if stated == reason
            ));
        }
        assert!(matches!(
            ProviderError::from(AdmissionRefusal::at_capacity(false)),
            ProviderError::RateLimited
        ));
    }
}
