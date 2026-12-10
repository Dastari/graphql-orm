use super::super::constants::MAXIMUM_FRAME_BYTES;
use super::AiCodexAppServerProvider;
use crate::ProviderCapabilities;

impl AiCodexAppServerProvider {
    pub(super) fn supports_tool_result_images_inner(&self) -> bool {
        self.registration.experimental_dynamic_tools()
            && self.registration.guarded_tool_result_source_delivery
            && self.pool.supports_tool_result_source_delivery()
            && self
                .pool
                .supports_launch_profile(self.registration.launch_profile())
    }

    pub(super) fn supports_tool_result_source_delivery_inner(&self) -> bool {
        self.registration.experimental_dynamic_tools()
            && self.registration.guarded_tool_result_source_delivery
            && self.pool.supports_tool_result_source_delivery()
            && self
                .pool
                .supports_launch_profile(self.registration.launch_profile())
    }

    pub(super) fn supports_tool_result_image_policy_inner(
        &self,
        descriptor: &crate::AiToolDescriptor,
    ) -> bool {
        let Some(policy) = &descriptor.result_media else {
            return true;
        };
        let wire = policy
            .limits()
            .maximum_raw_bytes()
            .div_ceil(3)
            .checked_mul(4)
            .and_then(|bytes| bytes.checked_add(descriptor.maximum_result_bytes))
            .and_then(|bytes| {
                bytes.checked_add(u64::from(policy.limits().maximum_images()) * 1024 + 1024)
            });
        self.supports_tool_result_images_inner()
            && wire.is_some_and(|bytes| bytes <= MAXIMUM_FRAME_BYTES as u64)
    }

    pub(super) fn capabilities_inner(&self) -> ProviderCapabilities {
        let dynamic_tools_available = self.registration.experimental_dynamic_tools()
            && self
                .pool
                .supports_launch_profile(self.registration.launch_profile());
        ProviderCapabilities {
            capability_delivery_modes: if dynamic_tools_available {
                [
                    crate::AiCapabilityDeliveryMode::ProviderDeferred,
                    crate::AiCapabilityDeliveryMode::FixedBroker,
                ]
                .into_iter()
                .collect()
            } else {
                Default::default()
            },
            streaming: true,
            custom_tools: dynamic_tools_available,
            web_search: self.registration.launch_profile().web_search_enabled()
                && self
                    .pool
                    .supports_launch_profile(self.registration.launch_profile()),
            provider_retained_continuation: true,
            image_input: self.supports_tool_result_images_inner(),
            local: true,
            reasoning_effort_profiles: self
                .registration
                .reasoning_effort_profile()
                .cloned()
                .into_iter()
                .collect(),
            ..ProviderCapabilities::default()
        }
    }
}
