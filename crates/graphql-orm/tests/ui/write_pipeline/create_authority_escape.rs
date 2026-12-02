//! Completing a generated create returns the committed row and database,
//! while the pipeline retains the admission used to dispatch its hooks.
use graphql_orm::graphql::errors::MutationOutcomeTracker;
use graphql_orm::graphql::orm::{GeneratedWriteAuthority, __run_generated_create};
use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(backend = "sqlite", table = "widgets", plural = "Widgets")]
struct Widget {
    #[primary_key]
    #[sortable]
    id: String,
    name: String,
}

async fn extract_authority(
    ctx: &graphql_orm::async_graphql::Context<'_>,
    input: CreateWidgetInput,
) -> graphql_orm::async_graphql::Result<GeneratedWriteAuthority> {
    let tracker = MutationOutcomeTracker::new();
    let (_, _, authority) = __run_generated_create::<Widget, graphql_orm::SqliteBackend>(
        ctx, &[], || input, &tracker,
    )
    .await?;
    Ok(authority)
}

fn main() {}
