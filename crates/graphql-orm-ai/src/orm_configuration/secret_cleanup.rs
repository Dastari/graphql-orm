//! Host-only obsolete secret cleanup command listing and completion.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use super::audit::{AuditFact, insert_audit};
use super::service::OrmAiConfigurationService;
use super::types::{AiPendingSecretCleanup, AiPendingSecretCleanupPage};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_orm, map_transaction, principal_kind};
use crate::persistence::{
    AiProviderProfileRecord, AiProviderProfileRecordWhereInput, AiSecretCleanupRecord,
    AiSecretCleanupRecordWhereInput, UpdateAiSecretCleanupRecordInput,
};
use crate::{AiConfigurationAction, AiError, AiScope, SecretRef};

impl OrmAiConfigurationService {
    /// Lists up to 100 pending secret cleanups in one exact configuration scope.
    ///
    /// Legacy commands without scope metadata are excluded and require operator review.
    /// # Errors
    /// Requires recent MFA and `ManageProviderCredentials` for the exact scope.
    /// Invalid cursors, invalid stored references and persistence errors fail closed.
    pub async fn pending_secret_cleanups(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        after: Option<String>,
    ) -> Result<AiPendingSecretCleanupPage, AiError> {
        self.require_recent_mfa(principal)?;
        self.require_access(
            principal,
            scope,
            AiConfigurationAction::ManageProviderCredentials,
        )
        .await?;
        let page = {
            let filter = AiSecretCleanupRecordWhereInput {
                scope_key: Some(StringFilter {
                    eq: Some(crate::ai_scope_key(scope)),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    eq: Some("pending".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            crate::orm_read_bounds::keyset_window(
                self.database.pagination_config().max_limit,
                graphql_orm::graphql::pagination::KeysetConnectionInput {
                    after,
                    first: Some(100),
                    ..Default::default()
                },
                move |chunk| {
                    AiSecretCleanupRecord::keyset_connection_page(
                        &self.database,
                        filter.clone(),
                        chunk,
                    )
                },
            )
        }
        .await
        .map_err(map_orm)?;
        let entries = page
            .edges
            .into_iter()
            .map(|edge| {
                Ok(AiPendingSecretCleanup {
                    id: edge.node.id,
                    reference: SecretRef::parse(edge.node.secret_reference)
                        .map_err(|_| AiError::PersistenceFailed)?,
                    row_version: edge.node.row_version,
                })
            })
            .collect::<Result<Vec<_>, AiError>>()?;
        Ok(AiPendingSecretCleanupPage {
            entries,
            next_cursor: if page.page_info.has_next_page {
                page.page_info.end_cursor
            } else {
                None
            },
        })
    }

    /// Deletes one unshared obsolete secret and completes its durable command.
    ///
    /// Store failure leaves the command pending. A reference still used by any
    /// provider profile cannot be deleted, including profiles in other scopes.
    /// # Errors
    /// Requires recent MFA and `ManageProviderCredentials` in the recorded scope.
    /// Missing or inaccessible commands return `NotFound`; stale versions and
    /// shared references or an unproven unfiltered scan return `Conflict`;
    /// store/database failures remain pending.
    pub async fn complete_secret_cleanup(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        id: Uuid,
        expected_version: i64,
    ) -> Result<(), AiError> {
        self.require_recent_mfa(principal)?;
        self.require_access(
            principal,
            scope,
            AiConfigurationAction::ManageProviderCredentials,
        )
        .await
        .map_err(|error| {
            if matches!(error, AiError::Forbidden) {
                AiError::NotFound
            } else {
                error
            }
        })?;
        let command = AiSecretCleanupRecord::find_by_id(&self.database, &id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if command.scope_key.as_deref() != Some(crate::ai_scope_key(scope).as_str()) {
            return Err(AiError::NotFound);
        }
        if command.row_version != expected_version || command.state != "pending" {
            return Err(AiError::Conflict);
        }
        self.delete_unshared_secret(
            command,
            Some((principal_kind(principal), principal.subject().to_owned())),
        )
        .await
    }

    async fn delete_unshared_secret(
        &self,
        command: AiSecretCleanupRecord,
        actor: Option<(String, String)>,
    ) -> Result<(), AiError> {
        // A filtered scan cannot establish that another profile has released
        // this reference. Preserve the durable command rather than delete blind.
        if !crate::orm_runs::recovery_filtering_excluded(&self.database).await {
            return Err(AiError::Conflict);
        }
        let reference = SecretRef::parse(command.secret_reference.clone())
            .map_err(|_| AiError::PersistenceFailed)?;
        // put(None) creates fresh references; host configuration never attaches an old
        // reference. Check all scopes before deleting a legacy shared reference.
        let reference_value = reference.as_str().to_owned();
        let users = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiProviderProfileRecord>()
                        .filter(AiProviderProfileRecordWhereInput {
                            credential_reference: Some(StringFilter {
                                eq: Some(reference_value),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        if !users.is_empty() {
            return Err(AiError::Conflict);
        }
        self.secret_store
            .delete(&reference)
            .await
            .map_err(|_| AiError::PersistenceFailed)?;
        let id = command.id;
        let completed_at = self.clock.now().unix_timestamp();
        let result = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let result = tx
                        .compare_and_swap::<AiSecretCleanupRecord>(
                            &id,
                            command.row_version,
                            AiSecretCleanupRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some("pending".to_owned()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiSecretCleanupRecordInput {
                                state: Some("complete".to_owned()),
                                completed_at: Some(Some(completed_at)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if matches!(&result, ConditionalUpdateOutcome::Updated(_)) {
                        let (kind, subject) = actor
                            .unwrap_or_else(|| ("system".to_owned(), "secret-cleanup".to_owned()));
                        insert_audit(
                            tx,
                            AuditFact {
                                actor_principal_kind: &kind,
                                actor_subject: &subject,
                                action: "ai.secret_cleanup.complete",
                                resource_kind: "secret_cleanup",
                                resource_reference: &id.to_string(),
                                outcome: "allowed",
                                reason_code: "unshared_secret_deleted",
                                policy_version: None,
                            },
                        )
                        .await?;
                    }
                    Ok(result)
                })
            })
            .await
            .map_err(map_transaction)?;
        match result {
            ConditionalUpdateOutcome::Updated(_) => Ok(()),
            _ => Err(AiError::Conflict),
        }
    }

    pub(super) async fn complete_cleanup(&self, id: Option<Uuid>) {
        if let Some(id) = id
            && let Ok(Some(command)) = AiSecretCleanupRecord::find_by_id(&self.database, &id).await
        {
            let _ = self.delete_unshared_secret(command, None).await;
        }
    }
}
