use std::collections::BTreeSet;

use async_graphql::{Context, ErrorExtensions, Object};
use secrecy::SecretString;

use crate::{AiError, AiScope};

#[cfg(doc)]
use super::super::AiHarnessControlPlaneAccessPolicy;
use super::super::{
    AiHarnessAccountStatusView, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry,
    AiHarnessAuthFlowStateView, AiHarnessControlPlaneAction, AiHarnessInstanceId,
    AiHarnessUpdateOutcome, AiInstalledHarnessView, MAX_AI_HARNESS_CREDENTIAL_FIELDS,
    validate_identifier,
};
use super::context::{
    account_service, authorize, discovery_service, extend, maintenance_service,
    service_output_invalid,
};
use super::inputs::{
    ApplyAiHarnessUpdateInput, CancelAiHarnessAuthFlowInput, SetAiHarnessUsageAccessInput,
    SignOutAiHarnessAccountInput, StartAiHarnessAuthFlowInput, SubmitAiHarnessAuthCallbackInput,
    SubmitAiHarnessAuthCredentialsInput,
};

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
