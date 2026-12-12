//! Configuration audit-fact insertion and scope validation helpers.

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::persistence::{AiAuditEventRecord, CreateAiAuditEventRecordInput};
use crate::{AiError, AiScope};

pub(crate) struct AuditFact<'a> {
    pub(crate) actor_principal_kind: &'a str,
    pub(crate) actor_subject: &'a str,
    pub(crate) action: &'a str,
    pub(crate) resource_kind: &'a str,
    pub(crate) resource_reference: &'a str,
    pub(crate) outcome: &'a str,
    pub(crate) reason_code: &'a str,
    pub(crate) policy_version: Option<String>,
}

pub(crate) async fn insert_audit(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    fact: AuditFact<'_>,
) -> Result<(), OrmPublicError> {
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: fact.actor_principal_kind.to_owned(),
        actor_subject: fact.actor_subject.to_owned(),
        action: fact.action.to_owned(),
        resource_kind: fact.resource_kind.to_owned(),
        resource_reference: fact.resource_reference.to_owned(),
        outcome: fact.outcome.to_owned(),
        reason_code: fact.reason_code.to_owned(),
        correlation_id: Uuid::new_v4().to_string(),
        causation_id: None,
        policy_version: fact.policy_version,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}

pub(crate) fn scope_key(scope: &AiScope) -> String {
    crate::ai_scope_key(scope)
}

pub(crate) fn validate_scope(scope: &AiScope) -> Result<(), AiError> {
    crate::domain::validate_ai_scope(scope, "invalid AI scope")
}
