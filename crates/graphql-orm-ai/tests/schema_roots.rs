//! Exercises the public AI roots from a host schema.

#![cfg(feature = "sqlite")]

use graphql_orm::prelude::*;
use graphql_orm_ai::*;

mod host_fixture {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(backend = "sqlite", table = "notes", plural = "Notes")]
    pub struct Note {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
    }
}

use host_fixture::*;

mod full {
    use super::*;

    schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [Note],
        extra_query_types: [
            AiQueryRoot,
            AiApprovalQueryRoot,
            AiAttachmentQueryRoot,
            AiConfigurationQueryRoot,
            AiHarnessQueryRoot,
            AiProposalQueryRoot,
            AiRuleQueryRoot,
            AiSkillQueryRoot,
            AiUsageRollupQueryRoot,
        ],
        extra_mutation_types: [
            AiMutationRoot,
            AiApprovalMutationRoot,
            AiAttachmentMutationRoot,
            AiConfigurationMutationRoot,
            AiHarnessMutationRoot,
            AiProposalMutationRoot,
            AiRuleMutationRoot,
            AiSkillMutationRoot,
        ],
        extra_subscription_types: [AiSubscriptionRoot],
    }
}

mod usage_only {
    use super::*;

    schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [Note],
        extra_query_types: [AiUsageQueryRoot, AiUsageRollupQueryRoot],
    }
}

#[tokio::test]
async fn ai_roots_compose_with_an_ordinary_entity() {
    let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let full = full::schema_builder(db.clone()).finish().sdl();
    let usage_only = usage_only::schema_builder(db).finish().sdl();
    assert!(full.contains("type Note {"));

    #[cfg(not(graphql_case_pascal))]
    let (query, mutation, subscription, usage, harness, usage_rollup, usage_details) = (
        "aiSessions",
        "createAiSession",
        "aiSessionEvents",
        "aiUsage",
        "aiHarnesses",
        "aiUsageRollup",
        "aiUsageDetails",
    );
    #[cfg(graphql_case_pascal)]
    let (query, mutation, subscription, usage, harness, usage_rollup, usage_details) = (
        "AiSessions",
        "CreateAiSession",
        "AiSessionEvents",
        "AiUsage",
        "AiHarnesses",
        "AiUsageRollup",
        "AiUsageDetails",
    );

    for field in [
        query,
        mutation,
        subscription,
        usage,
        harness,
        usage_rollup,
        usage_details,
    ] {
        assert!(full.contains(&format!("\t{field}(")), "{field}");
    }
    for field in [usage, usage_rollup, usage_details] {
        assert!(usage_only.contains(&format!("\t{field}(")), "{field}");
    }
}
