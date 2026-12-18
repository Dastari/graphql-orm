//! Shared single-backend composition fixture for query and custody-write tests.

mod host_fixture {
    use graphql_orm::prelude::*;

    /// One ordinary host entity composed beside the AI projections.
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

/// The projections as their own `external_read_only` root set beside the
/// host's `managed` set on the same SQLite backend (graphql-orm #1616).
macro_rules! composed_schema_roots {
    ($($extra:ident),*) => {
        graphql_orm::compose_schema_roots! {
            root_sets: {
                host: {
                    backend: "sqlite",
                    source_label: "host",
                    schema_policy: "managed",
                    generated_mutations: "all",
                    generated_subscriptions: "all",
                    entities: [Note],
                },
                ai: {
                    backend: "sqlite",
                    source_label: "ai",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "all",
                    entities: [
                        AiSessionSummary,
                        AiRunSummary,
                        AiMessageSummary,
                        AiAttachmentSummary,
                        $($extra,)*
                    ],
                },
            },
        }
    };
}

pub(super) use composed_schema_roots;
pub(super) use host_fixture::*;
