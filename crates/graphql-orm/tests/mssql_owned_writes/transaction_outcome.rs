//! `Database::transaction_with_outcome` against a real server: what it proves
//! must match what the table holds.

use super::{WritableRecord, WritableRecordWhereInput, writable_input};
use graphql_orm::db::mssql::MssqlTransactionOutcome::{self, Committed, RolledBack, Unknown};
use graphql_orm::prelude::*;
use std::sync::Arc;
use tokio::sync::{Barrier, oneshot};

type Failure = Box<dyn std::error::Error>;
type Context<'a> = MutationContext<'a, MssqlBackend>;

const SESSION: &str = "SELECT CAST(@@SPID AS INT) AS spid, @@TRANCOUNT AS open_transactions, \
     CASE WHEN APPLOCK_TEST('public', N'graphql_orm_transaction_outcome', 'Exclusive', 'Session') = 1 \
     THEN 1 ELSE 0 END AS released";

fn refusal() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::ConstraintViolation, "the host refused")
}

#[track_caller]
fn assert_refusal<T: std::fmt::Debug>(result: Result<T, TransactionError>) {
    let Err(TransactionError::Rejected(error)) = result else {
        panic!("the callback's own error was replaced: {result:?}");
    };
    assert_eq!(error.code, OrmErrorCode::ConstraintViolation);
    assert_eq!(error.message, "the host refused");
}

async fn exists(database: &Database<MssqlBackend>, key: &str) -> Result<bool, Failure> {
    Ok(WritableRecord::query(database)
        .filter(WritableRecordWhereInput {
            external_key: Some(StringFilter {
                eq: Some(key.into()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .fetch_optional_one()
        .await?
        .is_some())
}

/// The session of the pool's one connection, which must hold nothing.
async fn clean_session(database: &Database<MssqlBackend>) -> Result<i32, Failure> {
    let rows = database.pool().fetch_rows(SESSION, &[]).await?;
    assert_eq!(rows[0].try_get::<i32, _>("open_transactions")?, 0);
    assert_eq!(rows[0].try_get::<i32, _>("released")?, 1);
    Ok(rows[0].try_get("spid")?)
}

/// Insert `key`, run `statement` whatever it answers, then refuse.
async fn write_then(
    database: &Database<MssqlBackend>,
    key: &'static str,
    statement: &'static str,
) -> (bool, MssqlTransactionOutcome) {
    let (send, failed) = oneshot::channel();
    let (result, outcome) = database
        .transaction_with_outcome(TransactionMode::Default, None, move |tx| {
            Box::pin(async move {
                tx.insert::<WritableRecord>(writable_input(key, 1)).await?;
                let _ = send.send(tx.execute(statement, &[]).await.is_err());
                Err::<(), _>(refusal())
            })
        })
        .await;
    assert_refusal(result);
    (failed.await.expect("the statement ran"), outcome)
}

/// `single` has one connection, so reuse is visible; `database` has several.
pub(super) async fn exercise(
    single: &Database<MssqlBackend>,
    database: &Database<MssqlBackend>,
) -> Result<(), Failure> {
    let session = clean_session(single).await?;

    // The transaction is still open when the ORM ends it.
    for (key, statement, refused) in [
        ("outcome-refused", "SELECT 1 AS one", false),
        ("outcome-throw", "THROW 50000, N'refused', 1;", true),
        (
            "outcome-duplicate",
            "INSERT INTO dbo.GraphqlOrmWritableRecords \
             SELECT * FROM dbo.GraphqlOrmWritableRecords WHERE external_key = N'outcome-duplicate'",
            true,
        ),
        (
            "outcome-savepoint",
            "SAVE TRANSACTION host_point; ROLLBACK TRANSACTION host_point;",
            false,
        ),
    ] {
        assert_eq!(
            write_then(single, key, statement).await,
            (refused, RolledBack),
            "{key}"
        );
        assert!(!exists(single, key).await?, "{key}");
        assert_eq!(clean_session(single).await?, session, "{key}");
    }

    // The server ended it first. The row is gone, but the session no longer
    // shows how, so nothing is confirmed.
    for (key, statement) in [
        (
            "outcome-xact-abort",
            "SET XACT_ABORT ON; SELECT 1 / 0 AS one;",
        ),
        ("outcome-doomed", "SELECT CAST(N'text' AS INT) AS one"),
        ("outcome-raw-rollback", "ROLLBACK TRANSACTION"),
    ] {
        assert_eq!(
            write_then(single, key, statement).await,
            (true, Unknown),
            "{key}"
        );
        assert!(!exists(single, key).await?, "{key}");
        assert_eq!(clean_session(single).await?, session, "{key}");
    }

    // The same shape after a commit the ORM never sent: a confirmation here
    // would be wrong, because the row is durable. The second one leaves the
    // transaction count as it was, so the server reports no error either.
    for (key, statement, refused) in [
        ("outcome-raw-commit", "COMMIT TRANSACTION", true),
        (
            "outcome-replaced",
            "COMMIT TRANSACTION; BEGIN TRANSACTION;",
            false,
        ),
    ] {
        assert_eq!(
            write_then(single, key, statement).await,
            (refused, Unknown),
            "{key}"
        );
        assert!(exists(single, key).await?, "{key}");
        assert_eq!(clean_session(single).await?, session, "{key}");
    }

    let (result, outcome) = single
        .transaction_with_outcome(TransactionMode::StateMachine, None, |tx| {
            Box::pin(async move {
                tx.insert::<WritableRecord>(writable_input("outcome-kept", 1))
                    .await?;
                Ok(5)
            })
        })
        .await;
    assert_eq!((result?, outcome), (5, Committed));
    assert!(exists(single, "outcome-kept").await?);
    assert_eq!(clean_session(single).await?, session);

    interrupted(single).await?;
    lost_session(single, database).await?;
    deadlock_victim(database).await?;
    concurrent(database).await?;
    // Later checks in the caller count the rows of this table.
    database
        .pool()
        .fetch_rows(
            "DELETE FROM dbo.GraphqlOrmWritableRecords WHERE external_key LIKE N'outcome-%'",
            &[],
        )
        .await?;
    Ok(())
}

/// A panic and a dropped call give no outcome, and the pool stays usable.
async fn interrupted(single: &Database<MssqlBackend>) -> Result<(), Failure> {
    let panicked = tokio::spawn({
        let single = single.clone();
        async move {
            single
                .transaction_with_outcome(TransactionMode::Default, None, |tx| {
                    Box::pin(async move {
                        tx.insert::<WritableRecord>(writable_input("outcome-panic", 1))
                            .await?;
                        if true {
                            panic!("host panic");
                        }
                        Ok(())
                    })
                })
                .await
        }
    })
    .await;
    assert!(panicked.unwrap_err().is_panic());
    assert!(!exists(single, "outcome-panic").await?);

    let (send, written) = oneshot::channel();
    let mut call =
        Box::pin(
            single.transaction_with_outcome(TransactionMode::Default, None, move |tx| {
                Box::pin(async move {
                    tx.insert::<WritableRecord>(writable_input("outcome-dropped", 1))
                        .await?;
                    let _ = send.send(());
                    std::future::pending::<Result<(), _>>().await
                })
            }),
        );
    tokio::select! {
        (result, outcome) = &mut call => panic!("ended early: {result:?} {outcome:?}"),
        written = written => written?,
    }
    drop(call);
    assert!(!exists(single, "outcome-dropped").await?);
    clean_session(single).await?;
    Ok(())
}

/// Another session kills the one that holds the transaction.
async fn lost_session(
    single: &Database<MssqlBackend>,
    database: &Database<MssqlBackend>,
) -> Result<(), Failure> {
    let session = clean_session(single).await?;
    let killer = database.clone();
    let (result, outcome) = single
        .transaction_with_outcome(TransactionMode::Default, None, move |tx| {
            Box::pin(async move {
                tx.insert::<WritableRecord>(writable_input("outcome-killed", 1))
                    .await?;
                killer
                    .pool()
                    .fetch_rows(&format!("KILL {session}"), &[])
                    .await
                    .map_err(|error| {
                        OrmPublicError::with_message(OrmErrorCode::InternalError, error.to_string())
                    })?;
                Err::<(), _>(refusal())
            })
        })
        .await;
    assert_refusal(result);
    assert_eq!(outcome, Unknown);
    assert!(!exists(single, "outcome-killed").await?);
    clean_session(single).await?;
    Ok(())
}

/// Two transactions take the same two rows in opposite order.
async fn deadlock_victim(database: &Database<MssqlBackend>) -> Result<(), Failure> {
    for key in ["outcome-left", "outcome-right"] {
        WritableRecord::insert(database, writable_input(key, 0)).await?;
    }
    let together = Arc::new(Barrier::new(2));
    let take = |first: &'static str, second: &'static str, priority: &'static str| {
        let together = together.clone();
        database.transaction_with_outcome(TransactionMode::Default, None, move |tx| {
            Box::pin(async move {
                lock_row(tx, first, "").await?;
                together.wait().await;
                lock_row(tx, second, priority).await
            })
        })
    };
    let (victim, survivor) = tokio::join!(
        take(
            "outcome-left",
            "outcome-right",
            "SET DEADLOCK_PRIORITY LOW; "
        ),
        take(
            "outcome-right",
            "outcome-left",
            "SET DEADLOCK_PRIORITY HIGH; "
        ),
    );
    assert_refusal(victim.0);
    assert_eq!(victim.1, Unknown);
    survivor.0?;
    assert_eq!(survivor.1, Committed);
    Ok(())
}

async fn lock_row(tx: &mut Context<'_>, key: &str, setup: &str) -> Result<(), OrmPublicError> {
    tx.execute(
        &format!(
            "{setup}UPDATE dbo.GraphqlOrmWritableRecords SET active = active \
             WHERE external_key = N'{key}'"
        ),
        &[],
    )
    .await
    .map(drop)
    .map_err(|_| refusal())
}

/// Four transactions are open together and end three different ways.
async fn concurrent(database: &Database<MssqlBackend>) -> Result<(), Failure> {
    let together = Arc::new(Barrier::new(4));
    let run = |key: &'static str, statement: &'static str, commit: bool| {
        let together = together.clone();
        database.transaction_with_outcome(TransactionMode::Default, None, move |tx| {
            Box::pin(async move {
                tx.insert::<WritableRecord>(writable_input(key, 1)).await?;
                together.wait().await;
                let _ = tx.execute(statement, &[]).await;
                if commit { Ok(()) } else { Err(refusal()) }
            })
        })
    };
    let ended = tokio::join!(
        run("outcome-c1", "SELECT 1 AS one", true),
        run("outcome-c2", "SELECT 1 AS one", false),
        run("outcome-c3", "COMMIT TRANSACTION", false),
        run("outcome-c4", "THROW 50000, N'refused', 1;", false),
    );
    ended.0.0?;
    assert_refusal(ended.1.0);
    assert_refusal(ended.2.0);
    assert_refusal(ended.3.0);
    assert_eq!(
        [ended.0.1, ended.1.1, ended.2.1, ended.3.1],
        [Committed, RolledBack, Unknown, RolledBack]
    );
    for (key, kept) in [
        ("outcome-c1", true),
        ("outcome-c2", false),
        ("outcome-c3", true),
        ("outcome-c4", false),
    ] {
        assert_eq!(exists(database, key).await?, kept, "{key}");
    }
    Ok(())
}
