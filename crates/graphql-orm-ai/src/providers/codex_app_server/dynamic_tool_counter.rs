//! In-flight accounting for coordinator-owned dynamic tool calls.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;

use super::run_pool::RunEntry;
use crate::{ProviderDynamicToolCall, ProviderDynamicToolResponder, ProviderError};

/// Counts coordinator-owned dynamic tool calls for one exact run process.
///
/// The wrapper adds no authority: it forwards the exact call to the
/// coordinator responder and returns its exact result. It exists only so the
/// adapter can prove, at interrupt time, that the interrupted turn has no
/// unresolved dynamic tool call and did not dispatch one after interruption
/// began.
pub(super) struct DynamicToolCallCounter {
    entry: Arc<RunEntry>,
    inner: Arc<dyn ProviderDynamicToolResponder>,
}

/// Decrements the in-flight counter even when the responder future is dropped
/// by interruption or task cancellation.
struct DynamicToolCallInFlightGuard {
    entry: Arc<RunEntry>,
}

impl Drop for DynamicToolCallInFlightGuard {
    fn drop(&mut self) {
        self.entry
            .dynamic_tool_calls_in_flight
            .fetch_sub(1, Ordering::SeqCst);
    }
}

impl DynamicToolCallCounter {
    pub(super) fn wrap(
        entry: &Arc<RunEntry>,
        inner: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Arc<dyn ProviderDynamicToolResponder> {
        Arc::new(Self {
            entry: entry.clone(),
            inner,
        })
    }
}

#[async_trait]
impl ProviderDynamicToolResponder for DynamicToolCallCounter {
    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        self.entry
            .dynamic_tool_calls_in_flight
            .fetch_add(1, Ordering::SeqCst);
        let _in_flight = DynamicToolCallInFlightGuard {
            entry: self.entry.clone(),
        };
        if self.entry.interrupt_started.load(Ordering::SeqCst) {
            self.entry
                .dynamic_tool_call_after_interrupt
                .store(true, Ordering::SeqCst);
        }
        self.inner.respond(call).await
    }

    async fn authorize_delivery(
        &self,
        result: &crate::ProviderDynamicToolResult,
    ) -> Result<(), ProviderError> {
        if self.entry.interrupt_started.load(Ordering::SeqCst) {
            return Err(ProviderError::Cancelled);
        }
        self.inner.authorize_delivery(result).await
    }

    async fn reject_invalid_arguments(
        &self,
        call: crate::ProviderInvalidDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        self.entry
            .dynamic_tool_calls_in_flight
            .fetch_add(1, Ordering::SeqCst);
        let _in_flight = DynamicToolCallInFlightGuard {
            entry: self.entry.clone(),
        };
        if self.entry.interrupt_started.load(Ordering::SeqCst) {
            self.entry
                .dynamic_tool_call_after_interrupt
                .store(true, Ordering::SeqCst);
        }
        self.inner.reject_invalid_arguments(call).await
    }
}
