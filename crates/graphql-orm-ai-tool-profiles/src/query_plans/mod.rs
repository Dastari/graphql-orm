//! Automatic, closed query capabilities compiled from canonical semantics.
//!
//! A capability is discovery metadata, not authority. Model input is a finite
//! typed plan; this module validates it and emits one exact server-owned
//! GraphQL document, variables object, disclosure schema, and drift binding.

mod aggregate;
mod capability_compile;
mod changed_where;
mod compile;
mod diagnostics;
mod finished_schema;
mod generated_shapes;
mod input_ownership;
mod mutation;
mod options;
mod query;
mod schema;
mod subscription;
mod support;
#[cfg(test)]
mod tests;

pub use diagnostics::{
    AiGraphqlCapabilityDiagnostic, AiGraphqlCapabilityExclusion, AiGraphqlCapabilityExclusionReason,
};
pub use mutation::{
    AiCompiledGraphqlMutation, AiGraphqlMutationCapability, AiGraphqlMutationCapabilityCatalog,
};
pub use options::{
    AiCustomInputDisclosure, AiCustomInputFieldCoordinate, AiCustomOperationCoordinate,
    AiGraphqlQueryCapabilityLimits, AiGraphqlQueryCapabilityOptions,
};
pub use query::{
    AiCompactGraphqlQueryPlan, AiCompiledGraphqlQuery, AiGraphqlQueryCapability,
    AiGraphqlQueryCapabilityCatalog, AiGraphqlQueryPageInfo, AiGraphqlQueryPlan,
    AiGraphqlQueryPlanCorrection, AiGraphqlQueryPlanFailureCode, AiGraphqlRelationshipQueryPlan,
    AiGraphqlResultRecordCostEstimate,
};
pub use subscription::{
    AiCompactGraphqlSubscriptionPlan, AiCompiledGraphqlSubscription,
    AiGraphqlSubscriptionCapability, AiGraphqlSubscriptionCapabilityCatalog,
    AiGraphqlSubscriptionCapabilityLimits, AiGraphqlSubscriptionCondition,
    AiGraphqlSubscriptionPlan,
};

#[allow(unused_imports)]
use aggregate::*;
#[allow(unused_imports)]
use capability_compile::*;
#[allow(unused_imports)]
use changed_where::ChangedWhere;
#[allow(unused_imports)]
use compile::*;
#[allow(unused_imports)]
use diagnostics::*;
#[allow(unused_imports)]
use finished_schema::*;
#[allow(unused_imports)]
use generated_shapes::*;
#[allow(unused_imports)]
use input_ownership::*;
#[allow(unused_imports)]
use options::*;
#[allow(unused_imports)]
use query::*;
#[allow(unused_imports)]
use schema::*;
#[allow(unused_imports)]
use support::*;

/// Current automatic query-capability contract version.
pub const AI_GRAPHQL_QUERY_CAPABILITY_VERSION: u16 = 3;

/// Current classified mutation-capability contract version.
pub const AI_GRAPHQL_MUTATION_CAPABILITY_VERSION: u16 = 1;

/// Current bounded subscription-capability contract version.
pub const AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION: u16 = 1;

/// Maximum bytes of a resolver keyset cursor a continued page carries.
///
/// A longer end cursor ends the continuation: the page is still returned,
/// but no later page can be requested from it.
pub const AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES: usize = 1_024;

/// Maximum scalar argument leaves in one fixed-broker execute argument list.
pub const AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES: usize = 64;

const JSON_SCHEMA_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";
const MAXIMUM_DESCRIPTION_BYTES: usize = 1_024;
const MAXIMUM_PROVIDER_SCHEMA_BYTES: usize = 1024 * 1024;

#[cfg(test)]
thread_local! {
    static PROVIDER_SCHEMA_BYTES_OVERRIDE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Fixed provider-contract ceiling for one compact capability schema.
fn maximum_provider_schema_bytes() -> usize {
    #[cfg(test)]
    if let Some(maximum) = PROVIDER_SCHEMA_BYTES_OVERRIDE.with(std::cell::Cell::get) {
        return maximum;
    }
    MAXIMUM_PROVIDER_SCHEMA_BYTES
}
// Per opaque JSON scalar, including its root container/null/scalar node.
const MAXIMUM_JSON_SCALAR_BYTES: usize = 65_536;
const MAXIMUM_JSON_SCALAR_NODES: usize = 4_096;
