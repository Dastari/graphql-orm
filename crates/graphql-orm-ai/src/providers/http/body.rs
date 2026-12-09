//! Request body encoding and entity-reference delivery freshness enforcement
//! for HTTP provider adapters.

use crate::ProviderError;

/// Default entity-reference freshness bound for HTTP provider adapters.
pub(crate) const HTTP_ENTITY_REFERENCE_DELIVERY_AGE: std::time::Duration =
    crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE;

/// Validates an HTTP provider's custom entity-reference freshness bound.
pub(crate) fn validate_entity_reference_delivery_age(
    maximum_age: std::time::Duration,
) -> Result<std::time::Duration, ProviderError> {
    if maximum_age.is_zero() || maximum_age > crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE {
        return Err(ProviderError::InvalidConfiguration(
            "invalid entity-reference delivery age".to_owned(),
        ));
    }
    Ok(maximum_age)
}

/// An encoded HTTP provider request body bound to the dispatch's entity-reference
/// freshness deadline.
///
/// Matches the local-process adapters' pre-write freshness rule: resolved
/// entity-reference data is serialized only when its [`write_deadline`] has not
/// elapsed, and is re-checked immediately before HTTP transport dispatch (after
/// async secret resolution and endpoint rechecks). Once the deadline passes,
/// every entity reference degrades to the unavailable marker.
///
/// [`write_deadline`]: crate::ModelDispatchReferences::write_deadline
pub(crate) struct PreparedHttpBody {
    body: serde_json::Value,
    resolved_deadline: Option<std::time::Instant>,
}

impl PreparedHttpBody {
    /// Encodes `request` using resolved entity references only while `maximum_age`
    /// has not elapsed.
    pub(crate) fn encode<F>(
        request: &crate::ModelRequest,
        references: crate::ModelDispatchReferences,
        maximum_age: std::time::Duration,
        mut build_body: F,
    ) -> Result<Self, ProviderError>
    where
        F: FnMut(&crate::ModelDispatchReferences) -> Result<serde_json::Value, ProviderError>,
    {
        match references.write_deadline(maximum_age) {
            Some(deadline) if std::time::Instant::now() < deadline => {
                let body = build_body(&references)?;
                drop(references);
                Ok(Self {
                    body,
                    resolved_deadline: Some(deadline),
                })
            }
            Some(_) => {
                drop(references);
                let (_, withheld) =
                    crate::ModelDispatchRequest::withholding(request.clone()).into_parts();
                let body = build_body(&withheld)?;
                Ok(Self {
                    body,
                    resolved_deadline: None,
                })
            }
            None => {
                let body = build_body(&references)?;
                Ok(Self {
                    body,
                    resolved_deadline: None,
                })
            }
        }
    }

    /// Re-checks the freshness deadline immediately before HTTP dispatch and
    /// replaces the body with the all-marker form if the deadline has passed.
    pub(crate) fn finalize_before_send<F>(
        self,
        request: &crate::ModelRequest,
        mut build_body: F,
    ) -> Result<serde_json::Value, ProviderError>
    where
        F: FnMut(&crate::ModelDispatchReferences) -> Result<serde_json::Value, ProviderError>,
    {
        if let Some(deadline) = self.resolved_deadline {
            #[cfg(test)]
            {
                let delay = crate::entity_references::DELAY_BEFORE_RESOLVED_WRITE.get();
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
            if std::time::Instant::now() >= deadline {
                drop(self.body);
                let (_, withheld) =
                    crate::ModelDispatchRequest::withholding(request.clone()).into_parts();
                return build_body(&withheld);
            }
        }
        Ok(self.body)
    }
}
