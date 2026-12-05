//! `__fetch_by_bound_id` accepts only the closed `RowLockMode` enum, never a
//! free-form SQL lock string.
use graphql_orm::__private::GeneratedCallToken;
use graphql_orm::__private::repository_write::{GeneratedSingleKeyRepository, __fetch_by_bound_id};
use graphql_orm::graphql::orm::{FromSqlRow, MutationContext, SqlValue, WriteBackend};

async fn inject_lock_clause<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    key: SqlValue,
) -> graphql_orm::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    __fetch_by_bound_id::<T, B>(
        GeneratedCallToken::__generated_code_only(),
        hook_ctx,
        key,
        " FOR UPDATE",
    )
    .await
}

fn main() {}
