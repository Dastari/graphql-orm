//! `MutationContext::__run_generated_write_hook` is crate-private (`pub(crate)`)
//! once every generated write family runs inside the runtime write pipeline
//! (#724). External crates cannot invoke it even if they hold an admitted
//! `GeneratedWriteAuthority` or `GeneratedWriteEntity`.
use graphql_orm::async_graphql::Context;
use graphql_orm::graphql::orm::{
    ChangeAction, GeneratedWriteAuthority, GeneratedWriteEntity, MutationContext, MutationPhase,
};
use graphql_orm::SqliteBackend;

async fn bypass_hook_dispatcher(
    tx: &mut MutationContext<'_, SqliteBackend>,
    ctx: &Context<'_>,
    entity: &GeneratedWriteEntity,
    authority: &GeneratedWriteAuthority,
) {
    let _ = tx
        .__run_generated_write_hook(
            entity,
            Some((ctx, authority)),
            MutationPhase::Before,
            ChangeAction::Deleted,
            "row-1".to_owned(),
            Vec::new(),
            None,
            None,
        )
        .await;
}

fn main() {}
