//! In-flight provider-native dynamic application tool execution and responder.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;

use super::result::{AiProviderCallResult, AiProviderToolCall};
use super::usage::AiProviderBuiltinUsage;
use crate::orm_support::heap_future;
use crate::{
    AiBudgetAmounts, AiBudgetReservationId, AiEgressManifest, AiError,
    AiPersistedApplicationToolCall, AiRunLease, AiRuntime, ModelInputBlock, ModelRequest,
    ProviderDynamicToolCall, ProviderDynamicToolResponder, ProviderDynamicToolResult,
    ProviderError, ProviderKind, classify_safe_application_tool_error,
};

/// Durable callback outcome for an explicitly classified native turn.
///
/// A runtime control receipt states that no domain effect occurred and is never
/// interchangeable with a completed application result or an approval grant.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum AiProviderDynamicToolOutcome {
    /// Ordinary protected resolver result or a durable safe application failure.
    Application(Box<AiPersistedApplicationToolCall>),
    /// Exact protected and egress-authorized runtime no-effect reply.
    NativeControl(Box<crate::AiNativeToolControlReceipt>),
}

impl AiProviderDynamicToolOutcome {
    pub(super) fn lease(&self) -> &AiRunLease {
        match self {
            Self::Application(result) => result.lease(),
            Self::NativeControl(receipt) => receipt.lease(),
        }
    }

    pub(super) fn model_input(&self) -> Option<&ModelInputBlock> {
        match self {
            Self::Application(result) => result.model_input(),
            Self::NativeControl(receipt) => Some(receipt.model_input()),
        }
    }
}

/// Coordinator-owned execution boundary for one provider-native in-flight
/// application-tool request.
///
/// Implementations must apply the same current rule, cancellation, registered
/// tool, resolver, disclosure, egress, and durable fencing checks as the
/// ordinary completed-turn tool loop. The provider adapter receives only the
/// authorized model input from the persisted application result or, with
/// explicit classified-native opt-in, an opaque framework control receipt.
/// A control receipt reports that the requested effect was not executed.
#[async_trait]
pub trait AiProviderDynamicToolExecution: Send + Sync {
    /// Owning retained result service for typed images and fresh source policy. The compatibility
    /// default prevents required-media effects before execution; this service never reruns effects.
    fn tool_result_source_service(&self) -> Option<&crate::OrmAiApplicationToolCallService> {
        None
    }
    /// Executes one exact normalized call from a still-active provider turn.
    ///
    /// # Errors
    ///
    /// Returns a safe library error for stale authority, cancellation,
    /// execution, disclosure, egress, budget, or persistence failure.
    async fn execute_dynamic_tool(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        tool_call_index: usize,
    ) -> Result<AiPersistedApplicationToolCall, AiError>;

    /// Accounts for an admitted callback that will not enter execution, then
    /// persists its deterministic failure. Implementations must apply current
    /// rules, cancellation and per-run tool accounting before persistence.
    ///
    /// # Errors
    /// Returns a safe error for stale authority, budget, cancellation or failed persistence.
    async fn persist_unexecuted_dynamic_failure(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        index: usize,
        code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.persist_dynamic_failure(lease, result, index, code)
            .await
    }

    /// Executes one callback with an explicit domain-result or no-effect control outcome.
    ///
    /// Existing implementations retain their ordinary application-result path.
    /// Control receipts are accepted only by explicitly classified native plans.
    ///
    /// # Errors
    ///
    /// Returns the same safe errors as ordinary dynamic execution; uncertain
    /// consequential outcomes must never be converted into retryable failures.
    async fn execute_dynamic_outcome(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        tool_call_index: usize,
    ) -> Result<AiProviderDynamicToolOutcome, AiError> {
        self.execute_dynamic_tool(lease, provider_result, tool_call_index)
            .await
            .map(|result| AiProviderDynamicToolOutcome::Application(Box::new(result)))
    }

    /// Latest durable fence after a failed multi-stage callback, if preparation advanced it.
    ///
    /// This carries no result or retry authority. The responder uses it only to close the owner safely.
    async fn failed_callback_lease(&self) -> Option<AiRunLease> {
        None
    }

    /// Persists a deterministic failure for the exact normalized call through
    /// the same durable broker used by ordinary completed-turn execution.
    async fn persist_dynamic_failure(
        &self,
        _lease: &AiRunLease,
        _provider_result: &AiProviderCallResult,
        _tool_call_index: usize,
        _code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        Err(AiError::InvalidConfiguration(
            "durable dynamic-tool failures are not implemented".to_owned(),
        ))
    }
}

pub(super) struct DynamicToolResponder {
    pub(super) runtime: Arc<AiRuntime>,
    pub(super) maximum_image_units: u64,
    pub(super) allocated_image_units: Mutex<u64>,
    pub(super) allocated_image_bytes: Mutex<u64>,
    pub(super) disclosed_image_units: Mutex<u64>,
    pub(super) lease: Arc<Mutex<AiRunLease>>,
    pub(super) execution: Arc<dyn AiProviderDynamicToolExecution>,
    pub(super) session_id: crate::AiSessionId,
    pub(super) run_id: crate::AiRunId,
    pub(super) attempt_id: uuid::Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_kind: ProviderKind,
    pub(super) provider_model: String,
    pub(super) budget_reservation_id: AiBudgetReservationId,
    pub(super) previous_response_id: Option<String>,
    pub(super) previous_continuation_reference: Option<String>,
    pub(super) request_snapshot: ModelRequest,
    pub(super) model_inference_manifest: AiEgressManifest,
    pub(super) maximum_tool_calls: usize,
    pub(super) allows_native_control: bool,
    pub(super) provider_session_claim: Option<Arc<Mutex<crate::AiProviderSessionClaim>>>,
    pub(super) callbacks: Mutex<()>,
    pub(super) calls: Mutex<Vec<AiProviderToolCall>>,
    pub(super) results: Mutex<Vec<AiProviderDynamicToolOutcome>>,
    pub(super) schema_rejections: Mutex<BTreeSet<String>>,
}

impl DynamicToolResponder {
    pub(super) async fn results(&self) -> Vec<AiProviderDynamicToolOutcome> {
        self.results.lock().await.clone()
    }

    pub(super) async fn has_persisted_schema_rejection(
        &self,
        call_id: &str,
        tool_id: &str,
        arguments: &serde_json::Value,
    ) -> bool {
        if !self.schema_rejections.lock().await.contains(call_id) {
            return false;
        }
        self.calls.lock().await.iter().any(|call| {
            call.call_id() == call_id
                && call.tool_id().as_str() == tool_id
                && call.arguments() == arguments
        })
    }

    async fn retain_failed_callback_lease(
        &self,
        lease: &mut AiRunLease,
    ) -> Result<(), ProviderError> {
        if let Some(renewed) = self.execution.failed_callback_lease().await {
            if renewed.run_id() != lease.run_id()
                || renewed.session_id() != lease.session_id()
                || renewed.attempt_id() != lease.attempt_id()
                || renewed.lease_generation() != lease.lease_generation()
                || renewed.worker_id() != lease.worker_id()
            {
                return Err(ProviderError::Rejected);
            }
            *lease = renewed;
        }
        Ok(())
    }
}

#[async_trait]
impl ProviderDynamicToolResponder for DynamicToolResponder {
    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        let tool_id = crate::AiToolId::parse(call.tool_id().to_owned())
            .map_err(|_| ProviderError::Rejected)?;
        heap_future(|| {
            self.respond_normalized(
                call.response_id().to_owned(),
                AiProviderToolCall {
                    call_id: call.call_id().to_owned(),
                    tool_id,
                    provider_name: call.provider_name().to_owned(),
                    tool_fingerprint: call.tool_fingerprint().to_owned(),
                    arguments: call.arguments().clone(),
                },
                false,
            )
        })
        .await
    }

    async fn authorize_delivery(
        &self,
        result: &ProviderDynamicToolResult,
    ) -> Result<(), ProviderError> {
        let _callback = self.callbacks.lock().await;
        let lease = self.lease.lock().await;
        let results = self.results.lock().await;
        let matches = results.iter().filter(|saved| matches!(saved.model_input(), Some(ModelInputBlock::ToolResult { call_id, tool_id, output }) if call_id == result.call_id() && tool_id == result.tool_id() && output == result.output())).collect::<Vec<_>>();
        let [saved] = matches.as_slice() else {
            return Err(ProviderError::Rejected);
        };
        let AiProviderDynamicToolOutcome::Application(application) = saved else {
            if result.images().is_empty() {
                return Ok(());
            }
            return Err(ProviderError::Rejected);
        };
        let manifest = application
            .egress_manifest()
            .ok_or(ProviderError::Rejected)?;
        let service = self.execution.tool_result_source_service();
        if let Some(service) = service {
            if !std::ptr::eq(self.runtime.as_ref(), service.runtime()) {
                return Err(ProviderError::Rejected);
            }
            service
                .validate_delivery_fence(&lease)
                .await
                .map_err(|_| ProviderError::Rejected)?;
            if manifest
                .sources
                .iter()
                .any(|source| source.reference.starts_with("v2:"))
            {
                let images = service
                    .authorize_tool_images(&lease, application.id(), manifest)
                    .await
                    .map_err(|_| ProviderError::Rejected)?;
                if images.len() != result.images().len()
                    || images.iter().zip(result.images()).any(|(fresh, prior)| {
                        fresh.reference() != prior.reference()
                            || fresh.resource() != prior.resource()
                            || fresh.bytes() != prior.bytes()
                    })
                {
                    return Err(ProviderError::Rejected);
                }
            } else if !result.images().is_empty() {
                return Err(ProviderError::Rejected);
            }
        } else if !result.images().is_empty() {
            return Err(ProviderError::Rejected);
        }
        if !manifest
            .sources
            .iter()
            .any(|source| source.reference.starts_with("v2:"))
        {
            self.runtime
                .authorize_egress(lease.principal_reference(), manifest)
                .await
                .map_err(|_| ProviderError::Rejected)?
                .authorize(manifest)
                .map_err(|_| ProviderError::Rejected)?;
        }
        Ok(())
    }

    async fn reject_invalid_arguments(
        &self,
        call: crate::ProviderInvalidDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        self.respond_normalized(
            call.response_id().to_owned(),
            AiProviderToolCall {
                call_id: call.call_id().to_owned(),
                tool_id: crate::AiToolId::parse(call.tool_id().to_owned())
                    .map_err(|_| ProviderError::Rejected)?,
                provider_name: call.provider_name().to_owned(),
                tool_fingerprint: call.tool_fingerprint().to_owned(),
                arguments: call.rejected_arguments().clone(),
            },
            true,
        )
        .await
    }
}

impl DynamicToolResponder {
    async fn respond_normalized(
        &self,
        response_id: String,
        call: AiProviderToolCall,
        rejected_arguments: bool,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        // Preserve provider arrival order through admission, execution and
        // persistence even when an adapter offers concurrent callbacks.
        let _callback_order = self.callbacks.lock().await;
        let _definition = self
            .request_snapshot
            .tools
            .iter()
            .find(|definition| definition.tool_id == call.tool_id().as_str())
            .filter(|definition| {
                definition.provider_name == call.provider_name()
                    && definition.fingerprint == call.tool_fingerprint()
            })
            .ok_or(ProviderError::Rejected)?;
        let media_limits = self
            .runtime
            .tool_catalog()
            .descriptor(call.tool_id())
            .filter(|descriptor| descriptor.fingerprint == call.tool_fingerprint())
            .and_then(|descriptor| descriptor.result_media.as_ref())
            .map(|policy| policy.limits());
        let media_ceiling = media_limits.map_or(0, |limits| u64::from(limits.maximum_images()));
        let media_byte_ceiling = media_limits.map_or(0, |limits| limits.maximum_raw_bytes());
        // Reserve from the existing atomic uncertain turn reservation before any effect. Ordered
        // callbacks share one ceiling; duplicate call identities below never allocate twice.
        let (tool_call_index, tool_calls) = {
            let mut calls = self.calls.lock().await;
            if calls
                .iter()
                .any(|existing| existing.call_id() == call.call_id())
                || calls.len() >= self.maximum_tool_calls
            {
                return Err(ProviderError::Rejected);
            }
            calls.push(call.clone());
            (calls.len() - 1, calls.clone())
        };
        // Keep the exact lease snapshot locked across execution. The
        // coordinator heartbeat shares this mutex, so it cannot advance the
        // durable run row while the ordinary tool service is using an older
        // row-version/fence snapshot.
        let mut lease = self.lease.lock().await;
        let provisional = AiProviderCallResult {
            session_id: self.session_id,
            run_id: self.run_id,
            attempt_id: self.attempt_id,
            lease_generation: self.lease_generation,
            provider_kind: self.provider_kind.clone(),
            provider_model: self.provider_model.clone(),
            events: Vec::new(),
            usage: AiBudgetAmounts::default(),
            cached_input_tokens: 0,
            builtin_usage: AiProviderBuiltinUsage::default(),
            provider_response_id: Some(response_id),
            budget_reservation_id: self.budget_reservation_id,
            previous_response_id: self.previous_response_id.clone(),
            previous_continuation_reference: self.previous_continuation_reference.clone(),
            tool_calls,
            request_snapshot: self.request_snapshot.clone(),
            model_inference_manifest: self.model_inference_manifest.clone(),
            replay_tool_transfers: Vec::new(),
            interactive_tool_results: Vec::new(),
            native_control_receipts: Vec::new(),
            provider_session_claim: match &self.provider_session_claim {
                Some(claim) => Some(claim.lock().await.clone()),
                None => None,
            },
            static_offering_reset_receipt: None,
            provider_retains_responses: false,
        };
        let requires_source = self
            .runtime
            .tool_catalog()
            .descriptor(call.tool_id())
            .is_some_and(|descriptor| {
                descriptor.result_media.is_some()
                    || descriptor.maximum_classification >= crate::DataClassification::Restricted
            });
        // Reserve the final admitted callback for a durable no-execution
        // response. Do not reinterpret a failed persistence attempt as a
        // second failure result: its original outcome may be uncertain.
        let failure = if tool_call_index + 1 == self.maximum_tool_calls {
            Some(crate::AiApplicationToolFailureCode::ToolCallLimitReached)
        } else {
            rejected_arguments.then_some(crate::AiApplicationToolFailureCode::InvalidArguments)
        };
        if failure.is_none()
            && requires_source
            && !self
                .execution
                .tool_result_source_service()
                .is_some_and(|service| std::ptr::eq(self.runtime.as_ref(), service.runtime()))
        {
            return Err(ProviderError::Rejected);
        }
        if failure.is_none() && media_ceiling > 0 {
            if !self
                .execution
                .tool_result_source_service()
                .is_some_and(|service| std::ptr::eq(self.runtime.as_ref(), service.runtime()))
            {
                return Err(ProviderError::Rejected);
            }
            let mut allocated = self.allocated_image_units.lock().await;
            let next = allocated
                .checked_add(media_ceiling)
                .ok_or(ProviderError::BudgetDenied)?;
            if next > self.maximum_image_units {
                return Err(ProviderError::BudgetDenied);
            }
            let mut allocated_bytes = self.allocated_image_bytes.lock().await;
            let next_bytes = allocated_bytes
                .checked_add(media_byte_ceiling)
                .ok_or(ProviderError::BudgetDenied)?;
            if next_bytes > 16 * 1024 * 1024 {
                return Err(ProviderError::BudgetDenied);
            }
            *allocated = next;
            *allocated_bytes = next_bytes;
        }
        let persisted = if let Some(code) = failure {
            let persisted = crate::orm_support::heap_future(|| {
                self.execution.persist_unexecuted_dynamic_failure(
                    &lease,
                    &provisional,
                    tool_call_index,
                    code,
                )
            })
            .await;
            match persisted {
                Ok(persisted) => AiProviderDynamicToolOutcome::Application(Box::new(persisted)),
                Err(_) => {
                    crate::orm_support::heap_future(|| {
                        self.retain_failed_callback_lease(&mut lease)
                    })
                    .await?;
                    return Err(ProviderError::Rejected);
                }
            }
        } else {
            match crate::orm_support::heap_future(|| {
                self.execution
                    .execute_dynamic_outcome(&lease, &provisional, tool_call_index)
            })
            .await
            {
                Ok(persisted) => persisted,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.retain_failed_callback_lease(&mut lease)
                    })
                    .await?;
                    let Some(code) = classify_safe_application_tool_error(&error) else {
                        return Err(ProviderError::Rejected);
                    };
                    let persisted = crate::orm_support::heap_future(|| {
                        self.execution.persist_dynamic_failure(
                            &lease,
                            &provisional,
                            tool_call_index,
                            code,
                        )
                    })
                    .await;
                    match persisted {
                        Ok(persisted) => {
                            AiProviderDynamicToolOutcome::Application(Box::new(persisted))
                        }
                        Err(_) => {
                            crate::orm_support::heap_future(|| {
                                self.retain_failed_callback_lease(&mut lease)
                            })
                            .await?;
                            return Err(ProviderError::Rejected);
                        }
                    }
                }
            }
        };
        // Persistence may advance the run even when egress denies the result.
        // Retain that fence before rejecting disclosure so recovery can finish.
        *lease = persisted.lease().clone();
        if matches!(&persisted, AiProviderDynamicToolOutcome::NativeControl(_))
            && (!self.allows_native_control || self.provider_session_claim.is_none())
        {
            return Err(ProviderError::Rejected);
        }
        let output = match persisted.model_input() {
            Some(ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            }) if call_id == call.call_id() && tool_id == call.tool_id().as_str() => output.clone(),
            _ => return Err(ProviderError::Rejected),
        };
        let application_result = matches!(&persisted, AiProviderDynamicToolOutcome::Application(_));
        let images = if media_ceiling > 0 && failure.is_none() && application_result {
            let AiProviderDynamicToolOutcome::Application(application) = &persisted else {
                unreachable!()
            };
            self.execution
                .tool_result_source_service()
                .ok_or(ProviderError::Rejected)?
                .authorize_tool_images(
                    &lease,
                    application.id(),
                    application
                        .egress_manifest()
                        .ok_or(ProviderError::Rejected)?,
                )
                .await
                .map_err(|_| ProviderError::Rejected)?
        } else {
            Vec::new()
        };
        let actual_bytes = images
            .iter()
            .try_fold(0_u64, |sum, image| sum.checked_add(image.byte_count()))
            .ok_or(ProviderError::BudgetDenied)?;
        if actual_bytes > media_byte_ceiling {
            return Err(ProviderError::BudgetDenied);
        }
        let actual_images = u64::try_from(images.len()).map_err(|_| ProviderError::Rejected)?;
        if actual_images > media_ceiling {
            return Err(ProviderError::BudgetDenied);
        }
        // Capacity unused by an actual completed no-image result can be allocated to another
        // callback; ambiguous errors never reach this release and remain reserved/uncertain.
        if media_ceiling > 0 && failure.is_none() {
            let mut allocated = self.allocated_image_units.lock().await;
            *allocated = allocated
                .checked_sub(media_ceiling - actual_images)
                .ok_or(ProviderError::BudgetDenied)?;
            let mut allocated_bytes = self.allocated_image_bytes.lock().await;
            *allocated_bytes = allocated_bytes
                .checked_sub(media_byte_ceiling - actual_bytes)
                .ok_or(ProviderError::BudgetDenied)?;
            let mut disclosed = self.disclosed_image_units.lock().await;
            *disclosed = disclosed
                .checked_add(actual_images)
                .ok_or(ProviderError::BudgetDenied)?;
        }
        drop(lease);
        self.results.lock().await.push(persisted);
        if rejected_arguments {
            self.schema_rejections
                .lock()
                .await
                .insert(call.call_id().to_owned());
        }
        ProviderDynamicToolResult::persisted(
            call.call_id,
            call.tool_id.as_str().to_owned(),
            output,
        )?
        .with_images(images)
        .map(|result| {
            result
                .require_source_delivery(requires_source && failure.is_none() && application_result)
        })
    }
}
