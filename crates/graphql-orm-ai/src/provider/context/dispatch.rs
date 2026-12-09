use std::sync::Arc;

use crate::provider::{AiProvider, ProviderError};

use super::ProviderRequestContext;

impl ProviderRequestContext {
    pub(crate) fn tool_source_delivery_check(
        &self,
    ) -> Option<Arc<crate::provider_calls::ToolSourceDelivery>> {
        self.tool_source_delivery.clone()
    }

    /// Revalidates protected retained sources under the current owning principal/grant/resource
    /// and uncancelled fence after adapter preparation/queueing and immediately before transport.
    /// Ordinary contexts have no additional source allowance or callback. Protected callbacks
    /// are privately derived from actual admitted owner records; JSON/source markers cannot
    /// install them. Adapters must await this along with `validate_request` before each disclosure.
    ///
    /// # Errors
    /// Returns a safe provider error for unavailable/revoked/expired/cancelled source content.
    pub async fn authorize_tool_source_delivery(&self) -> Result<(), ProviderError> {
        if let Some(delivery) = &self.tool_source_delivery {
            delivery.authorize().await?;
        }
        Ok(())
    }

    pub(crate) fn with_tool_source_delivery(
        mut self,
        delivery: Option<Arc<crate::provider_calls::ToolSourceDelivery>>,
    ) -> Self {
        self.tool_source_delivery = delivery;
        self
    }

    pub(crate) fn set_compaction_admission(
        &mut self,
        admission: crate::runtime::CompactionDispatchAdmission,
    ) {
        self.compaction_admitted = true;
        self.compaction_admission = Some(Box::new(admission));
    }

    pub(crate) async fn authorize_runtime_dispatch(
        &mut self,
        provider: &Arc<dyn AiProvider>,
    ) -> Result<(), ProviderError> {
        self.authorize_tool_source_delivery().await?;
        if self.compaction_admitted {
            // Check after all other asynchronous authorization, using the exact adapter
            // that will receive the request. The proof is never handed to the adapter.
            self.compaction_admission
                .take()
                .ok_or(ProviderError::EgressDenied)?
                .verify(provider)
                .await?;
        }
        #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")))]
        let _ = provider;
        Ok(())
    }
}
