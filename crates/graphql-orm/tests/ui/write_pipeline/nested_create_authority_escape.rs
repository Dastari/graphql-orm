//! Completing a generated nested create keeps its state alive without giving
//! the resolver access to the admission used to dispatch its hooks, and
//! nested-create prepare/write/group wrappers keep parent and child authorities
//! private.
use graphql_orm::__private::write_pipeline::{
    GeneratedNestedCreateChild, GeneratedNestedCreateParent, NestedCreatePrepareContext,
    NestedCreateWriteContext, PreparedNestedCreateGroup, __run_generated_nested_create,
};
use graphql_orm::graphql::errors::MutationOutcomeTracker;
use graphql_orm::graphql::orm::WriteBackend;

async fn extract_parent_authority<T, B>(
    ctx: &graphql_orm::async_graphql::Context<'_>,
    input: T::GraphqlInput,
) -> graphql_orm::async_graphql::Result<()>
where
    B: WriteBackend,
    T: GeneratedNestedCreateParent<B>,
{
    let tracker = MutationOutcomeTracker::new();
    let (state, _, _) = __run_generated_nested_create::<T, B>(ctx, &[], input, &tracker).await?;
    let _authority = state._admission.into_authority();
    Ok(())
}

fn extract_prepare_admission<B: WriteBackend>(prepare: &NestedCreatePrepareContext<'_, '_, B>) {
    let _ = prepare.admission;
}

fn extract_write_hook_ctx<B: WriteBackend>(write: &mut NestedCreateWriteContext<'_, '_, B>) {
    let _ = &mut write.hook_ctx;
}

fn extract_child_authority<C, B>(group: PreparedNestedCreateGroup<C, B>)
where
    B: WriteBackend,
    C: GeneratedNestedCreateChild<B>,
{
    let _ = group.rows;
}

fn main() {}
