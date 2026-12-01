use super::{InternalReadBound, client_page_limit};
use crate::persistence::{AiInboxStreamRecord, CreateAiInboxStreamRecordInput};
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule, TransactionMode};
use graphql_orm::graphql::pagination::{Connection, KeysetConnectionInput, PageInfo};
use graphql_orm::prelude::{Database, PaginationConfig, SqliteBackend};

const ROWS: i64 = 150;
const BOUND: i64 = 128;

async fn database() -> Database<SqliteBackend> {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    assert_eq!(
        database.pagination_config(),
        PaginationConfig::default(),
        "these reads must work on a default database"
    );
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-read-bounds-test-v1",
            "AI internal read bounds",
            crate::AiSchemaModule.entities(),
        )
        .await
        .expect("schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("schema should apply");
    database
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                for index in 0..ROWS {
                    tx.insert::<AiInboxStreamRecord>(CreateAiInboxStreamRecordInput {
                        id: uuid::Uuid::new_v4(),
                        principal_kind: "user".to_owned(),
                        principal_subject: format!("subject-{index}"),
                        stream_head: 0,
                        minimum_retained_sequence: 1,
                        last_event_at: index,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                }
                Ok(())
            })
        })
        .await
        .expect("stream rows should insert");
    database
}

#[tokio::test]
async fn internal_bound_plus_one_read_is_exact_on_a_default_database() {
    let database = database().await;
    let (exact, refused) = database
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                let exact = tx
                    .query::<AiInboxStreamRecord>()
                    .default_order()
                    .internal_limit(BOUND + 1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?
                    .len();
                // The plain ORM limit is refused above the page maximum,
                // which is why internal reads carry their own bound.
                let refused = tx
                    .query::<AiInboxStreamRecord>()
                    .limit(BOUND + 1)
                    .fetch_all()
                    .await
                    .map_err(|error| OrmPublicError::from_sqlx(&error).code)
                    .err();
                Ok((exact, refused))
            })
        })
        .await
        .expect("transaction should commit");
    assert_eq!(exact as i64, BOUND + 1);
    assert_eq!(refused, Some(OrmErrorCode::PageLimitExceeded));
}

/// A keyset source over `0..rows` that refuses any page above `maximum`,
/// as a host keyset read does, and records every page size it served.
fn fake_keyset(
    rows: i64,
    maximum: i64,
    sizes: &std::sync::Mutex<Vec<i64>>,
    page: KeysetConnectionInput,
) -> Result<Connection<i64>, OrmPublicError> {
    use graphql_orm::graphql::pagination::Edge;
    let size = page.first.or(page.last).expect("one direction");
    if size > maximum {
        return Err(OrmPublicError::new(OrmErrorCode::PageLimitExceeded));
    }
    sizes.lock().unwrap().push(size);
    let parse = |cursor: &Option<String>| cursor.as_ref().map(|c| c.parse::<i64>().unwrap());
    let (start, end) = if page.last.is_some() {
        let end = parse(&page.before).unwrap_or(rows);
        ((end - size).max(0), end)
    } else {
        let start = parse(&page.after).map_or(0, |after| after + 1);
        (start, (start + size).min(rows))
    };
    let edges = (start..end)
        .map(|node| Edge {
            node,
            cursor: node.to_string(),
        })
        .collect::<Vec<_>>();
    Ok(Connection {
        page_info: PageInfo {
            has_next_page: end < rows,
            has_previous_page: start > 0,
            start_cursor: edges.first().map(|edge| edge.cursor.clone()),
            end_cursor: edges.last().map(|edge| edge.cursor.clone()),
            total_count: page.include_total_count.then_some(rows),
        },
        edges,
    })
}

#[tokio::test]
async fn keyset_windows_above_the_maximum_are_read_completely() {
    let nodes = |connection: &Connection<i64>| {
        connection
            .edges
            .iter()
            .map(|edge| edge.node)
            .collect::<Vec<_>>()
    };
    // Forward: 25 rows of 30, in pages of at most 10.
    let sizes = std::sync::Mutex::new(Vec::new());
    let forward = super::keyset_window(
        Some(10),
        KeysetConnectionInput {
            first: Some(25),
            include_total_count: true,
            ..Default::default()
        },
        |page| std::future::ready(fake_keyset(30, 10, &sizes, page)),
    )
    .await
    .expect("window is read in pages");
    assert_eq!(nodes(&forward), (0..25).collect::<Vec<_>>());
    assert_eq!(*sizes.lock().unwrap(), [10, 10, 5]);
    assert!(forward.page_info.has_next_page && !forward.page_info.has_previous_page);
    assert_eq!(forward.page_info.start_cursor.as_deref(), Some("0"));
    assert_eq!(forward.page_info.end_cursor.as_deref(), Some("24"));
    assert_eq!(forward.page_info.total_count, Some(30));

    // Backward from a cursor: the 25 rows before 28, in canonical order.
    let sizes = std::sync::Mutex::new(Vec::new());
    let backward = super::keyset_window(
        Some(10),
        KeysetConnectionInput {
            last: Some(25),
            before: Some("28".to_owned()),
            ..Default::default()
        },
        |page| std::future::ready(fake_keyset(30, 10, &sizes, page)),
    )
    .await
    .expect("window is read in pages");
    assert_eq!(nodes(&backward), (3..28).collect::<Vec<_>>());
    assert_eq!(*sizes.lock().unwrap(), [10, 10, 5]);
    assert!(backward.page_info.has_next_page && backward.page_info.has_previous_page);
    assert_eq!(backward.page_info.start_cursor.as_deref(), Some("3"));
    assert_eq!(backward.page_info.end_cursor.as_deref(), Some("27"));

    // A window larger than the set ends with the set.
    let sizes = std::sync::Mutex::new(Vec::new());
    let all = super::keyset_window(
        Some(10),
        KeysetConnectionInput {
            first: Some(200),
            ..Default::default()
        },
        |page| std::future::ready(fake_keyset(30, 10, &sizes, page)),
    )
    .await
    .expect("window is read in pages");
    assert_eq!(nodes(&all), (0..30).collect::<Vec<_>>());
    assert!(!all.page_info.has_next_page);

    // Within the maximum, or without one, the page is passed through.
    let sizes = std::sync::Mutex::new(Vec::new());
    super::keyset_window(
        None,
        KeysetConnectionInput {
            first: Some(7),
            ..Default::default()
        },
        |page| std::future::ready(fake_keyset(30, 10, &sizes, page)),
    )
    .await
    .expect("one page");
    assert_eq!(*sizes.lock().unwrap(), [7]);
}

#[test]
fn client_pages_follow_the_host_maximum() {
    assert_eq!(client_page_limit(PaginationConfig::default(), 500), 100);
    assert_eq!(client_page_limit(PaginationConfig::default(), 7), 7);
    assert_eq!(
        client_page_limit(PaginationConfig::explicit_only(7), 100),
        7
    );
    assert_eq!(client_page_limit(PaginationConfig::unbounded(), 500), 500);
}
