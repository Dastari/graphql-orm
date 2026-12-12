//! Stored entity reference resolution and model-input handle projection.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::service::OrmAiSessionService;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{content_context, map_orm, map_transaction, record_scope};
use crate::persistence::{AiMessageBlockRecord, AiMessageBlockRecordWhereInput, AiMessageRecord};
use crate::{AiError, AiScope, AiSessionAction, AiSessionId};

impl OrmAiSessionService {
    /// Resolves stored handles for one use by `principal`. Without a registry
    /// every handle is unavailable.
    pub(super) async fn resolve_entity_references_for_use(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        handles: Vec<crate::AiEntityReferenceInput>,
    ) -> Vec<crate::AiEntityReferenceUse> {
        match &self.entity_references {
            Some(registry) if !handles.is_empty() => {
                registry.resolve_for_use(principal, scope, &handles).await
            }
            _ => handles
                .into_iter()
                .map(crate::AiEntityReferenceUse::unavailable)
                .collect(),
        }
    }

    /// Builds the entity-reference model input for messages of a session.
    ///
    /// For every listed message that carries references, the result holds
    /// one handle block per stored reference, in submission order. A handle
    /// names the reference and reserves bytes for its data in the egress
    /// estimate; it carries no data, and this method does not call the host
    /// hook. Put the blocks in [`crate::ModelRequest::input`]. The
    /// provider-call executor resolves each handle for the run's rehydrated
    /// principal when it dispatches the request, and again whenever a later
    /// request replays it; a reference that principal cannot read then is
    /// sent as the fixed unavailable marker. Messages without references and
    /// purged messages are omitted.
    ///
    /// Without a registry on this service the handles reserve no bytes, so
    /// they can only ever be sent as the marker.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for more than 256 or repeated
    /// message identifiers, and [`AiError::NotFound`] when a message does not
    /// exist, is not in `session_id`, or the session is not readable by
    /// `principal` under current policy.
    pub async fn entity_reference_model_input(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        message_ids: &[Uuid],
    ) -> Result<Vec<crate::AiMessageEntityReferenceInput>, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        let mut distinct = message_ids.to_vec();
        distinct.sort_unstable();
        distinct.dedup();
        if message_ids.len() > 256 || distinct.len() != message_ids.len() {
            return Err(AiError::InvalidInput(
                "invalid entity reference message list".to_owned(),
            ));
        }
        self.require_session_policy(principal, session_id, AiSessionAction::Read)
            .await?;
        let session = self
            .visible_session(principal, session_id, AiSessionAction::Read)
            .await?
            .ok_or(AiError::NotFound)?;
        let scope = record_scope(&session);
        let policy = self.protection_policy(principal, &scope).await?;
        let mut per_message = Vec::new();
        let mut handles = Vec::new();
        for message_id in message_ids {
            let message = AiMessageRecord::find_by_id(&self.database, message_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
            if message.session_id != session.id {
                return Err(AiError::NotFound);
            }
            if message.content_purged_at.is_some() || message.block_count <= 1 {
                continue;
            }
            let message_id = *message_id;
            let rows = self
                .database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        tx.query::<AiMessageBlockRecord>()
                            .filter(AiMessageBlockRecordWhereInput {
                                message_id: Some(UuidFilter {
                                    eq: Some(message_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(
                                crate::entity_references::MAXIMUM_USER_MESSAGE_BLOCKS + 1,
                            )
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)
                    })
                })
                .await
                .map_err(map_transaction)?;
            let first = handles.len();
            for row in rows {
                if !crate::is_entity_reference_block_kind(&row.block_kind) {
                    continue;
                }
                let content = self
                    .open_value(
                        &policy,
                        content_context(
                            "graphql_orm_ai_message_blocks",
                            row.id,
                            "protected_content",
                            &scope,
                        ),
                        &row.protected_content,
                    )
                    .await?;
                handles.push(
                    crate::entity_references::stored_handle(&content)
                        .ok_or(AiError::PersistenceFailed)?,
                );
            }
            if handles.len() > first {
                per_message.push((message_id, first..handles.len()));
            }
        }
        // Handles only. Nothing is resolved here; the executor resolves at
        // dispatch, once per request, so the cap is per provider request.
        let registry = self.entity_references.as_ref();
        Ok(per_message
            .into_iter()
            .map(|(message_id, range)| crate::AiMessageEntityReferenceInput {
                message_id,
                blocks: handles[range]
                    .iter()
                    .map(|handle| {
                        registry.map_or_else(
                            || crate::entity_references::unreserved_handle_block(handle),
                            |registry| registry.model_input_block(handle),
                        )
                    })
                    .collect(),
            })
            .collect())
    }
}
