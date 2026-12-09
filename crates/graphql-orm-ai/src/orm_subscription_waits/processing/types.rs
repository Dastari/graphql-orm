use agql_auth::PrincipalReference;
use uuid::Uuid;

use crate::persistence::AiSubscriptionWaiterRecord;
use crate::{
    AiDisclosureSchema, AiEgressManifest, AiGraphqlSubscriptionCondition, AiRuleRunUsage,
    AiSubscriptionReplayPosition, AiToolDescriptor, AiToolResultEgressRoute, ModelContinuation,
    ToolGraphqlRequest,
};

pub(in crate::orm_subscription_waits) struct OpenedWait {
    pub(in crate::orm_subscription_waits) waiter: AiSubscriptionWaiterRecord,
    pub(in crate::orm_subscription_waits) principal_reference: PrincipalReference,
    pub(in crate::orm_subscription_waits) descriptor: AiToolDescriptor,
    pub(in crate::orm_subscription_waits) disclosure_schema: AiDisclosureSchema,
    pub(in crate::orm_subscription_waits) condition: Option<AiGraphqlSubscriptionCondition>,
    pub(in crate::orm_subscription_waits) request: ToolGraphqlRequest,
    pub(in crate::orm_subscription_waits) route: AiToolResultEgressRoute,
    pub(in crate::orm_subscription_waits) continuation: ModelContinuation,
    pub(in crate::orm_subscription_waits) replay_transfers: Vec<AiEgressManifest>,
    pub(in crate::orm_subscription_waits) provider_kind: String,
    pub(in crate::orm_subscription_waits) provider_model: String,
    pub(in crate::orm_subscription_waits) budget_reservation_id: Uuid,
    pub(in crate::orm_subscription_waits) provider_call_id: String,
    pub(in crate::orm_subscription_waits) tool_id: String,
    pub(in crate::orm_subscription_waits) rule_fingerprint: String,
    pub(in crate::orm_subscription_waits) rule_usage: AiRuleRunUsage,
    pub(in crate::orm_subscription_waits) provider_turns: u32,
    pub(in crate::orm_subscription_waits) total_tool_calls: u32,
    pub(in crate::orm_subscription_waits) position: AiSubscriptionReplayPosition,
}
