//! `Database::transaction_with_outcome` against a real server: what it proves
//! must match what the table holds.

use super::super::owned_mssql::{OwnedSqlServer, execute_batch};
use super::{WritableRecord, WritableRecordWhereInput, writable_database, writable_input};
use graphql_orm::db::mssql::MssqlTransactionOutcome::{Committed, RolledBack, Unknown};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Barrier, oneshot};

type Failure = Box<dyn std::error::Error>;
type Context<'a> = MutationContext<'a, MssqlBackend>;

const SESSION: &str = "SELECT CAST(@@SPID AS INT) AS spid, @@TRANCOUNT AS open_transactions";

const SETUP: [&str; 8] = [
    "CREATE TABLE dbo.GraphqlOrmWritableRecords (
        id NVARCHAR(64) NOT NULL PRIMARY KEY,
        external_key NVARCHAR(64) NOT NULL UNIQUE,
        value BIGINT NOT NULL,
        active BIT NOT NULL,
        payload VARBINARY(MAX) NOT NULL,
        amount DECIMAL(12,2) NOT NULL,
        native_money MONEY NOT NULL,
        version BIGINT NOT NULL DEFAULT (0)
    );
    CREATE TABLE dbo.Commits (id INT);
    CREATE TABLE dbo.Replaces (id INT);
    CREATE TABLE dbo.Refuses (id INT);",
    "CREATE TRIGGER dbo.commits_it ON dbo.Commits AFTER INSERT AS COMMIT TRANSACTION",
    "CREATE TRIGGER dbo.replaces_it ON dbo.Replaces AFTER INSERT AS
     BEGIN COMMIT TRANSACTION; BEGIN TRANSACTION; END",
    "CREATE TRIGGER dbo.refuses_it ON dbo.Refuses AFTER INSERT AS ROLLBACK TRANSACTION",
    "CREATE PROCEDURE dbo.commits_only AS COMMIT TRANSACTION",
    "CREATE PROCEDURE dbo.commits_and_begins AS
     BEGIN COMMIT TRANSACTION; BEGIN TRANSACTION; END",
    // Reopening the transaction is a known way to avoid error 266.
    "CREATE PROCEDURE dbo.recovers AS BEGIN
     BEGIN TRY DECLARE @x INT = 1 / 0; END TRY
     BEGIN CATCH IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION; BEGIN TRANSACTION; END CATCH END",
    "CREATE LOGIN outcome_low WITH PASSWORD = 'Owned-outcome-test-94!', CHECK_POLICY = OFF;
     CREATE USER outcome_low FOR LOGIN outcome_low WITH DEFAULT_SCHEMA = dbo;
     GRANT SELECT ON dbo.__graphql_orm_restore_marker TO outcome_low;
     GRANT SELECT, INSERT ON dbo.GraphqlOrmWritableRecords TO outcome_low;",
];

/// What a statement in the callback leaves behind.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Left {
    /// The ORM's transaction, still open and usable.
    Open,
    /// The ORM's transaction, still open, after a statement that failed.
    Failed,
    /// No transaction, and the ORM saw an error.
    Ended { durable: bool },
    /// Another transaction, and no error at all.
    Replaced { durable: bool },
}
use Left::{Ended, Failed, Open, Replaced};

const CASES: [(&str, &str, Left); 23] = [
    ("plain", "SELECT 1 AS one", Open),
    (
        "savepoint",
        "SAVE TRANSACTION host_point; ROLLBACK TRANSACTION host_point;",
        Open,
    ),
    (
        "nested-pair",
        "BEGIN TRANSACTION; COMMIT TRANSACTION;",
        Open,
    ),
    ("nested-open", "BEGIN TRANSACTION", Failed),
    ("throw", "THROW 50000, N'refused', 1;", Failed),
    (
        "duplicate",
        "INSERT INTO dbo.GraphqlOrmWritableRecords \
         SELECT TOP 1 * FROM dbo.GraphqlOrmWritableRecords",
        Failed,
    ),
    (
        "xact-abort",
        "SET XACT_ABORT ON; SELECT 1 / 0 AS one;",
        Ended { durable: false },
    ),
    (
        "doomed",
        "SELECT CAST(N'text' AS INT) AS one",
        Ended { durable: false },
    ),
    (
        "raw-rollback",
        "ROLLBACK TRANSACTION",
        Ended { durable: false },
    ),
    ("raw-commit", "COMMIT TRANSACTION", Ended { durable: true }),
    (
        "proc-commit",
        "EXEC dbo.commits_only",
        Ended { durable: true },
    ),
    (
        "trigger-commit",
        "INSERT dbo.Commits VALUES (1)",
        Ended { durable: true },
    ),
    (
        "trigger-rollback",
        "INSERT dbo.Refuses VALUES (1)",
        Ended { durable: false },
    ),
    (
        "raw-replaced",
        "COMMIT TRANSACTION; BEGIN TRANSACTION;",
        Replaced { durable: true },
    ),
    (
        "raw-lost",
        "ROLLBACK TRANSACTION; BEGIN TRANSACTION;",
        Replaced { durable: false },
    ),
    (
        "proc-replaced",
        "EXEC dbo.commits_and_begins",
        Replaced { durable: true },
    ),
    (
        "proc-lost",
        "EXEC dbo.recovers",
        Replaced { durable: false },
    ),
    (
        "trigger-replaced",
        "INSERT dbo.Replaces VALUES (1)",
        Replaced { durable: true },
    ),
    (
        "implicit-replaced",
        "SET IMPLICIT_TRANSACTIONS ON; COMMIT TRANSACTION; \
         DECLARE @x INT; SELECT @x = COUNT(*) FROM dbo.GraphqlOrmWritableRecords",
        Replaced { durable: true },
    ),
    (
        "implicit-lost",
        "SET IMPLICIT_TRANSACTIONS ON; ROLLBACK TRANSACTION; \
         DECLARE @x INT; SELECT @x = COUNT(*) FROM dbo.GraphqlOrmWritableRecords",
        Replaced { durable: false },
    ),
    // The lock an earlier design relied on could be taken again by name.
    (
        "relocked",
        "COMMIT TRANSACTION; BEGIN TRANSACTION; \
         EXEC sp_getapplock @Resource = N'graphql_orm_transaction_outcome', \
         @LockMode = 'Shared', @LockOwner = 'Transaction', @LockTimeout = 0;",
        Replaced { durable: true },
    ),
    // Rows that look like the ORM's own answer.
    (
        "forged",
        "DECLARE @id BIGINT = CURRENT_TRANSACTION_ID(); COMMIT TRANSACTION; \
         BEGIN TRANSACTION; SELECT @id AS graphql_orm_transaction, 0 AS graphql_orm_open;",
        Replaced { durable: true },
    ),
    (
        "implicit-kept",
        "SET IMPLICIT_TRANSACTIONS ON; \
         DECLARE @x INT; SELECT @x = COUNT(*) FROM dbo.GraphqlOrmWritableRecords",
        Open,
    ),
];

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
    Ok(rows[0].try_get("spid")?)
}

/// Insert `key`, run `statement` whatever it answers, then accept or refuse.
fn write_then(
    key: String,
    statement: String,
    accept: bool,
) -> impl for<'tx> FnOnce(&'tx mut Context<'_>) -> BoxFuture<'tx, Result<(), OrmPublicError>> {
    move |tx| {
        Box::pin(async move {
            tx.insert::<WritableRecord>(writable_input(&key, 1)).await?;
            let _ = tx.execute(&statement, &[]).await;
            if accept { Ok(()) } else { Err(refusal()) }
        })
    }
}

/// Every way a statement can end the transaction, refused and accepted.
async fn statements(single: &Database<MssqlBackend>) -> Result<(), Failure> {
    let session = clean_session(single).await?;
    for (name, statement, left) in CASES {
        let key = format!("outcome-{name}-refused");
        let callback = write_then(key.clone(), statement.into(), false);
        let (result, outcome) = single
            .transaction_with_outcome(TransactionMode::Default, None, callback)
            .await;
        assert_refusal(result);
        let (expected, durable) = match left {
            Open | Failed => (RolledBack, false),
            Ended { durable } | Replaced { durable } => (Unknown, durable),
        };
        assert_eq!(outcome, expected, "{key}");
        assert_eq!(exists(single, &key).await?, durable, "{key}");
        assert_eq!(clean_session(single).await?, session, "{key}");

        let key = format!("outcome-{name}-accepted");
        let callback = write_then(key.clone(), statement.into(), true);
        let (result, outcome) = single
            .transaction_with_outcome(TransactionMode::Default, None, callback)
            .await;
        let (accepted, expected, durable) = match left {
            Open => (true, Committed, true),
            Failed => (false, RolledBack, false),
            Ended { durable } => (false, Unknown, durable),
            Replaced { durable } => (true, Unknown, durable),
        };
        assert_eq!(outcome, expected, "{key}");
        assert_eq!(result.is_ok(), accepted, "{key}: {result:?}");
        assert_eq!(exists(single, &key).await?, durable, "{key}");
        assert_eq!(clean_session(single).await?, session, "{key}");

        // The result is the one an ordinary transaction gives.
        let callback = write_then(format!("outcome-{name}-plain"), statement.into(), true);
        let plain = single
            .transaction_with_auth(TransactionMode::Default, None, callback)
            .await;
        assert_eq!(format!("{plain:?}"), format!("{result:?}"), "{key}");
    }
    Ok(())
}

/// A cancelled statement keeps running. Its late rows are not the answer to
/// the batch that ends the transaction, even if they forge it.
async fn cancelled(single: &Database<MssqlBackend>) -> Result<(), Failure> {
    const FORGED: &str = "SELECT @id AS graphql_orm_transaction, 0 AS graphql_orm_open;";
    for (name, statement, expected, durable) in [
        ("harmless", "", RolledBack, false),
        ("commits", "COMMIT TRANSACTION;", Unknown, true),
        (
            "replaces",
            "COMMIT TRANSACTION; BEGIN TRANSACTION;",
            Unknown,
            true,
        ),
        (
            "loses",
            "ROLLBACK TRANSACTION; BEGIN TRANSACTION;",
            Unknown,
            false,
        ),
    ] {
        for accept in [false, true] {
            let key = format!("outcome-cancelled-{name}-{accept}");
            let written = key.clone();
            let statement = format!(
                "DECLARE @id BIGINT = CURRENT_TRANSACTION_ID(); \
                 WAITFOR DELAY '00:00:01'; {statement} {FORGED}"
            );
            let (result, outcome) = single
                .transaction_with_outcome(TransactionMode::Default, None, move |tx| {
                    Box::pin(async move {
                        tx.insert::<WritableRecord>(writable_input(&written, 1))
                            .await?;
                        let late = tx.execute(&statement, &[]);
                        let late = tokio::time::timeout(Duration::from_millis(200), late).await;
                        assert!(late.is_err(), "the statement was not cancelled");
                        if accept { Ok(()) } else { Err(refusal()) }
                    })
                })
                .await;
            let kept = accept && name == "harmless";
            assert_eq!(outcome, if kept { Committed } else { expected }, "{key}");
            // After a cancelled statement ended the transaction, the server
            // refuses the commit batch, for an ordinary transaction too.
            assert_eq!(result.is_ok(), kept, "{key}: {result:?}");
            assert_eq!(exists(single, &key).await?, kept || durable, "{key}");
        }
    }
    clean_session(single).await?;
    Ok(())
}

async fn current_transaction(tx: &mut Context<'_>) -> Result<i64, OrmPublicError> {
    let rows = tx
        .fetch_rows("SELECT CURRENT_TRANSACTION_ID() AS id", &[])
        .await
        .map_err(|_| refusal())?;
    rows[0].try_get("id").map_err(|_| refusal())
}

/// Commit, then join the open transaction of another call. The session then
/// is in a transaction that began with the same batch, but is not its own.
async fn bound_session(dsn: &str, database: &Database<MssqlBackend>) -> Result<(), Failure> {
    const TOKEN: &str = "DECLARE @token VARCHAR(255); EXEC sp_getbindtoken @token OUTPUT; \
         SELECT CAST(@token AS NVARCHAR(255)) AS token";
    for accept in [false, true] {
        // Both sessions stay bound, so neither pool is used again.
        let (joining, holding) = (writable_database(dsn, 1)?, writable_database(dsn, 1)?);
        let (ready, token) = oneshot::channel();
        let (joined, ended) = oneshot::channel::<()>();
        let holder = holding.transaction_with_outcome(TransactionMode::Default, None, move |tx| {
            Box::pin(async move {
                let id = current_transaction(tx).await?;
                let rows = tx.fetch_rows(TOKEN, &[]).await.map_err(|_| refusal())?;
                let token: String = rows[0].try_get("token").map_err(|_| refusal())?;
                let _ = ready.send((id, token));
                let _ = ended.await;
                Err::<(), _>(refusal())
            })
        });
        let key = format!("outcome-bound-{accept}");
        let written = key.clone();
        let joiner = async {
            let (shared, token) = token.await.expect("the holder is open");
            let ended = joining
                .transaction_with_outcome(TransactionMode::Default, None, move |tx| {
                    Box::pin(async move {
                        let begun = current_transaction(tx).await?;
                        tx.insert::<WritableRecord>(writable_input(&written, 1))
                            .await?;
                        let bind = format!("COMMIT TRANSACTION; EXEC sp_bindsession '{token}'");
                        // Error 266 may follow, or not: the count is one again.
                        let _ = tx.execute(&bind, &[]).await;
                        let now = current_transaction(tx).await?;
                        assert_eq!(now, shared, "the session did not join");
                        assert_ne!(now, begun);
                        if accept { Ok(()) } else { Err(refusal()) }
                    })
                })
                .await;
            let _ = joined.send(());
            ended
        };
        let (holder, joiner) = tokio::join!(holder, joiner);
        assert_eq!(joiner.0.is_ok(), accept, "{:?}", joiner.0);
        assert_eq!(joiner.1, Unknown, "{key}");
        assert!(exists(database, &key).await?);
        // The joined session ended the holder's transaction for it.
        assert_refusal(holder.0);
        assert_eq!(holder.1, Unknown);
    }
    Ok(())
}

/// The proof needs no permission beyond the writes themselves.
async fn low_privilege(dsn: &str) -> Result<(), Failure> {
    let dsn = dsn
        .split(';')
        .map(|part| match part.split('=').next().unwrap_or_default() {
            "user id" => "user id=outcome_low",
            "password" => "password=Owned-outcome-test-94!",
            _ => part,
        })
        .collect::<Vec<_>>()
        .join(";");
    let low = writable_database(&dsn, 1)?;
    let who = low
        .pool()
        .fetch_rows("SELECT SUSER_SNAME() AS who", &[])
        .await?;
    assert_eq!(who[0].try_get::<String, _>("who")?, "outcome_low");
    for (name, statement, accept, expected) in [
        ("kept", "SELECT 1 AS one", true, Committed),
        ("refused", "SELECT 1 AS one", false, RolledBack),
        (
            "replaced",
            "COMMIT TRANSACTION; BEGIN TRANSACTION;",
            false,
            Unknown,
        ),
        (
            "lost",
            "ROLLBACK TRANSACTION; BEGIN TRANSACTION;",
            true,
            Unknown,
        ),
    ] {
        let key = format!("outcome-low-{name}");
        let callback = write_then(key.clone(), statement.into(), accept);
        let (result, outcome) = low
            .transaction_with_outcome(TransactionMode::Default, None, callback)
            .await;
        assert_eq!(result.is_ok(), accept, "{key}");
        assert_eq!(outcome, expected, "{key}");
        let durable = matches!(name, "kept" | "replaced");
        assert_eq!(exists(&low, &key).await?, durable, "{key}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "starts a test-owned SQL Server 2022 container"]
async fn reported_outcomes_match_the_table() -> Result<(), Failure> {
    let mut server = OwnedSqlServer::start().await?;
    for batch in SETUP {
        execute_batch(&server.connection_string, batch).await?;
    }
    let dsn = server.connection_string.clone();
    // One connection makes reuse visible.
    let single = writable_database(&dsn, 1)?;
    let database = writable_database(&dsn, 8)?;
    tokio::time::timeout(Duration::from_secs(180), async {
        statements(&single).await?;
        cancelled(&single).await?;
        bound_session(&dsn, &database).await?;
        low_privilege(&dsn).await?;
        interrupted(&single).await?;
        lost_session(&single, &database).await?;
        deadlock_victim(&database).await?;
        concurrent(&database).await
    })
    .await??;
    server.cleanup()?;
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
