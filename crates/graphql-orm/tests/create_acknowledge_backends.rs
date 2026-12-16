// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "postgres", feature = "_mssql"))]

//! `create_acknowledge = true` (#1618) expands on PostgreSQL and on
//! `external_writable` SQL Server for standard, composite-key and
//! append-only creates, and only those results report `replayed`. The SQLite
//! contract suite executes the replay end to end; the macro tests pin each
//! backend's generated replay path.

use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::{MutationEvent, MutationPhase};
use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "replay_tickets",
        plural = "ReplayTickets",
        create_acknowledge = true
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "dbo.ReplayTickets",
        plural = "ReplayTickets",
        create_acknowledge = true
    )
)]
struct ReplayTicket {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "replay_lines",
        plural = "ReplayLines",
        default_sort = "batch_no ASC, line_no ASC",
        mutation_shapes = "create,update,delete",
        create_acknowledge = true
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "dbo.ReplayLines",
        plural = "ReplayLines",
        default_sort = "batch_no ASC, line_no ASC",
        mutation_shapes = "create,update,delete",
        create_acknowledge = true
    )
)]
struct ReplayLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: i64,
    note: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "replay_entries",
        plural = "ReplayEntries",
        append_only = true,
        create_acknowledge = true
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "dbo.ReplayEntries",
        plural = "ReplayEntries",
        append_only = true,
        create_acknowledge = true
    )
)]
struct ReplayEntry {
    #[primary_key]
    #[sortable]
    stream: String,
    #[primary_key]
    seq: i64,
    body: String,
}

/// Without the option the result keeps its shape.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(backend = "postgres", table = "plain_memos", plural = "PlainMemos")
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "dbo.PlainMemos",
        plural = "PlainMemos"
    )
)]
struct PlainMemo {
    #[primary_key]
    #[sortable]
    id: String,
    body: String,
}

#[cfg(feature = "postgres")]
schema_roots! {
    backend: "postgres",
    query_custom_ops: [],
    entities: [ReplayTicket, ReplayLine, ReplayEntry, PlainMemo],
}
#[cfg(feature = "_mssql")]
schema_roots! {
    schema_policy: "external_writable",
    query_custom_ops: [],
    entities: [ReplayTicket, ReplayLine, ReplayEntry, PlainMemo],
}

#[cfg(feature = "postgres")]
type Backend = PostgresBackend;
#[cfg(feature = "_mssql")]
type Backend = MssqlBackend;

/// The hook API on this backend: acknowledge a ticket by its key, a line and
/// an entry by their complete keys.
struct Replays;

impl MutationHook<Backend> for Replays {
    fn on_mutation<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        hook_ctx: &'a mut MutationContext<'_, Backend>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.phase != MutationPhase::Before {
                return Ok(());
            }
            match event.entity_name {
                "ReplayTicket"
                    if hook_ctx.can_acknowledge_create_without_write::<ReplayTicket>() =>
                {
                    hook_ctx.acknowledge_create_without_write::<ReplayTicket>("t-1".to_owned())?;
                }
                "ReplayLine" => {
                    hook_ctx.acknowledge_create_without_write::<ReplayLine>(ReplayLineKey {
                        batch_no: "B-1".to_owned(),
                        line_no: 1,
                    })?
                }
                "ReplayEntry" => {
                    hook_ctx.acknowledge_create_without_write::<ReplayEntry>(ReplayEntryKey {
                        stream: "S".to_owned(),
                        seq: 1,
                    })?
                }
                _ => {}
            }
            Ok(())
        })
    }
}

fn result_type<'a>(sdl: &'a str, name: &str) -> &'a str {
    sdl.split(&format!("type {name} {{"))
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .unwrap_or_else(|| panic!("type {name} in SDL"))
}

#[test]
fn only_acknowledging_entities_report_replayed() {
    let _ = Replays;
    let sdl = async_graphql::Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .finish()
    .sdl();
    for name in [
        "ReplayTicketResult",
        "ReplayLineResult",
        "ReplayEntryResult",
    ] {
        assert!(
            result_type(&sdl, name).contains("replayed: Boolean!"),
            "{name}:\n{sdl}"
        );
    }
    assert!(
        !result_type(&sdl, "PlainMemoResult").contains("replayed"),
        "{sdl}"
    );
}
