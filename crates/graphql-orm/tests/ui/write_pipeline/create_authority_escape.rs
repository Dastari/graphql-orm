//! Completing a generated create returns the committed row and database,
//! while the pipeline retains the admission used to dispatch its hooks.
use graphql_orm::graphql::errors::MutationOutcomeTracker;
use graphql_orm::graphql::orm::{
    DatabaseRls, Entity, GeneratedCreate, GeneratedWriteAuthority, WriteBackend,
    __run_generated_create,
};

async fn extract_authority<T, B>(
    ctx: &graphql_orm::async_graphql::Context<'_>,
    input: T::Input,
) -> graphql_orm::async_graphql::Result<GeneratedWriteAuthority>
where
    B: WriteBackend,
    T: DatabaseRls
        + Entity
        + GeneratedCreate<Backend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    let tracker = MutationOutcomeTracker::new();
    let (_, _, authority) = __run_generated_create::<T, B>(ctx, &[], || input, &tracker).await?;
    Ok(authority)
}

fn main() {}
