//! Completing a generated upsert keeps its state alive without giving the
//! resolver access to the admission used to dispatch its hooks.
use graphql_orm::__private::repository_write::GeneratedUpsertRepository;
use graphql_orm::__private::write_pipeline::{GeneratedUpsert, __run_generated_upsert};
use graphql_orm::graphql::errors::MutationOutcomeTracker;
use graphql_orm::graphql::orm::WriteBackend;

async fn extract_authority<T, B>(
    ctx: &graphql_orm::async_graphql::Context<'_>,
    input: <T::Row as GeneratedUpsertRepository>::CreateInput,
) -> graphql_orm::async_graphql::Result<()>
where
    B: WriteBackend,
    T: GeneratedUpsert<B>,
{
    let tracker = MutationOutcomeTracker::new();
    let (state, _) =
        __run_generated_upsert::<T, B>(ctx, &[], || input, |_| Ok(()), &tracker).await?;
    let _authority = state._admission.into_authority();
    Ok(())
}

fn main() {}
