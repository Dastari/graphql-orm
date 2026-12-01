#![cfg(feature = "sqlite")]

use graphql_orm::{db::Database, graphql::orm::SqliteBackend};

#[tokio::test]
async fn replacement_preserves_memory_schema_and_rows() {
    for url in [
        "sqlite::memory:",
        "sqlite://:memory:",
        "sqlite://?mode=memory",
        "sqlite://lifetime-proof?mode=memory&cache=private",
        "sqlite://file:lifetime%3Fcache%3Dprivate?mode=memory",
    ] {
        let db = Database::<SqliteBackend>::connect_sqlite(url)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE lifetime_proof (value INTEGER NOT NULL)")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO lifetime_proof VALUES (42)")
            .execute(db.pool())
            .await
            .unwrap();
        // Force the same path as a failed release ping without waiting for a reaper.
        db.pool().acquire().await.unwrap().close().await.unwrap();
        let value: i64 = sqlx::query_scalar("SELECT value FROM lifetime_proof")
            .fetch_one(db.pool())
            .await
            .unwrap_or_else(|error| panic!("replacement for {url}: {error}"));
        assert_eq!(value, 42);
        let options = db.pool().options();
        assert_eq!(options.get_idle_timeout(), None);
        assert_eq!(options.get_max_lifetime(), None);
        assert_eq!(options.get_min_connections(), 1);
    }
}

#[tokio::test]
async fn explicit_memory_pool_size_shares_rows_and_anonymous_pools_are_isolated() {
    use graphql_orm::db::ConnectionOptions;
    let db = Database::<SqliteBackend>::connect_sqlite_with_options(
        "sqlite::memory:",
        ConnectionOptions::new().max_connections(2),
    )
    .await
    .unwrap();
    let mut first = db.pool().acquire().await.unwrap();
    sqlx::query("CREATE TABLE shared_proof (value INTEGER)")
        .execute(&mut *first)
        .await
        .unwrap();
    sqlx::query("INSERT INTO shared_proof VALUES (7)")
        .execute(&mut *first)
        .await
        .unwrap();
    let mut second = db.pool().acquire().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT value FROM shared_proof")
            .fetch_one(&mut *second)
            .await
            .unwrap(),
        7
    );
    let isolated = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM sqlite_master WHERE name = 'shared_proof'"
        )
        .fetch_one(isolated.pool())
        .await
        .unwrap(),
        0
    );
}

#[tokio::test]
async fn private_named_memory_pools_do_not_share_with_each_other() {
    let url = "sqlite://private-pool-proof?mode=memory&cache=private";
    let first = Database::<SqliteBackend>::connect_sqlite(url)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE private_proof (value INTEGER)")
        .execute(first.pool())
        .await
        .unwrap();
    let second = Database::<SqliteBackend>::connect_sqlite(url)
        .await
        .unwrap();
    let tables: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE name = 'private_proof'")
            .fetch_one(second.pool())
            .await
            .unwrap();
    assert_eq!(
        tables, 0,
        "cache=private must retain isolation between pools"
    );
}

#[tokio::test]
async fn named_memory_without_cache_option_is_isolated_between_pools() {
    let url = "sqlite:file:implicit-pool-proof?mode=memory";
    let first = Database::<SqliteBackend>::connect_sqlite(url)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE implicit_proof (value INTEGER)")
        .execute(first.pool())
        .await
        .unwrap();
    let second = Database::<SqliteBackend>::connect_sqlite(url)
        .await
        .unwrap();
    let tables: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE name = 'implicit_proof'")
            .fetch_one(second.pool())
            .await
            .unwrap();
    assert_eq!(
        tables, 0,
        "sharing requires an explicit cache=shared opt-in"
    );
}

#[tokio::test]
async fn explicit_shared_memory_preserves_sharing_between_pools() {
    for url in [
        "sqlite:file:shared-pool-proof?mode=memory&cache=shared",
        "sqlite:file:encoded-shared-pool-proof?mode=memory&ca%63he=sha%72ed",
    ] {
        let first = Database::<SqliteBackend>::connect_sqlite(url)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE shared_pool_proof (value INTEGER)")
            .execute(first.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO shared_pool_proof VALUES (42)")
            .execute(first.pool())
            .await
            .unwrap();
        let second = Database::<SqliteBackend>::connect_sqlite(url)
            .await
            .unwrap();
        let value: i64 = sqlx::query_scalar("SELECT value FROM shared_pool_proof")
            .fetch_one(second.pool())
            .await
            .unwrap();
        assert_eq!(value, 42);
    }
}

#[tokio::test]
async fn nameless_memory_uri_authorities_get_independent_keepers() {
    for url in [
        "sqlite:file://?mode=memory&cache=shared",
        "sqlite://file://?mode=memory&cache=shared",
        "sqlite:file://localhost?mode=memory&cache=shared",
        "sqlite://file://localhost?mode=memory&cache=shared",
    ] {
        let first = Database::<SqliteBackend>::connect_sqlite(url)
            .await
            .unwrap();
        let second = Database::<SqliteBackend>::connect_sqlite(url)
            .await
            .unwrap();
        for (db, value) in [(&first, 11_i64), (&second, 22)] {
            sqlx::query("CREATE TABLE authority_proof (value INTEGER)")
                .execute(db.pool())
                .await
                .unwrap_or_else(|error| panic!("isolating {url}: {error}"));
            sqlx::query("INSERT INTO authority_proof VALUES (?)")
                .bind(value)
                .execute(db.pool())
                .await
                .unwrap();
        }
        for (db, value) in [(&first, 11_i64), (&second, 22)] {
            db.pool().acquire().await.unwrap().close().await.unwrap();
            let values: Vec<i64> = sqlx::query_scalar("SELECT value FROM authority_proof")
                .fetch_all(db.pool())
                .await
                .unwrap_or_else(|error| panic!("replacement for {url}: {error}"));
            assert_eq!(values, [value], "{url}");
        }
    }
}

#[tokio::test]
async fn local_authority_named_memory_uris_share_by_path() {
    let first = Database::<SqliteBackend>::connect_sqlite(
        "sqlite:file://localhost/authority-shared-proof?mode=memory&cache=shared",
    )
    .await
    .unwrap();
    sqlx::query("CREATE TABLE named_authority_proof (value INTEGER)")
        .execute(first.pool())
        .await
        .unwrap();
    for url in [
        "sqlite:file:/authority-shared-proof?mode=memory&cache=shared",
        "sqlite:file:///authority-shared-proof?mode=memory&cache=shared",
    ] {
        let shared = Database::<SqliteBackend>::connect_sqlite(url)
            .await
            .unwrap();
        assert!(
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='named_authority_proof')",
            )
            .fetch_one(shared.pool())
            .await
            .unwrap(),
            "{url}"
        );
    }
}

#[tokio::test]
async fn memory_uri_rejects_unsupported_authorities() {
    for url in [
        "sqlite:file://remote/authority-proof?mode=memory&cache=shared",
        "sqlite://file://LOCALHOST?mode=memory",
        "sqlite:file://%6cocalhost?mode=memory&cache=shared",
    ] {
        let result = Database::<SqliteBackend>::connect_sqlite(url).await;
        assert!(
            matches!(result, Err(graphql_orm::sqlx::Error::Protocol(message)) if message.contains("SQLite URI authority")),
            "{url}"
        );
    }
}
