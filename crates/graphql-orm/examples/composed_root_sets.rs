//! Minimal single-file example of `compose_schema_roots!` uniting an
//! `external_read_only` SQL Server root set with a service-owned `managed`
//! SQLite projection root set (allowlisted `Changed`, zero public mutations).
//!
//! Run with:
//! ```sh
//! cargo run -p graphql-orm --no-default-features --features sqlite,mssql --example composed_root_sets
//! ```

#[cfg(all(feature = "sqlite", feature = "_mssql"))]
mod example {
    use graphql_orm::async_graphql::{Schema, SimpleObject};
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "dbo.Customers",
        plural = "Customers",
        schema_policy = "external_read_only",
        default_sort = "[id] ASC",
        auth = "required",
        read_policy = "customers.read",
        federation_key,
        node_id
    )]
    pub struct Customer {
        #[primary_key]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        #[sortable]
        pub name: String,
    }

    #[derive(
        SimpleObject,
        GraphQLEntity,
        GraphQLRelations,
        GraphQLOperations,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql(complex)]
    #[graphql_entity(
        backend = "mssql",
        table = "dbo.Orders",
        plural = "Orders",
        schema_policy = "external_read_only",
        default_sort = "[id] ASC",
        auth = "required",
        read_policy = "orders.read"
    )]
    pub struct Order {
        #[primary_key]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        pub customer_id: String,
        #[graphql(skip)]
        #[relation(target = "Customer", from = "customer_id", to = "id", emit_fk = false)]
        pub customer: Option<Customer>,
    }

    #[derive(
        SimpleObject,
        GraphQLEntity,
        GraphQLRelations,
        GraphQLOperations,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql(complex)]
    #[graphql_entity(
        backend = "sqlite",
        table = "picker_option_groups",
        plural = "PickerOptionGroups",
        schema_policy = "managed",
        default_sort = "id ASC",
        auth = "required",
        read_policy = "picker.read"
    )]
    pub struct PickerOptionGroup {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        pub label: String,
        #[graphql(skip)]
        #[relation(target = "PickerOption", from = "id", to = "group_id", multiple)]
        pub options: Vec<PickerOption>,
    }

    #[derive(
        SimpleObject,
        GraphQLEntity,
        GraphQLRelations,
        GraphQLOperations,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql(complex)]
    #[graphql_entity(
        backend = "sqlite",
        table = "picker_options",
        plural = "PickerOptions",
        schema_policy = "managed",
        default_sort = "id ASC",
        auth = "required",
        read_policy = "picker.read"
    )]
    pub struct PickerOption {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        pub group_id: String,
        #[filterable(type = "string")]
        pub code: String,
        #[graphql(skip)]
        #[relation(target = "PickerOptionGroup", from = "group_id", to = "id")]
        pub group: Option<PickerOptionGroup>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "picker_freshness",
        plural = "PickerFreshnesses",
        schema_policy = "managed",
        default_sort = "id ASC",
        auth = "required",
        read_policy = "picker.freshness.read",
        changed_started = true
    )]
    pub struct PickerFreshness {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "number")]
        pub generation: i64,
    }

    pub mod schema {
        use super::*;

        graphql_orm::compose_schema_roots! {
            auth: "required",
            require_policies: true,
            max_page_limit: 200,
            client_metadata: true,
            federation: true,
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [Customer, Order],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "allowlist",
                    generated_subscription_allowlist: [PickerFreshness],
                    entities: [PickerOptionGroup, PickerOption, PickerFreshness],
                },
            },
        }
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let composed: schema::AppSchema = Schema::build(
            schema::QueryRoot::default(),
            schema::MutationRoot::default(),
            schema::SubscriptionRoot::default(),
        )
        .enable_federation()
        .finish();
        let sdl = composed.sdl();
        assert!(!sdl.contains("type Mutation {"));

        let operations = schema::graphql_orm_operation_catalog();
        let semantic = schema::graphql_orm_semantic_catalog();
        semantic.validate()?;
        let resolvers = schema::graphql_orm_resolver_catalog()?;
        let client_metadata = schema::graphql_orm_client_metadata();
        client_metadata.validate_against(semantic)?;

        println!("root_sets={}", schema::GRAPHQL_ORM_ROOT_SETS.len());
        println!("operation_catalog_fingerprint={}", operations.fingerprint());
        println!("semantic_catalog_fingerprint={}", semantic.fingerprint);
        println!("resolver_catalog_fingerprint={}", resolvers.fingerprint);
        println!(
            "client_metadata_fingerprint={}",
            client_metadata.fingerprint
        );
        println!(
            "interpretation_fingerprint={}",
            schema::graphql_orm_interpretation_fingerprint(None)
        );
        Ok(())
    }
}

#[cfg(all(feature = "sqlite", feature = "_mssql"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    example::run()
}

#[cfg(not(all(feature = "sqlite", feature = "_mssql")))]
fn main() {}
