//! Completing a generated create keeps its state alive without giving the
//! resolver access to the admission used to dispatch its hooks.
use graphql_orm::__private::write_pipeline::{GeneratedCreate, __run_generated_create};
use graphql_orm::graphql::errors::MutationOutcomeTracker;
use graphql_orm::graphql::orm::{DatabaseRls, Entity, WriteBackend};

async fn extract_authority<T, B>(
    ctx: &graphql_orm::async_graphql::Context<'_>,
    input: T::Input,
) -> graphql_orm::async_graphql::Result<()>
where
    B: WriteBackend,
    T: GeneratedCreate<B>,
    T::Row: DatabaseRls + Entity + serde::Serialize + Clone + Send + Sync + 'static,
{
    let tracker = MutationOutcomeTracker::new();
    let (state, _, _) = __run_generated_create::<T, B>(ctx, &[], || input, &tracker).await?;
    let _authority = state._admission.into_authority();
    Ok(())
}

fn main() {}
