//! Recording provider-retained responses and checking retained ledger rows
//! for session finalization.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::MutationContext;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::RETAINED;
use super::state::{DELETE_REQUIRED, parse_recorded_kind, retained_for_session};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiSessionRecord, AiStoredProviderResponseRecord, CreateAiStoredProviderResponseRecordInput,
};

/// Deterministic ledger identity, so a response recorded twice (a retried
/// write, an adopted checkpoint) keeps one row.
fn stored_response_identity(provider_kind: &str, profile: &str, response_id: &str) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai/stored-provider-response/v1\0");
    hasher.update(provider_kind.as_bytes());
    hasher.update([0]);
    hasher.update(profile.as_bytes());
    hasher.update([0]);
    hasher.update(response_id.as_bytes());
    let digest = hasher.finalize();
    let mut id = [0_u8; 16];
    id.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(id)
}

/// Records one provider-retained response in the caller's transaction.
///
/// Only OpenAI responses are recorded; it is the provider family with a
/// deletion boundary in this crate. A response already in the ledger is left
/// unchanged.
pub(crate) async fn record_retained_provider_response(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    provider_kind: &str,
    provider_profile_id: &str,
    provider_response_id: &str,
    now: i64,
) -> Result<(), OrmPublicError> {
    if parse_recorded_kind(provider_kind).is_none() {
        return Ok(());
    }
    if !crate::attachments::valid_safe_reference(provider_profile_id, 512)
        || !crate::attachments::valid_safe_reference(provider_response_id, 1_024)
    {
        return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
    }
    let id = stored_response_identity(provider_kind, provider_profile_id, provider_response_id);
    if tx
        .find_by_id::<AiStoredProviderResponseRecord>(&id)
        .await
        .map_err(OrmPublicError::from)?
        .is_some()
    {
        return Ok(());
    }
    // Retention releases rows only while their session is `deleting`. A
    // response that returns after the session was finalized would otherwise
    // stay `retained` forever, so it is due at once. A `deleting` session
    // keeps its purge cutoff: retention releases the row then, and
    // finalization waits until it has.
    let session_finalized = tx
        .find_by_id::<AiSessionRecord>(&session_id)
        .await
        .map_err(OrmPublicError::from)?
        .is_none_or(|session| session.state == "deleted");
    let (cleanup_state, cleanup_next_attempt_at) = if session_finalized {
        (DELETE_REQUIRED, Some(now))
    } else {
        (RETAINED, None)
    };
    tx.insert::<AiStoredProviderResponseRecord>(CreateAiStoredProviderResponseRecordInput {
        id,
        session_id,
        provider_kind: provider_kind.to_owned(),
        provider_profile_id: provider_profile_id.to_owned(),
        provider_response_id: provider_response_id.to_owned(),
        cleanup_state: cleanup_state.to_owned(),
        cleanup_generation: 0,
        cleanup_lease_expires_at: None,
        cleanup_next_attempt_at,
        provider_delete_requested_at: None,
        provider_delete_attempts: 0,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}

/// Whether a session still has retained responses that retention has not
/// released. Finalization waits for this to become false.
pub(in crate::orm_session_retention) async fn session_has_retained_responses(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
) -> Result<bool, OrmPublicError> {
    Ok(!tx
        .query::<AiStoredProviderResponseRecord>()
        .filter(retained_for_session(session_id))
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?
        .is_empty())
}
