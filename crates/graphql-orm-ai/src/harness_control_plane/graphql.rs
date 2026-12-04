//! Composable authenticated GraphQL roots for the AI harness control plane.
//!
//! Every query and mutation resolver enforces
//! [`super::AiHarnessControlPlaneAccessPolicy`] from the GraphQL schema
//! context before invoking any host service, failing closed with
//! [`AiError::Forbidden`] when no policy is installed or when access is denied.

use std::collections::BTreeSet;
use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_graphql::{Context, ErrorExtensions, InputObject, Object};
use secrecy::SecretString;

use crate::{AiError, AiScope, AiScopeInput};

use super::{
    AiHarnessAccountService, AiHarnessAccountStatusView, AiHarnessAuthCallbackSubmission,
    AiHarnessAuthCredentialEntry, AiHarnessAuthFlowStateView, AiHarnessControlPlaneAccessPolicy,
    AiHarnessControlPlaneAction, AiHarnessDiscoveryService, AiHarnessDriverKind,
    AiHarnessInstanceId, AiHarnessMaintenanceService, AiHarnessModelCatalogEntry,
    AiHarnessModelCatalogEntryView, AiHarnessModelCatalogService, AiHarnessPooledQuotaView,
    AiHarnessQuotaService, AiHarnessQuotaSnapshot, AiHarnessUpdateAdvisory, AiHarnessUpdateOutcome,
    AiHarnessUsageAccess, AiInstalledHarnessView, AiProviderOptionDescriptor,
    MAX_AI_HARNESS_CATALOG_TOTAL_CHOICES, MAX_AI_HARNESS_CATALOG_TOTAL_OPTIONS,
    MAX_AI_HARNESS_CREDENTIAL_FIELDS, MAX_AI_HARNESS_INSTANCES, MAX_AI_HARNESS_MODELS,
    authorize_harness_control_plane_action, pool_harness_quotas, validate_identifier,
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
///
/// Deliberately derives neither `Debug` nor `Clone` so secret callback
/// payloads cannot be accidentally logged or copied.
///
/// Note on tracing: `#[graphql(secret)]` redacts this input in
/// `async-graphql`'s `Logger` and `Tracing` extensions, but upstream
/// `async_graphql::extensions::OpenTelemetry` records raw `graphql.variables`
/// and `graphql.source` on spans at span start. Hosts must not enable that
/// extension on schemas composing this root, or must scrub those attributes
/// before export.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SubmitAiHarnessAuthCallbackInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
    /// Server-minted auth flow identifier.
    pub flow_id: String,
    /// Write-only callback URL or authorization code (marked secret for
    /// GraphQL logging extensions, immediately wrapped in `SecretString`, and
    /// never echoed or stored in the ORM database).
    #[graphql(secret)]
    pub callback_payload: String,
}

/// One write-only credential field submission inside
/// [`SubmitAiHarnessAuthCredentialsInput`].
///
/// Deliberately derives neither `Debug` nor `Clone` so secret values cannot be
/// accidentally logged or copied.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SubmitAiHarnessAuthCredentialFieldInput {
    /// Field identifier matching the active prompt's descriptor.
    pub field_id: String,
    /// Write-only field value (marked secret for GraphQL logging extensions
    /// and immediately wrapped in `SecretString`).
    #[graphql(secret)]
    pub value: String,
}

/// Input for submitting write-only credentials to an active harness auth flow.
///
/// Deliberately derives neither `Debug` nor `Clone`.
///
/// Note on tracing: `#[graphql(secret)]` redacts `entries` and `value` in
/// `async-graphql`'s `Logger` and `Tracing` extensions, but upstream
/// `async_graphql::extensions::OpenTelemetry` records raw `graphql.variables`
/// and `graphql.source` on spans at span start. Hosts must not enable that
/// extension on schemas composing this root, or must scrub those attributes
/// before export.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SubmitAiHarnessAuthCredentialsInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
    /// Server-minted auth flow identifier.
    pub flow_id: String,
    /// Bounded non-empty list of write-only credential fields.
    ///
    /// Marked `#[graphql(secret)]` in addition to the nested `value` field
    /// because `async-graphql`'s `stringify_execute_doc` does not descend into
    /// list-of-input-object elements when redacting secrets.
    #[graphql(secret)]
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
/// [`crate::ai_control_plane_root_fields`] and refused to model-invoked tools,
/// and enforces [`AiHarnessControlPlaneAccessPolicy`] from the GraphQL schema
/// context before invoking any host service.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiHarnessQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiHarnessQueryRoot {
    /// Lists bounded, redacted discovery snapshots of configured AI harnesses
    /// permitted to the current principal.
    ///
    /// Authorizes scope-level listing (`instance_id = None`) first, then
    /// filters every returned instance through the access policy with
    /// `Some(&instance_id)` and drops denied rows. Discovery is informational
    /// only and grants no execution or tool authority.
    async fn ai_harnesses(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Vec<AiInstalledHarnessView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let policy = access_policy(context)?;
        authorize_harness_control_plane_action(
            policy.as_ref(),
            &principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadDiscovery,
        )
        .await
        .map_err(extend)?;
        let harnesses = discovery_service(context)?
            .list_harnesses(&principal, scope.clone())
            .await
            .map_err(extend)?;
        if harnesses.len() > MAX_AI_HARNESS_INSTANCES {
            return Err(AiError::InvalidConfiguration(
                "AI harness discovery service returned an unbounded list".to_owned(),
            )
            .extend());
        }
        let mut seen = BTreeSet::new();
        let mut permitted = Vec::with_capacity(harnesses.len());
        for harness in harnesses {
            let instance_id =
                AiHarnessInstanceId::new(&harness.instance_id).map_err(service_output_invalid)?;
            if !policy
                .can_access_harness(
                    &principal,
                    &scope,
                    Some(&instance_id),
                    AiHarnessControlPlaneAction::ReadDiscovery,
                )
                .await
            {
                continue;
            }
            harness.validate().map_err(service_output_invalid)?;
            if !seen.insert(harness.instance_id.clone()) {
                return Err(AiError::InvalidConfiguration(
                    "AI harness discovery service returned duplicate instance ids".to_owned(),
                )
                .extend());
            }
            permitted.push(harness);
        }
        Ok(permitted)
    }

    /// Lists the bounded model and typed option catalog for one harness instance.
    async fn ai_harness_models(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<Vec<AiHarnessModelCatalogEntryView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadModelCatalog,
        )
        .await?;
        let entries = model_catalog_service(context)?
            .list_models(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        if entries.len() > MAX_AI_HARNESS_MODELS {
            return Err(AiError::InvalidConfiguration(
                "AI harness model catalog returned an unbounded list".to_owned(),
            )
            .extend());
        }
        let mut seen_models = BTreeSet::new();
        let mut total_options = 0_usize;
        let mut total_choices = 0_usize;
        let mut views = Vec::with_capacity(entries.len());
        for entry in &entries {
            entry.validate().map_err(service_output_invalid)?;
            if !seen_models.insert(entry.model_id.as_str()) {
                return Err(AiError::InvalidConfiguration(
                    "AI harness model catalog returned duplicate model ids".to_owned(),
                )
                .extend());
            }
            total_options = total_options.saturating_add(entry.option_descriptors.len());
            for descriptor in &entry.option_descriptors {
                if let AiProviderOptionDescriptor::Select { options, .. } = descriptor {
                    total_choices = total_choices.saturating_add(options.len());
                }
            }
            if total_options > MAX_AI_HARNESS_CATALOG_TOTAL_OPTIONS
                || total_choices > MAX_AI_HARNESS_CATALOG_TOTAL_CHOICES
            {
                return Err(AiError::InvalidConfiguration(
                    "AI harness model catalog exceeded aggregate option budget".to_owned(),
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
        let scope: AiScope = scope.into();
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadUpdateAdvisory,
        )
        .await?;
        let advisory = maintenance_service(context)?
            .check_update(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        advisory.validate().map_err(service_output_invalid)?;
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
        let scope: AiScope = scope.into();
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadAccountStatus,
        )
        .await?;
        let status = account_service(context)?
            .account_status(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        status.validate().map_err(service_output_invalid)?;
        Ok(status)
    }

    /// Returns the redacted interactive auth-flow state for one harness instance.
    ///
    /// Live sign-in material (`interaction` containing browser auth URLs,
    /// device `user_code`s, credential prompts, or terminal excerpts) is
    /// projected only when the principal is also authorized for
    /// [`AiHarnessControlPlaneAction::ManageAccountAuth`]; callers with
    /// [`AiHarnessControlPlaneAction::ReadAccountStatus`] alone receive status
    /// metadata with `interaction = null`.
    async fn ai_harness_auth_flow(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        let policy = access_policy(context)?;
        authorize_harness_control_plane_action(
            policy.as_ref(),
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadAccountStatus,
        )
        .await
        .map_err(extend)?;
        let can_manage_auth = policy
            .can_access_harness(
                &principal,
                &scope,
                Some(&instance_id),
                AiHarnessControlPlaneAction::ManageAccountAuth,
            )
            .await;
        let state = account_service(context)?
            .auth_flow_state(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        state.validate().map_err(service_output_invalid)?;
        if can_manage_auth {
            Ok(state.to_view())
        } else {
            Ok(state.to_status_only_view())
        }
    }

    /// Reads the lightweight quota/plan-limit snapshot for one harness instance.
    async fn ai_harness_quota(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        instance_id: String,
    ) -> async_graphql::Result<AiHarnessQuotaSnapshot> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let instance_id = AiHarnessInstanceId::new(instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await?;
        let snapshot = quota_service(context)?
            .quota_snapshot(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        snapshot.validate().map_err(service_output_invalid)?;
        Ok(snapshot)
    }

    /// Reads bounded lightweight quota snapshots for permitted harness
    /// instances, optionally filtered to one driver family.
    ///
    /// Authorizes scope-level listing (`instance_id = None`) first, then
    /// filters every returned snapshot through the access policy with
    /// `Some(&instance_id)` and drops denied rows before validation.
    async fn ai_harness_quotas(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        driver_kind: Option<String>,
    ) -> async_graphql::Result<Vec<AiHarnessQuotaSnapshot>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let driver_kind = driver_kind
            .map(AiHarnessDriverKind::new)
            .transpose()
            .map_err(extend)?;
        let policy = access_policy(context)?;
        authorize_harness_control_plane_action(
            policy.as_ref(),
            &principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await
        .map_err(extend)?;
        let snapshots = quota_service(context)?
            .quota_snapshots(&principal, scope.clone(), driver_kind.clone())
            .await
            .map_err(extend)?;
        let permitted =
            filter_permitted_quota_snapshots(policy.as_ref(), &principal, &scope, snapshots)
                .await?;
        validate_quota_snapshot_list(&permitted, driver_kind.as_ref())
            .map_err(service_output_invalid)?;
        Ok(permitted)
    }

    /// Computes a lightweight pooled quota view across permitted instances of
    /// one driver family.
    ///
    /// Authorizes scope-level listing (`instance_id = None`) first, then
    /// filters every returned snapshot through the access policy with
    /// `Some(&instance_id)` so only permitted instances are validated and
    /// aggregated into the pooled counts and percentages.
    async fn ai_harness_pooled_quota(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        driver_kind: String,
    ) -> async_graphql::Result<AiHarnessPooledQuotaView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = scope.into();
        let driver_kind = AiHarnessDriverKind::new(driver_kind).map_err(extend)?;
        let policy = access_policy(context)?;
        authorize_harness_control_plane_action(
            policy.as_ref(),
            &principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await
        .map_err(extend)?;
        let snapshots = quota_service(context)?
            .quota_snapshots(&principal, scope.clone(), Some(driver_kind.clone()))
            .await
            .map_err(extend)?;
        let permitted =
            filter_permitted_quota_snapshots(policy.as_ref(), &principal, &scope, snapshots)
                .await?;
        validate_quota_snapshot_list(&permitted, Some(&driver_kind))
            .map_err(service_output_invalid)?;
        pool_harness_quotas(driver_kind, &permitted).map_err(service_output_invalid)
    }
}

/// Composable authenticated GraphQL mutation root for the AI harness control
/// plane.
///
/// Every root field is automatically registered in
/// [`crate::ai_control_plane_root_fields`] and refused to model-invoked tools,
/// and enforces [`AiHarnessControlPlaneAccessPolicy`] from the GraphQL schema
/// context before invoking any host service.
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
        let scope: AiScope = input.scope.into();
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageUsageAccess,
        )
        .await?;
        let updated = discovery_service(context)?
            .set_usage_access(&principal, scope, instance_id, input.usage_access)
            .await
            .map_err(extend)?;
        updated.validate().map_err(service_output_invalid)?;
        Ok(updated)
    }

    /// Triggers a host-reviewed, admin-authorized harness self-update.
    async fn apply_ai_harness_update(
        &self,
        context: &Context<'_>,
        input: ApplyAiHarnessUpdateInput,
    ) -> async_graphql::Result<AiHarnessUpdateOutcome> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = input.scope.into();
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ApplyUpdate,
        )
        .await?;
        let outcome = maintenance_service(context)?
            .apply_update(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        outcome.validate().map_err(service_output_invalid)?;
        Ok(outcome)
    }

    /// Starts a redacted interactive authentication flow for one harness instance.
    async fn start_ai_harness_auth_flow(
        &self,
        context: &Context<'_>,
        input: StartAiHarnessAuthFlowInput,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = input.scope.into();
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        let state = account_service(context)?
            .start_auth_flow(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        state.validate().map_err(service_output_invalid)?;
        Ok(state.to_view())
    }

    /// Completes a browser auth flow using a write-only callback payload.
    async fn submit_ai_harness_auth_callback(
        &self,
        context: &Context<'_>,
        input: SubmitAiHarnessAuthCallbackInput,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = input.scope.into();
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        let submission = AiHarnessAuthCallbackSubmission::new(
            input.flow_id,
            SecretString::from(input.callback_payload),
        )
        .map_err(extend)?;
        let state = account_service(context)?
            .submit_auth_callback(&principal, scope, instance_id, submission)
            .await
            .map_err(extend)?;
        state.validate().map_err(service_output_invalid)?;
        Ok(state.to_view())
    }

    /// Submits write-only credentials for an active harness authentication flow.
    async fn submit_ai_harness_auth_credentials(
        &self,
        context: &Context<'_>,
        input: SubmitAiHarnessAuthCredentialsInput,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = input.scope.into();
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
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
            .submit_auth_credentials(&principal, scope, instance_id, input.flow_id, entries)
            .await
            .map_err(extend)?;
        state.validate().map_err(service_output_invalid)?;
        Ok(state.to_view())
    }

    /// Cancels an active harness authentication flow.
    async fn cancel_ai_harness_auth_flow(
        &self,
        context: &Context<'_>,
        input: CancelAiHarnessAuthFlowInput,
    ) -> async_graphql::Result<AiHarnessAuthFlowStateView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = input.scope.into();
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        if let Some(flow_id) = &input.flow_id {
            validate_identifier(flow_id, "auth flow id").map_err(extend)?;
        }
        let state = account_service(context)?
            .cancel_auth_flow(&principal, scope, instance_id, input.flow_id)
            .await
            .map_err(extend)?;
        state.validate().map_err(service_output_invalid)?;
        Ok(state.to_view())
    }

    /// Signs out a harness instance and clears external credentials.
    async fn sign_out_ai_harness_account(
        &self,
        context: &Context<'_>,
        input: SignOutAiHarnessAccountInput,
    ) -> async_graphql::Result<AiHarnessAccountStatusView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let scope: AiScope = input.scope.into();
        let instance_id = AiHarnessInstanceId::new(input.instance_id).map_err(extend)?;
        authorize(
            context,
            &principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        let status = account_service(context)?
            .sign_out(&principal, scope, instance_id)
            .await
            .map_err(extend)?;
        status.validate().map_err(service_output_invalid)?;
        Ok(status)
    }
}

fn access_policy(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiHarnessControlPlaneAccessPolicy>> {
    context
        .data_opt::<Arc<dyn AiHarnessControlPlaneAccessPolicy>>()
        .cloned()
        .ok_or_else(|| AiError::Forbidden.extend())
}

async fn authorize(
    context: &Context<'_>,
    principal: &AuthPrincipal,
    scope: &AiScope,
    instance_id: Option<&AiHarnessInstanceId>,
    action: AiHarnessControlPlaneAction,
) -> async_graphql::Result<()> {
    let policy = access_policy(context)?;
    authorize_harness_control_plane_action(policy.as_ref(), principal, scope, instance_id, action)
        .await
        .map_err(extend)
}

async fn filter_permitted_quota_snapshots(
    policy: &dyn AiHarnessControlPlaneAccessPolicy,
    principal: &AuthPrincipal,
    scope: &AiScope,
    snapshots: Vec<AiHarnessQuotaSnapshot>,
) -> async_graphql::Result<Vec<AiHarnessQuotaSnapshot>> {
    if snapshots.len() > MAX_AI_HARNESS_INSTANCES {
        return Err(AiError::InvalidConfiguration(
            "AI harness quota service returned an unbounded snapshot list".to_owned(),
        )
        .extend());
    }
    let mut permitted = Vec::with_capacity(snapshots.len());
    for snapshot in snapshots {
        let instance_id =
            AiHarnessInstanceId::new(&snapshot.instance_id).map_err(service_output_invalid)?;
        if policy
            .can_access_harness(
                principal,
                scope,
                Some(&instance_id),
                AiHarnessControlPlaneAction::ReadQuota,
            )
            .await
        {
            permitted.push(snapshot);
        }
    }
    Ok(permitted)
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

fn service_output_invalid(error: AiError) -> async_graphql::Error {
    match error {
        AiError::InvalidConfiguration(message) => AiError::InvalidConfiguration(message).extend(),
        other => AiError::InvalidConfiguration(format!(
            "AI harness control-plane service returned invalid data: {other}"
        ))
        .extend(),
    }
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
