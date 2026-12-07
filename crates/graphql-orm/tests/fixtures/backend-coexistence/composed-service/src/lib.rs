//! Minimal external-consumer example of `compose_schema_roots!`:
//! an externally owned read-only SQL Server root set composed alongside a
//! service-owned SQLite projection cache with allowlisted `Changed`
//! subscriptions and zero public mutations, without handwritten
//! `MergedObject`/`MergedSubscription` glue, wrappers, or raw SQL.

use graphql_orm::prelude::*;

/// External read-only SQL Server customer record.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.Customers",
    plural = "Customers",
    schema_policy = "external_read_only",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "customers.read",
    federation_key
)]
pub struct Customer {
    /// External customer identifier.
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    /// Customer display name.
    #[filterable(type = "string")]
    #[sortable]
    pub name: String,
}

/// External read-only SQL Server order with a same-backend relation to `Customer`.
#[derive(
    async_graphql::SimpleObject,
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
    default_sort = "id ASC",
    auth = "required",
    read_policy = "orders.read"
)]
pub struct Order {
    /// External order identifier.
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    /// Owning customer identifier.
    #[filterable(type = "string")]
    pub customer_id: String,
    /// Owning customer record.
    #[graphql(skip)]
    #[relation(target = "Customer", from = "customer_id", to = "id")]
    pub customer: Option<Customer>,
}

/// Service-owned SQLite option group.
#[derive(
    async_graphql::SimpleObject,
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
    table = "option_groups",
    plural = "OptionGroups",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "option_groups.read"
)]
pub struct OptionGroup {
    /// Group identifier.
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    /// Group label.
    #[filterable(type = "string")]
    pub label: String,
    /// Options belonging to this group.
    #[graphql(skip)]
    #[relation(target = "OptionValue", from = "id", to = "group_id", multiple)]
    pub values: Vec<OptionValue>,
}

/// Service-owned SQLite option value.
#[derive(
    async_graphql::SimpleObject,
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
    table = "option_values",
    plural = "OptionValues",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "option_values.read"
)]
pub struct OptionValue {
    /// Option identifier.
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    /// Parent group identifier.
    #[filterable(type = "string")]
    pub group_id: String,
    /// Option display text.
    #[filterable(type = "string")]
    pub text: String,
    /// Parent option group.
    #[graphql(skip)]
    #[relation(target = "OptionGroup", from = "group_id", to = "id")]
    pub group: Option<OptionGroup>,
}

/// Service-owned SQLite freshness generation status entity serving `Changed`.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "projection_freshness",
    plural = "ProjectionFreshnesses",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "projection_freshness.read",
    changed_started = true
)]
pub struct ProjectionFreshness {
    /// Freshness record identifier.
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    /// Monotonic refresh generation number.
    #[filterable(type = "number")]
    pub generation: i64,
}

/// Composed schema uniting the read-only SQL Server root set and managed SQLite
/// projection root set.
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
            projection: {
                backend: "sqlite",
                schema_policy: "managed",
                generated_mutations: "none",
                generated_subscriptions: "allowlist",
                generated_subscription_allowlist: [ProjectionFreshness],
                entities: [OptionGroup, OptionValue, ProjectionFreshness],
            },
        },
    }
}

/// Builds the composed GraphQL schema from typed per-backend database handles.
///
/// # Errors
///
/// Returns a [`RootSetCompositionError`] when either database handle fails
/// policy, page-limit, keyset, or callback-message admission.
pub fn build_schema(
    erp: Database<MssqlBackend>,
    projection: Database<SqliteBackend>,
) -> Result<schema::AppSchema, RootSetCompositionError> {
    Ok(schema::try_schema_builder(schema::RootSetDatabases { erp, projection })?.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composed_catalogues_validate_with_no_public_mutations() {
        let operations = schema::graphql_orm_operation_catalog();
        assert!(
            operations
                .exposed_operations()
                .all(|op| op.kind() != GraphqlOperationKind::Mutation)
        );
        assert_eq!(
            operations
                .exposed_operations()
                .filter(|op| op.kind() == GraphqlOperationKind::Subscription)
                .count(),
            1
        );

        let semantic = schema::graphql_orm_semantic_catalog();
        semantic.validate().expect("semantic catalog validates");
        schema::graphql_orm_resolver_catalog()
            .expect("resolver catalog validates");
        schema::graphql_orm_client_metadata()
            .validate_against(semantic)
            .expect("client metadata validates");
        assert_eq!(schema::GRAPHQL_ORM_ROOT_SETS.len(), 2);
        assert_eq!(schema::projection::graphql_orm_backup_entities().len(), 3);
    }
}
