use time::OffsetDateTime;
use uuid::Uuid;

use crate::orm_runs::PreparedProposal;
use crate::orm_support::{content_context, principal_identity};
use crate::{AiError, AiProposalAction, AiRunLease, ValidatedAiProposal};

use super::service::OrmAiProposalService;
use super::types::AiPersistedProposal;
use super::validation::{canonical_second, validate_expiry, validate_sources};

impl OrmAiProposalService {
    /// Protects and durably appends one schema/provenance-validated proposal
    /// through the exact current run fence.
    ///
    /// This method stages AI-owned data only. It never invokes an application
    /// mutation or treats proposal acceptance as domain authorization.
    ///
    /// # Errors
    ///
    /// Fails closed for stale principals/fences, session/scope/run mismatch,
    /// invalid provenance or expiry, unavailable protection, denied access,
    /// or persistence ambiguity.
    pub async fn persist_validated(
        &self,
        lease: &AiRunLease,
        proposal: ValidatedAiProposal,
        expires_at: Option<OffsetDateTime>,
    ) -> Result<AiPersistedProposal, AiError> {
        if proposal.draft.session_id != lease.session_id()
            || proposal.draft.run_id != lease.run_id()
            || proposal.descriptor.id != proposal.draft.proposal_type
        {
            return Err(AiError::Conflict);
        }
        validate_sources(
            &proposal.draft.sources,
            self.limits.maximum_source_references,
        )?;
        let now = canonical_second(self.clock.now());
        let expires_at = validate_expiry(expires_at, now, self.limits.maximum_lifetime)?;
        let resolved = self
            .resolve_current(lease.principal_reference(), now)
            .await?;
        if !self
            .access_policy
            .can_access_proposal(
                resolved.principal(),
                &proposal.draft.scope,
                proposal.draft.session_id,
                AiProposalAction::Create,
            )
            .await
        {
            return Err(AiError::Forbidden);
        }
        let protection = self
            .protection_policy(resolved.principal(), &proposal.draft.scope)
            .await?;
        let protected_payload = self
            .protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_proposals",
                    proposal.id.0,
                    "protected_payload",
                    &proposal.draft.scope,
                ),
                proposal.draft.payload,
            )
            .await?;
        let sources = serde_json::to_value(&proposal.draft.sources)
            .map_err(|_| AiError::PersistenceFailed)?;
        let event_id = Uuid::new_v4();
        let protected_event = self
            .protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &proposal.draft.scope,
                ),
                serde_json::json!({
                    "proposalId": proposal.id.0,
                    "proposalType": proposal.descriptor.id.as_str(),
                    "state": "pending_review"
                }),
            )
            .await?;
        let (owner_kind, owner_subject) = principal_identity(resolved.principal());
        let prepared = PreparedProposal {
            id: proposal.id.0,
            proposal_type: proposal.descriptor.id.as_str().to_owned(),
            schema_version: proposal.descriptor.schema_version,
            item_count: i64::from(proposal.draft.item_count),
            protected_payload,
            source_references: sources,
            created_by_subject: resolved.principal().subject().to_owned(),
            expires_at: expires_at.map(OffsetDateTime::unix_timestamp),
            event_id,
            protected_event,
            correlation_id: lease.run_id().0.to_string(),
            expected_owner_principal_kind: owner_kind,
            expected_owner_subject: owner_subject.to_owned(),
            expected_scope_kind: proposal.draft.scope.kind,
            expected_scope_id: proposal.draft.scope.id,
            expected_tenant_id: proposal.draft.scope.tenant_id,
        };
        let lease = self.run_service.append_proposal(lease, prepared).await?;
        Ok(AiPersistedProposal {
            proposal_id: proposal.id,
            lease,
        })
    }
}
