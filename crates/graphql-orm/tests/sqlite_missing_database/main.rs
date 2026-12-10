//! SQLite generated root behavior without an injected database.

mod generated_mutation_missing_database;
mod generated_query_missing_database;
mod scalar_object_dispatch;

#[cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]
fn assert_sanitized_database_error(error: &graphql_orm::async_graphql::ServerError) {
    use graphql_orm::async_graphql::Value;
    use graphql_orm::graphql::errors::OrmErrorCode;

    let code = OrmErrorCode::InternalError;
    assert_eq!(error.message, code.default_message(), "{error:?}");
    assert_eq!(
        error
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.get("code")),
        Some(&Value::from(code.as_str())),
        "{error:?}",
    );
}
