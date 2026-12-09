use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock, RecentMfaPolicy};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_transaction, pricing_scope as record_scope, principal_kind};
use crate::persistence::{
    AiAuditEventRecord, AiPricingPolicyRecord, AiPricingPolicyRecordWhereInput,
    CreateAiAuditEventRecordInput, CreateAiPricingPolicyRecordInput,
};
use crate::{
    AiConfigurationAccessPolicy, AiConfigurationAction, AiError, AiPricingCatalogService,
    AiPricingPolicyView, AiProviderKindInput, AiScope, CreateAiPricingPolicyInput,
};

use super::limits::AiPricingCatalogManagementLimits;
use super::validation::{
    normalize_model, validate_rates, validate_record, validate_reference, validate_scope,
};

/// ORM-backed immutable pricing catalog.
///
/// Every version is immediately effective but is never selected implicitly:
/// callers bind its globally unique reference into a budget reservation. The
/// same service provides conservative preflight quotes and authoritative
/// token plus supported built-in settlement for that exact version.
#[derive(Clone)]
pub struct OrmAiPricingService {
    pub(super) database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiConfigurationAccessPolicy>,
    recent_mfa_policy: RecentMfaPolicy,
    clock: Arc<dyn Clock>,
    limits: AiPricingCatalogManagementLimits,
}

impl OrmAiPricingService {
    /// Creates an immutable pricing service under deployment hard bounds.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiConfigurationAccessPolicy>,
        recent_mfa_policy: RecentMfaPolicy,
        clock: Arc<dyn Clock>,
        limits: AiPricingCatalogManagementLimits,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            access_policy,
            recent_mfa_policy,
            clock,
            limits,
        }
    }

    async fn require_access(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiConfigurationAction,
    ) -> Result<(), AiError> {
        validate_scope(scope)?;
        if let Some(tenant_id) = principal.tenant_id()
            && scope.tenant_id.as_deref() != Some(tenant_id)
        {
            return Err(AiError::Forbidden);
        }
        if self
            .access_policy
            .can_configure(principal, scope, action)
            .await
        {
            Ok(())
        } else {
            Err(AiError::Forbidden)
        }
    }

    fn require_recent_mfa(&self, principal: &AuthPrincipal) -> Result<(), AiError> {
        let user = principal.as_user().ok_or(AiError::RecentMfaRequired)?;
        self.recent_mfa_policy
            .evaluate(user, self.clock.as_ref())
            .map_err(|_| AiError::RecentMfaRequired)
    }

    pub(super) async fn exact_version(
        &self,
        version_reference: &str,
    ) -> Result<AiPricingPolicyRecord, AiError> {
        validate_reference(version_reference)?;
        let rows = self
            .database
            .transaction(TransactionMode::Default, {
                let version_reference = version_reference.to_owned();
                move |tx| {
                    Box::pin(async move {
                        tx.query::<AiPricingPolicyRecord>()
                            .filter(AiPricingPolicyRecordWhereInput {
                                version_reference: Some(StringFilter {
                                    eq: Some(version_reference),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(2)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)
                    })
                }
            })
            .await
            .map_err(map_transaction)?;
        if rows.len() != 1 {
            return if rows.is_empty() {
                Err(AiError::NotFound)
            } else {
                Err(AiError::InvalidConfiguration(
                    "pricing version uniqueness is corrupt".to_owned(),
                ))
            };
        }
        let record = rows.into_iter().next().ok_or(AiError::NotFound)?;
        validate_record(&record)?;
        Ok(record)
    }
}

#[async_trait]
impl AiPricingCatalogService for OrmAiPricingService {
    async fn pricing_policies(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        provider_kind: AiProviderKindInput,
        provider_model: String,
    ) -> Result<Vec<AiPricingPolicyView>, AiError> {
        self.require_access(principal, &scope, AiConfigurationAction::ReadPricingCatalog)
            .await?;
        let provider_model = normalize_model(provider_model)?;
        let expected_model = provider_model.clone();
        let scope_key = crate::ai_scope_key(&scope);
        let rows = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiPricingPolicyRecord>()
                        .filter(AiPricingPolicyRecordWhereInput {
                            scope_key: Some(StringFilter {
                                eq: Some(scope_key),
                                ..Default::default()
                            }),
                            provider_kind: Some(StringFilter {
                                eq: Some(provider_kind.as_str().to_owned()),
                                ..Default::default()
                            }),
                            provider_model: Some(StringFilter {
                                eq: Some(provider_model),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(101)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        if rows.len() > 100 {
            return Err(AiError::InvalidConfiguration(
                "pricing route exceeds the bounded version limit".to_owned(),
            ));
        }
        rows.iter()
            .map(|record| {
                validate_record(record)?;
                if record_scope(record) != scope
                    || record.provider_kind != provider_kind.as_str()
                    || record.provider_model != expected_model
                {
                    return Err(AiError::InvalidConfiguration(
                        "pricing route binding is corrupt".to_owned(),
                    ));
                }
                Ok(pricing_view(record))
            })
            .collect()
    }

    async fn create_pricing_policy(
        &self,
        principal: &AuthPrincipal,
        mut input: CreateAiPricingPolicyInput,
    ) -> Result<AiPricingPolicyView, AiError> {
        self.require_recent_mfa(principal)?;
        let scope: AiScope = input.scope.clone().into();
        self.require_access(
            principal,
            &scope,
            AiConfigurationAction::ManagePricingCatalog,
        )
        .await?;
        input.provider_model = normalize_model(input.provider_model)?;
        validate_rates(&input, self.limits)?;

        let id = Uuid::new_v4();
        let version_reference = format!("pricing:{id}");
        let scope_key = crate::ai_scope_key(&scope);
        let provider_kind = input.provider_kind.as_str().to_owned();
        let provider_model = input.provider_model;
        let actor_kind = principal_kind(principal);
        let actor_subject = principal.subject().to_owned();
        let maximum_versions =
            i64::try_from(self.limits.maximum_versions_per_route()).map_err(|_| {
                AiError::InvalidConfiguration("invalid pricing version limit".to_owned())
            })?;
        let audit_reference = version_reference.clone();
        let record = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let count = tx
                        .query::<AiPricingPolicyRecord>()
                        .filter(AiPricingPolicyRecordWhereInput {
                            scope_key: Some(StringFilter {
                                eq: Some(scope_key.clone()),
                                ..Default::default()
                            }),
                            provider_kind: Some(StringFilter {
                                eq: Some(provider_kind.clone()),
                                ..Default::default()
                            }),
                            provider_model: Some(StringFilter {
                                eq: Some(provider_model.clone()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .count()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if count >= maximum_versions {
                        return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
                    }
                    let record = tx
                        .insert::<AiPricingPolicyRecord>(CreateAiPricingPolicyRecordInput {
                            id,
                            version_reference,
                            scope_key,
                            scope_kind: scope.kind,
                            scope_id: scope.id,
                            tenant_id: scope.tenant_id,
                            provider_kind,
                            provider_model,
                            fixed_call_microunits: input.fixed_call_microunits,
                            input_microunits_per_million: input.input_microunits_per_million,
                            cached_input_microunits_per_million: input
                                .cached_input_microunits_per_million,
                            output_microunits_per_million: input.output_microunits_per_million,
                            web_search_microunits_per_call: input.web_search_microunits_per_call,
                            file_search_microunits_per_call: input.file_search_microunits_per_call,
                            created_by_principal_kind: actor_kind.clone(),
                            created_by_subject: actor_subject.clone(),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: actor_kind,
                        actor_subject,
                        action: "ai.pricing_policy.create".to_owned(),
                        resource_kind: "pricing_policy".to_owned(),
                        resource_reference: audit_reference,
                        outcome: "allowed".to_owned(),
                        reason_code: "immutable_pricing_version_created".to_owned(),
                        correlation_id: Uuid::new_v4().to_string(),
                        causation_id: None,
                        policy_version: None,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(record)
                })
            })
            .await
            .map_err(map_transaction)?;
        validate_record(&record)?;
        Ok(pricing_view(&record))
    }
}

fn pricing_view(record: &AiPricingPolicyRecord) -> AiPricingPolicyView {
    AiPricingPolicyView {
        id: record.id,
        version_reference: record.version_reference.clone(),
        scope_kind: record.scope_kind.clone(),
        scope_id: record.scope_id.clone(),
        tenant_id: record.tenant_id.clone(),
        provider_kind: record.provider_kind.clone(),
        provider_model: record.provider_model.clone(),
        fixed_call_microunits: record.fixed_call_microunits,
        input_microunits_per_million: record.input_microunits_per_million,
        cached_input_microunits_per_million: record.cached_input_microunits_per_million,
        output_microunits_per_million: record.output_microunits_per_million,
        web_search_microunits_per_call: record.web_search_microunits_per_call,
        file_search_microunits_per_call: record.file_search_microunits_per_call,
        created_at: record.created_at,
    }
}
