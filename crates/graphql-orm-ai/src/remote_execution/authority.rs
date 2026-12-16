use std::fmt;

use agql_auth::ResolvedPrincipal;
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};

use super::delegation::AiRemoteGraphqlDelegationRequest;
use crate::{GraphqlExecutionTarget, ToolExecutionError, ToolGraphqlRequest, ToolGraphqlResponse};

/// Ephemeral delegated credential paired with its exact redacted authority
/// request.
///
/// The credential is secret and intentionally not serializable or cloneable.
/// Constructing this value asserts that the deployment issuer minted authority
/// no broader than the request; the crate cannot introspect proprietary token
/// claims. It must never be persisted, logged, returned to a model/client, or
/// reused for another operation.
pub struct AiRemoteGraphqlAuthority {
    request: AiRemoteGraphqlDelegationRequest,
    credential: SecretString,
}

impl AiRemoteGraphqlAuthority {
    /// Wraps a credential minted for exactly one delegation request.
    ///
    /// # Errors
    ///
    /// Returns [`ToolExecutionError::Authorization`] when the credential is
    /// empty. The trusted issuer remains responsible for matching its actual
    /// claims and expiry to the supplied request.
    pub fn for_request(
        request: &AiRemoteGraphqlDelegationRequest,
        credential: SecretString,
    ) -> Result<Self, ToolExecutionError> {
        if credential.expose_secret().trim().is_empty() {
            return Err(ToolExecutionError::Authorization);
        }
        Ok(Self {
            request: request.clone(),
            credential,
        })
    }

    /// Exact redacted request asserted by the issuer.
    pub const fn request(&self) -> &AiRemoteGraphqlDelegationRequest {
        &self.request
    }

    /// Ephemeral secret credential for the private transport only.
    ///
    /// Callers must not log, persist, clone into durable state, or expose this
    /// value to a model/client.
    pub const fn credential(&self) -> &SecretString {
        &self.credential
    }
}

impl fmt::Debug for AiRemoteGraphqlAuthority {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiRemoteGraphqlAuthority")
            .field("request_hash", &self.request.stable_hash())
            .field("credential", &"[REDACTED]")
            .finish()
    }
}

/// Deployment issuer for fresh audience/resource/operation-bound remote
/// GraphQL authority.
#[async_trait]
pub trait AiRemoteGraphqlAuthorityIssuer: Send + Sync {
    /// Mints one ephemeral credential for the exact redacted request.
    ///
    /// The resolved principal contains current authority but no incoming bearer
    /// credential. Implementations must preserve the human actor, narrow rather
    /// than widen authority, and enforce the requested expiry.
    ///
    /// # Errors
    ///
    /// Returns a safe [`ToolExecutionError`] when current authority cannot be
    /// minted exactly; implementations must fail closed without returning a
    /// broader or partially bound credential.
    ///
    /// Distinguish a refusal from no answer:
    ///
    /// - [`ToolExecutionError::Authorization`] only when the authority service
    ///   completed its decision and refused this exact request;
    /// - [`ToolExecutionError::AuthorityUnavailable`] when it gave no answer:
    ///   unreachable, timed out, a 5xx, or another transient outage. The
    ///   runtime reports this as a retryable outage, never as a denial; and
    /// - [`ToolExecutionError::Reauthorization`] when the principal must
    ///   authenticate again.
    ///
    /// Issuance happens while the request context is built, before any
    /// transport, so none of these errors can follow an application effect.
    async fn issue(
        &self,
        principal: &ResolvedPrincipal,
        request: &AiRemoteGraphqlDelegationRequest,
    ) -> Result<AiRemoteGraphqlAuthority, ToolExecutionError>;

    /// Mints authority after exact registered document, name, variables, and
    /// invocation validation, with local access to the actual operation.
    ///
    /// The default preserves [`Self::issue`]. A trusted host may override this
    /// to derive an application argument digest from its reviewed static
    /// mapping before sending the redacted request to an external issuer.
    /// Federation can rewrite transport documents: the target must validate
    /// such a digest against its actual resolved arguments. No generic mapping
    /// or downstream claim enforcement is inferred by this hook.
    ///
    /// Operation content may be confidential; do not log it or automatically
    /// send it to a credential issuer. This method grants no additional policy
    /// authority and must preserve the exact delegation request.
    ///
    /// # Errors
    ///
    /// Returns a safe error if current authority or the host's exact argument
    /// binding cannot be established, with the same refusal versus no-answer
    /// distinction as [`Self::issue`]: [`ToolExecutionError::AuthorityUnavailable`]
    /// for an unanswered or failed authority service, and
    /// [`ToolExecutionError::Authorization`] only for a completed refusal.
    async fn issue_for_request(
        &self,
        principal: &ResolvedPrincipal,
        delegation: &AiRemoteGraphqlDelegationRequest,
        request: &ToolGraphqlRequest,
    ) -> Result<AiRemoteGraphqlAuthority, ToolExecutionError> {
        let _ = request;
        self.issue(principal, delegation).await
    }
}

/// Private deployment transport for one exact remote GraphQL operation.
///
/// Implementations map the logical target ID to a fixed private allowlisted
/// destination. Neither a model nor `ToolGraphqlRequest` supplies a URL. A
/// direct-service route must enforce authority no broader than its equivalent
/// routed operation.
#[async_trait]
pub trait AiRemoteGraphqlTransport: Send + Sync {
    /// Sends one server-authored request with its ephemeral authority.
    ///
    /// # Errors
    ///
    /// Returns a safe [`ToolExecutionError`] when routing, authorization,
    /// transport, response bounds, or application execution fails.
    async fn execute(
        &self,
        target: &GraphqlExecutionTarget,
        authority: &AiRemoteGraphqlAuthority,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError>;
}
