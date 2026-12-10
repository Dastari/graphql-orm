use composed_service::schema;

fn main() {
    let operations = schema::graphql_orm_operation_catalog();
    let semantic = schema::graphql_orm_semantic_catalog();
    let resolvers = schema::graphql_orm_resolver_catalog().expect("resolver catalog validates");
    let client_metadata = schema::graphql_orm_client_metadata();

    println!("operation_catalog_fingerprint={}", operations.fingerprint());
    println!("semantic_catalog_fingerprint={}", semantic.fingerprint);
    println!("resolver_catalog_fingerprint={}", resolvers.fingerprint);
    println!("client_metadata_fingerprint={}", client_metadata.fingerprint);
    println!(
        "interpretation_fingerprint={}",
        schema::graphql_orm_interpretation_fingerprint(None)
    );
}
