//! Host entity-reference resolver trait and redacted resolved-data wrapper.

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use serde_json::Value;

use crate::{AiError, AiScope};

use super::input::AiEntityReferenceInput;

/// Data a host resolved for one reference.
///
/// Constructing this value asserts that the host evaluated its current read
/// policy (row policies, field policies and scopes) for the supplied principal
/// and that `data` is what that principal may read now. The value is used once
/// and never stored. It does not authorize provider egress; a resolved
/// reference is one more data source that needs an egress manifest.
///
/// The type is deliberately neither `Clone` nor `Serialize`, and its `Debug`
/// output never contains the data.
pub struct AiResolvedEntityReference {
    data: Value,
}

impl std::fmt::Debug for AiResolvedEntityReference {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiResolvedEntityReference")
            .field("data", &"<redacted>")
            .finish()
    }
}

impl AiResolvedEntityReference {
    /// Wraps host-resolved JSON data.
    pub const fn new(data: Value) -> Self {
        Self { data }
    }

    /// Returns the resolved data.
    pub const fn data(&self) -> &Value {
        &self.data
    }

    /// Consumes the wrapper and returns its resolved data for sibling submodules.
    pub(in crate::entity_references) fn into_data(self) -> Value {
        self.data
    }
}

/// Host hook that resolves one reference for the current principal.
///
/// The hook is called when a message is submitted and again at every later
/// use of a stored reference (each transcript read and each provider
/// dispatch, including retries and continuations), each time with the
/// principal acting then. It
/// must evaluate current authority on every call and must not cache a past
/// answer for a principal.
#[async_trait]
pub trait AiEntityReferenceResolver: Send + Sync {
    /// Resolves `reference` under the host's read policy for `principal`.
    ///
    /// Return `Ok(None)` both when the entity does not exist and when the
    /// principal may not read it. The service also treats an error as "no
    /// data", so neither outcome can be told apart by the sender.
    ///
    /// # Errors
    ///
    /// Any error is recorded as
    /// [`AiEntityReferenceNoticeCode::Unavailable`](super::AiEntityReferenceNoticeCode::Unavailable);
    /// it never fails the message and is never shown to the sender.
    async fn resolve(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        reference: &AiEntityReferenceInput,
    ) -> Result<Option<AiResolvedEntityReference>, AiError>;
}
