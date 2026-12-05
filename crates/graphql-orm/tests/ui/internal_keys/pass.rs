use graphql_orm::async_graphql::SimpleObject;
use graphql_orm::prelude::*;

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql_entity(backend = "sqlite", table = "public_targets", plural = "PublicTargets")]
struct PublicTarget {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    binding: String,
    #[filterable(type = "string")]
    fingerprint: String,
}

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql_entity(backend = "sqlite", table = "write_targets", plural = "WriteTargets")]
struct WriteTarget {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[graphql(skip)]
    #[graphql_orm(private)]
    repo_binding: String,
    #[graphql(skip)]
    #[input_only]
    input_binding: String,
    #[graphql(skip)]
    #[graphql_orm(read = false)]
    #[filterable(type = "string")]
    read_false_binding: String,
    #[graphql(skip)]
    #[graphql_orm(private, filter = true)]
    #[filterable(type = "string")]
    filter_binding: String,
}

#[derive(
    GraphQLEntity,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "observations", plural = "Observations")]
struct Observation {
    #[primary_key]
    #[sortable]
    id: String,
    target_id: Option<String>,
    #[graphql(skip)]
    #[graphql_orm(private)]
    private_binding: String,
    #[graphql(skip)]
    #[graphql_orm(private)]
    private_fingerprint: String,
    public_binding: String,

    // Case 1: private source + public id -> public/filterable/writable target
    #[graphql(skip)]
    #[relation(
        target = "PublicTarget",
        from = ["target_id", "private_binding"],
        to = ["id", "binding"],
        internal_key(from = "private_binding", to = "binding", side = "source"),
        emit_fk = false
    )]
    public_target: Option<PublicTarget>,

    // Case 2: private source fingerprint (single-key) -> public target field
    #[graphql(skip)]
    #[relation(
        target = "PublicTarget",
        from = "private_fingerprint",
        to = "fingerprint",
        internal_key(from = "private_fingerprint", to = "fingerprint", side = "source"),
        emit_fk = false
    )]
    by_fingerprint: Option<PublicTarget>,

    // Case 3: readable source -> unreadable target that keeps repository writes
    #[graphql(skip)]
    #[relation(
        target = "WriteTarget",
        from = ["target_id", "public_binding"],
        to = ["id", "repo_binding"],
        internal_key(from = "public_binding", to = "repo_binding", side = "target"),
        emit_fk = false
    )]
    repo_write_target: Option<WriteTarget>,

    // Case 4: readable source -> input_only target (single-key)
    #[graphql(skip)]
    #[relation(
        target = "WriteTarget",
        from = "public_binding",
        to = "input_binding",
        internal_key(from = "public_binding", to = "input_binding", side = "target"),
        emit_fk = false
    )]
    input_write_target: Option<WriteTarget>,

    // Case 5: readable source -> read = false target retaining filter
    #[graphql(skip)]
    #[relation(
        target = "WriteTarget",
        from = ["target_id", "public_binding"],
        to = ["id", "read_false_binding"],
        internal_key(from = "public_binding", to = "read_false_binding", side = "target"),
        emit_fk = false
    )]
    read_false_target: Option<WriteTarget>,

    // Case 6: private source -> unreadable target retaining typed filter
    #[graphql(skip)]
    #[relation(
        target = "WriteTarget",
        from = ["target_id", "private_binding"],
        to = ["id", "filter_binding"],
        internal_key(from = "private_binding", to = "filter_binding", side = "both"),
        emit_fk = false
    )]
    filtered_private_target: Option<WriteTarget>,
}

// Self-referential relations covering all three sides.
#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "self_nodes", plural = "SelfNodes")]
struct SelfNode {
    #[primary_key]
    #[sortable]
    id: i32,
    parent_id: Option<i32>,
    public_tag: String,
    #[graphql_orm(private)]
    private_tag: String,
    #[relation(
        target = "SelfNode",
        from = ["parent_id", "private_tag"],
        to = ["id", "public_tag"],
        internal_key(from = "private_tag", to = "public_tag", side = "source"),
        emit_fk = false
    )]
    by_source_internal: Option<Box<SelfNode>>,
    #[relation(
        target = "SelfNode",
        from = ["parent_id", "public_tag"],
        to = ["id", "private_tag"],
        internal_key(from = "public_tag", to = "private_tag", side = "target"),
        emit_fk = false
    )]
    by_target_internal: Option<Box<SelfNode>>,
    #[relation(
        target = "SelfNode",
        from = ["parent_id", "private_tag"],
        to = ["id", "private_tag"],
        internal_key(from = "private_tag", to = "private_tag", side = "both"),
        emit_fk = false
    )]
    by_both_internal: Option<Box<SelfNode>>,
}

const _: () = {
    assert!(
        graphql_orm::graphql::orm::generated_relation_column_is_internal_unreadable(
            <WriteTarget as graphql_orm::graphql::orm::GeneratedRelationReadability>::INTERNAL_UNREADABLE_COLUMNS,
            "repo_binding",
            false,
        )
    );
    assert!(
        graphql_orm::graphql::orm::generated_relation_column_is_internal_unreadable(
            <WriteTarget as graphql_orm::graphql::orm::GeneratedRelationReadability>::INTERNAL_UNREADABLE_COLUMNS,
            "input_binding",
            false,
        )
    );
    assert!(
        graphql_orm::graphql::orm::generated_relation_column_is_internal_unreadable(
            <WriteTarget as graphql_orm::graphql::orm::GeneratedRelationReadability>::INTERNAL_UNREADABLE_COLUMNS,
            "read_false_binding",
            false,
        )
    );
    assert!(
        !graphql_orm::graphql::orm::generated_relation_column_is_internal_unreadable(
            <PublicTarget as graphql_orm::graphql::orm::GeneratedRelationReadability>::INTERNAL_UNREADABLE_COLUMNS,
            "binding",
            false,
        )
    );
    assert!(
        graphql_orm::graphql::orm::generated_relation_column_is_internal_join_target(
            <PublicTarget as graphql_orm::graphql::orm::GeneratedRelationReadability>::INTERNAL_JOIN_COLUMNS,
            "binding",
            false,
        )
    );
};

fn main() {}
