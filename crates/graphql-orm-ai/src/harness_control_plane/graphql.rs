//! Composable authenticated GraphQL roots for the AI harness control plane.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions, InputObject, Object};
use secrecy::SecretString;

use crate::{AiError, AiScopeInput};

use super::{
    AiHarnessAccountService, AiHarnessAccountStatusView, AiHarnessAuthCallbackSubmission,
    AiHarnessAuthCredentialEntry, AiHarnessAuthFlowStateView, AiHarnessDiscoveryService,
    AiHarnessDriverKind, AiHarnessInstanceId, AiHarnessMaintenanceService,
    AiHarnessModelCatalogEntry, AiHarnessModelCatalogEntryView, AiHarnessModelCatalogService,
    AiHarnessPooledQuotaView, AiHarnessQuotaService, AiHarnessQuotaSnapshot,
    AiHarnessUpdateAdvisory, AiHarnessUpdateOutcome, AiHarnessUsageAccess, AiInstalledHarnessView,
    MAX_AI_HARNESS_CREDENTIAL_FIELDS, MAX_AI_HARNESS_INSTANCES, MAX_AI_HARNESS_MODELS,
    pool_harness_quotas, validate_identifier,
};

/// Input for updating a harness instance's usage-access consent state.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SetAiHarnessUsageAccessInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
    /// Explicit consent state (`UNSET`, `ALLOWED`, or `DENIED`).
    pub usage_access: AiHarnessUsageAccess,
}

/// Input for triggering a host-reviewed harness self-update.
///
/// Intentionally carries no command, executable, version, or argument fields:
/// update execution is governed exclusively by the host's reviewed argv table
/// for verified install origins.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct ApplyAiHarnessUpdateInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
}

/// Input for starting a redacted interactive harness authentication flow.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct StartAiHarnessAuthFlowInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
}

/// Input for completing a browser auth interaction via a write-only callback.
#[derive(Clone, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SubmitAiHarnessAuthCallbackInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
    /// Server-minted auth flow identifier.
    pub flow_id: String,
    /// Write-only callback URL or authorization code (immediately wrapped in
    /// `SecretString` and never echoed or stored in the ORM database).
    pub callback_payload: String,
}

/// One write-only credential field submission inside
/// [`SubmitAiHarnessAuthCredentialsInput`].
#[derive(Clone, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SubmitAiHarnessAuthCredentialFieldInput {
    /// Field identifier matching the active prompt's descriptor.
    pub field_id: String,
    /// Write-only field value (immediately wrapped in `SecretString`).
    pub value: String,
}

/// Input for submitting write-only credentials to an active harness auth flow.
#[derive(Clone, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SubmitAiHarnessAuthCredentialsInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
    /// Server-minted auth flow identifier.
    pub flow_id: String,
    /// Bounded non-empty list of write-only credential fields.
    pub entries: Vec<SubmitAiHarnessAuthCredentialFieldInput>,
}

/// Input for cancelling an active harness authentication flow.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct CancelAiHarnessAuthFlowInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
    /// Optional server-minted flow identifier to cancel.
    pub flow_id: Option<String>,
}

/// Input for signing out a harness instance and clearing external credentials.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SignOutAiHarnessAccountInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
}

/// Composable authenticated GraphQL query root for the AI harness control plane.
///
/// Every root field is automatically registered in
/// [`crate::ai_control_plane_root_fields`] and refused to model-invoked tools.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiHarnessQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiHarnessQueryRoot {
    /// Lists bounded, redacted discovery snapshots of configured AI harnesses.
    ///
    /// Discovery is informational only and grants no execution or tool
    /// authority.
    async fn ai_harnesses(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Vec<AiInstalledHarnessView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let harnesses = discovery_service(context)?
            .list_harnesses(&principal, scope.into())
            .await
            .map_err(extend)?;
        if harnesses.len() > MAX_AI_HARNESS_INSTANCES {
            return Err(AiError::InvalidConfiguration(
                "AI harness discovery service returned an unbounded list".to_owned(),
            )
            .extend());
        }
        let mut seen = BTreeSet::new();
        for harness in &harnesses {
            harness.validate().map_err(extend)?;
            if !seen.insert(harness.instance_id.as_str()) {
                return Err(AiError::InvalidConfiguration(
                    "AI harness discovery service returned duplicate instance ids".to_owned(),
                )
                .extend());
            }
        }
        Ok(harnesses)
    }

    /// Lists the bounded model and typed option catalog for one harness instance.
    async fn ai_harness_models(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<Vec<AiHarnessModelCatalogEntryView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        let entries = model_catalog_service(context)?
            .list_models(&principal, scope.into(), instance_id)
            .await
            .map_err(extend)?;
        if entries.len() > MAX_AI_HARNESS_MODELS {
            return Err(AiError::InvalidConfiguration(
                "AI harness model catalog returned an unbounded list".to_owned(),
            )
            .extend());
        }
        let mut seen_models = BTreeSet::new();
        let mut views = Vec::with_capacity(entries.len());
        for entry in &entries {
            entry.validate().map_err(extend)?;
            if !seen_models.insert(entry.model_id.as_str()) {
                return Err(AiError::InvalidConfiguration(
                    "AI harness model catalog returned duplicate model ids".to_owned(),
                )
                .extend());
            }
            views.push(AiHarnessModelCatalogEntry::to_view(entry));
        }
        Ok(views)
    }

    /// Inspects the version and update advisory for one harness instance.
    async fn ai_harness_update_advisory(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<AiHarnessUpdateAdvisory> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        let advisory = maintenance_service(context)?
            .check_update(&principal, scope.into(), instance_id)
            .await
            .map_err(extend)?;
        advisory.validate().map_err(extend)?;
        Ok(advisory)
    }

    /// Returns the redacted account status for one harness instance.
    async fn ai_harness_account_status(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<AiHarnessAccountStatusView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        let status = account_service(context)?
            .account_status(&principal, scope.into(), instance_id)
            .await
            .map_err(extend)?;
        status.validate().map_err(extend)?;
        Ok(status)
    }

    /// Returns the redacted interactive auth-flow state for one harness instance.
    async fn ai_harness_auth_flow(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        let state = account_service(context)?
            .auth_flow_state(&principal, scope.into(), instance_id)
            .await
            .map_err(extend)?;
        state.validate().map_err(extend)?;
        Ok(state.to_view())
    }

    /// Reads the lightweight quota/plan-limit snapshot for one harness instance.
    async fn ai_harness_quota(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<AiHarnessQuotaSnapshot> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        let snapshot = quota_service(context)?
            .quota_snapshot(&principal, scope.into(), instance_id)
            .await
            .map_err(extend)?;
        snapshot.validate().map_err(extend)?;
        Ok(snapshot)
    }

    /// Reads bounded lightweight quota snapshots, optionally filtered to one
    /// driver family.
    async fn ai_harness_quotas(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        driver_kind: Option<String>,
    ) -> async_graphql::Result<Vec<AiHarnessQuotaSnapshot>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let driver_kind = driver_kind
            .map(AiHarnessDriverKind::new)
            .transpose()
            .map_err(extend)?;
        let snapshots = quota_service(context)?
            .quota_snapshots(&principal, scope.into(), driver_kind.clone())
            .await
            .map_err(extend)?;
        validate_quota_snapshot_list(&snapshots, driver_kind.as_ref()).map_err(extend)?;
        Ok(snapshots)
    }

    /// Computes a lightweight pooled quota view across all visible instances
    /// of one driver family.
    async fn ai_harness_pooled_quota(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        driver_kind: String,
    ) -> async_graphql::Result<AiHarnessPooledQuotaView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let driver_kind = AiHarnessDriverKind::new(driver_kind).map_err(extend)?;
        let snapshots = quota_service(context)?
            .quota_snapshots(&principal, scope.into(), Some(driver_kind.clone()))
            .await
            .map_err(extend)?;
        validate_quota_snapshot_list(&snapshots, Some(&driver_kind)).map_err(extend)?;
        pool_harness_quotas(driver_kind, &snapshots).map_err(extend)
    }
}

/// Composable authenticated GraphQL mutation root for the AI harness control
/// plane.
///
/// Every root field is automatically registered in
/// [`crate::ai_control_plane_root_fields`] and refused to model-invoked tools.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiHarnessMutationRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiHarnessMutationRoot {
    /// Updates the explicit usage-access consent state for one harness instance.
    async fn set_ai_harness_usage_access(
        &self,
        context: &Context<'_>,
        input: SetAiHarnessUsageAccessInput,
    ) -> async_graphql::Result<AiInstalledHarnessView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        let updated = discovery_service(context)?
            .set_usage_access(
                &principal,
                input.scope.into(),
                instance_id,
                input.usage_access,
            )
            .await
            .map_err(extend)?;
        updated.validate().map_err(extend)?;
        Ok(updated)
    }

    /// Triggers a host-reviewed, admin-authorized harness self-update.
    async fn apply_ai_harness_update(
        &self,
        context: &Context<'_>,
        input: ApplyAiHarnessUpdateInput,
    ) -> async_graphql::Result<AiHarnessUpdateOutcome> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        let outcome = maintenance_service(context)?
            .apply_update(&principal, input.scope.into(), instance_id)
            .await
            .map_err(extend)?;
        outcome.validate().map_err(extend)?;
        Ok(outcome)
    }

    /// Starts a redacted interactive authentication flow for one harness instance.
    async fn start_ai_harness_auth_flow(
        &self,
        context: &Context<'_>,
        input: StartAiHarnessAuthFlowInput,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        let state = account_service(context)?
            .start_auth_flow(&principal, input.scope.into(), instance_id)
            .await
            .map_err(extend)?;
        state.validate().map_err(extend)?;
        Ok(state.to_view())
    }

    /// Completes a browser auth flow using a write-only callback payload.
    async fn submit_ai_harness_auth_callback(
        &self,
        context: &Context<'_>,
        input: SubmitAiHarnessAuthCallbackInput,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        let submission = AiHarnessAuthCallbackSubmission::new(
            input.flow_id,
            SecretString::from(input.callback_payload),
        )
        .map_err(extend)?;
        let state = account_service(context)?
            .submit_auth_callback(&principal, input.scope.into(), instance_id, submission)
            .await
            .map_err(extend)?;
        state.validate().map_err(extend)?;
        Ok(state.to_view())
    }

    /// Submits write-only credentials for an active harness authentication flow.
    async fn submit_ai_harness_auth_credentials(
        &self,
        context: &Context<'_>,
        input: SubmitAiHarnessAuthCredentialsInput,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        validate_identifier(&input.flow_id, "auth flow id").map_err(extend)?;
        if input.entries.is_empty() || input.entries.len() > MAX_AI_HARNESS_CREDENTIAL_FIELDS {
            return Err(AiError::InvalidInput(
                "AI harness credential submission must contain 1..=16 fields".to_owned(),
            )
            .extend());
        }
        let mut seen_fields = BTreeSet::new();
        let mut entries = Vec::with_capacity(input.entries.len());
        for raw_entry in input.entries {
            let entry = AiHarnessAuthCredentialEntry::new(
                raw_entry.field_id,
                SecretString::from(raw_entry.value),
            )
            .map_err(extend)?;
            if !seen_fields.insert(entry.field_id().to_owned()) {
                return Err(AiError::InvalidInput(
                    "duplicate field_id in AI harness credential submission".to_owned(),
                )
                .extend());
            }
            entries.push(entry);
        }
        let state = account_service(context)?
            .submit_auth_credentials(
                &principal,
                input.scope.into(),
                instance_id,
                input.flow_id,
                entries,
            )
            .await
            .map_err(extend)?;
        state.validate().map_err(extend)?;
        Ok(state.to_view())
    }

    /// Cancels an active harness authentication flow.
    async fn cancel_ai_harness_auth_flow(
        &self,
        context: &Context<'_>,
        input: CancelAiHarnessAuthFlowInput,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        if let Some(flow_id) = &input.flow_id {
            validate_identifier(flow_id, "auth flow id").map_err(extend)?;
        }
        let state = account_service(context)?
            .cancel_auth_flow(&principal, input.scope.into(), instance_id, input.flow_id)
            .await
            .map_err(extend)?;
        state.validate().map_err(extend)?;
        Ok(state.to_view())
    }

    /// Signs out a harness instance and clears external credentials.
    async fn sign_out_ai_harness_account(
        &self,
        context: &Context<'_>,
        input: SignOutAiHarnessAccountInput,
    ) -> async_graphql::Result<AiHarnessAccountStatusView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        let status = account_service(context)?
            .sign_out(&principal, input.scope.into(), instance_id)
            .await
            .map_err(extend)?;
        status.validate().map_err(extend)?;
        Ok(status)
    }
}

fn validate_quota_snapshot_list(
    snapshots: &[AiHarnessQuotaSnapshot],
    expected_driver: Option<&AiHarnessDriverKind>,
) -> Result<(), AiError> {
    if snapshots.len() > MAX_AI_HARNESS_INSTANCES {
        return Err(AiError::InvalidConfiguration(
            "AI harness quota service returned an unbounded snapshot list".to_owned(),
        ));
    }
    let mut seen = BTreeSet::new();
    for snapshot in snapshots {
        snapshot.validate()?;
        if let Some(expected) = expected_driver
            && snapshot.driver_kind != expected.as_str()
        {
            return Err(AiError::InvalidConfiguration(
                "AI harness quota service returned a snapshot for an unexpected driver kind"
                    .to_owned(),
            ));
        }
        if !seen.insert(snapshot.instance_id.as_str()) {
            return Err(AiError::InvalidConfiguration(
                "AI harness quota service returned duplicate instance ids".to_owned(),
            ));
        }
    }
    Ok(())
}

fn discovery_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessDiscoveryService>> {
    context
        .data_opt::<Arc<dyn AiHarnessDiscoveryService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI harness discovery service is missing".to_owned())
                .extend()
        })
}

fn model_catalog_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessModelCatalogService>> {
    context
        .data_opt::<Arc<dyn AiHarnessModelCatalogService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI harness model catalog service is missing".to_owned())
                .extend()
        })
}

fn maintenance_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessMaintenanceService>> {
    context
        .data_opt::<Arc<dyn AiHarnessMaintenanceService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI harness maintenance service is missing".to_owned())
                .extend()
        })
}

fn account_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessAccountService>> {
    context
        .data_opt::<Arc<dyn AiHarnessAccountService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI harness account service is missing".to_owned())
                .extend()
        })
}

fn quota_service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiHarnessQuotaService>> {
    context
        .data_opt::<Arc<dyn AiHarnessQuotaService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI harness quota service is missing".to_owned()).extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
