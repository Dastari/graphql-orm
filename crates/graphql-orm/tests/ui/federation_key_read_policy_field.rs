use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations)]
#[graphql_entity(
    table = "zones",
    plural = "Zones",
    federation_key(fields = ["slug"])
)]
#[graphql(rename_fields = "camelCase")]
struct Zone {
    #[primary_key]
    id: String,
    #[filterable(type = "string")]
    #[sortable]
    name: String,
    #[unique]
    #[graphql_orm(read_policy = "zone.slug.read")]
    slug: String,
}

fn main() {}
