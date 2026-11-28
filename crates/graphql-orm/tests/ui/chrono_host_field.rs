use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(table = "chrono_host_fields")]
struct ChronoHostField {
    #[primary_key]
    id: String,
    stamp: chrono::DateTime<chrono::Utc>,
}

fn main() {}
