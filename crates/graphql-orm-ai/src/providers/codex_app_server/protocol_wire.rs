//! Wire-protocol types, envelopes, outbound builders, validation, and echo
//! projection for [`super::protocol_actor::AiCodexAppServerProtocolActor`].

mod envelopes;
mod inbound;
mod lifecycle;
mod outbound;
mod projection;
mod validation;

pub use inbound::AiCodexAppServerInbound;

pub(super) use envelopes::{
    CodexAppServerNotificationEnvelope, DeprecationNoticeParams, DisabledRemoteControlStatusParams,
    ReadStateChangedEnvelope, RuntimeWarningParams, UnreadPosition, validate_thread_token_usage,
};
pub(super) use lifecycle::{
    ClientMethod, ThreadAbsenceScanState, ThreadLifecycleOperation, ThreadLifecyclePhase,
    client_method_name,
};
pub(super) use outbound::{
    closed_thread_config, developer_instructions_with_web_search_limit,
    initialization_capabilities, write_turn_frame,
};
pub(super) use projection::{project_thread_echoes, project_turn_echoes, project_user_message};
pub(super) use validation::{
    allowed_notification, direct_reference, nested_reference, opaque_reference_fingerprint,
    validate_allowed_notification, validate_item_timing, validate_optional_reference,
};
