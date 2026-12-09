#[cfg(doc)]
use graphql_orm::graphql::orm::EntityPolicy;

/// Result of durably accepting one signature-verified provider webhook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiProviderWebhookReceiptOutcome {
    /// This call durably inserted the first receipt and its redacted audit.
    Recorded,
    /// The exact same provider/profile/event receipt was already durable.
    AlreadyRecorded,
}

/// Entity access a trusted provider-reconciliation worker allows outside its
/// own grant when the host database has no entity policy.
///
/// The webhook receipt service and the OpenAI background reconciliation and
/// terminal services always grant themselves repository access to their own
/// webhook receipt rows. Every other entity access goes to the host
/// [`EntityPolicy`] when one is installed. This value decides only what
/// happens when there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiTrustedWorkerEntityFallback {
    /// Refuse every access outside the worker's own grant. This is the
    /// default, so a database without an entity policy fails closed.
    #[default]
    Deny,
    /// Explicit opt-in: allow repository-surface access outside the grant.
    /// GraphQL query, mutation, subscription and relation surfaces stay
    /// refused. Use it only for a worker database that the host trusts with
    /// unrestricted repository access.
    AllowRepository,
}
