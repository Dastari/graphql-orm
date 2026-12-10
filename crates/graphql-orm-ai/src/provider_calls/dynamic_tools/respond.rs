//! Ordered admission, media-capacity reservation, execution, and result persistence.

use super::super::result::{AiProviderCallResult, AiProviderToolCall};
use super::super::usage::AiProviderBuiltinUsage;
use super::execution::AiProviderDynamicToolOutcome;
use super::responder::DynamicToolResponder;
use crate::{
    AiBudgetAmounts, ModelInputBlock, ProviderDynamicToolResult, ProviderError,
    classify_safe_application_tool_error,
};

impl DynamicToolResponder {
    pub(super) async fn respond_normalized(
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
