use graphql_orm::db::mssql::MssqlCommitStatus;
use graphql_orm::prelude::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::oneshot;

struct Flag(Arc<AtomicBool>);

impl Drop for Flag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

pub(super) async fn exercise(
    database: &Database<MssqlBackend>,
) -> Result<(), Box<dyn std::error::Error>> {
    use super::{WritableRecord, WritableRecordWhereInput, writable_input};
    let mut events = database.ensure_event_sender::<u32>().subscribe();
    let ran = Arc::new(AtomicBool::new(false));
    let action = ran.clone();
    let (send, watch) = oneshot::channel();
    let result = database
        .transaction(TransactionMode::StateMachine, move |ctx| {
            Box::pin(async move {
                let progress = ctx.set_mssql_commit_gate(|| None::<()>)?;
                assert!(ctx.set_mssql_commit_gate(|| Some(())).is_err());
                send.send(progress).unwrap();
                ctx.insert::<WritableRecord>(writable_input("gate-refused", 21))
                    .await?;
                ctx.queue_event(21_u32);
                ctx.emit_queued_events();
                ctx.defer(move |_| async move {
                    action.store(true, Ordering::SeqCst);
                    Ok::<_, String>(())
                });
                Ok(())
            })
        })
        .await;
    assert_eq!(
        result.unwrap_err().commit_outcome(),
        TransactionCommitOutcome::RolledBack
    );
    assert_eq!(watch.await?.status(), MssqlCommitStatus::Prevented);
    assert!(!ran.load(Ordering::SeqCst));
    assert!(events.try_recv().is_err());
    assert!(
        WritableRecord::query(database)
            .filter(WritableRecordWhereInput {
                external_key: Some(StringFilter {
                    eq: Some("gate-refused".into()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .fetch_optional_one()
            .await?
            .is_none()
    );

    let released = Arc::new(AtomicBool::new(false));
    let permit = released.clone();
    let watch = database
        .transaction(TransactionMode::Default, move |ctx| {
            Box::pin(async move {
                let extension = Arc::new(AtomicBool::new(false));
                ctx.insert_extension(Flag(extension.clone()))?;
                let watch = ctx.set_mssql_commit_gate(move || {
                    assert!(extension.load(Ordering::SeqCst));
                    Some(Flag(permit))
                })?;
                assert_eq!(watch.status(), MssqlCommitStatus::Pending);
                ctx.queue_event(22_u32);
                ctx.defer(move |_| async move {
                    assert!(released.load(Ordering::SeqCst));
                    Ok::<_, String>(())
                });
                Ok(watch)
            })
        })
        .await?;
    assert_eq!(watch.status(), MssqlCommitStatus::Acknowledged);
    assert_eq!(events.try_recv()?, 22);
    before_submission(database).await?;
    failed_statement(database, "THROW 50000, N'statement refused', 1;").await?;
    owned_submission(database).await?;
    Ok(())
}

async fn before_submission(
    database: &Database<MssqlBackend>,
) -> Result<(), Box<dyn std::error::Error>> {
    for cancel in [false, true] {
        let (send, watch) = oneshot::channel();
        let (resume, wait) = oneshot::channel();
        let valid = Arc::new(AtomicBool::new(true));
        let at_commit = valid.clone();
        let called = Arc::new(AtomicBool::new(false));
        let at_entry = called.clone();
        let mut transaction = Box::pin(database.transaction(
            TransactionMode::StateMachine,
            move |ctx| {
                Box::pin(async move {
                    let watch = ctx.set_mssql_commit_gate(move || {
                        assert!(!at_entry.swap(true, Ordering::SeqCst));
                        at_commit.load(Ordering::SeqCst).then_some(())
                    })?;
                    send.send(watch).unwrap();
                    wait.await.unwrap();
                    Ok(())
                })
            },
        ));
        let watch = tokio::select! {
            result = &mut transaction => panic!("transaction ended early: {result:?}"),
            watch = watch => watch?,
        };
        assert_eq!(watch.status(), MssqlCommitStatus::Pending);
        assert!(!called.load(Ordering::SeqCst));
        valid.store(false, Ordering::SeqCst);
        if cancel {
            drop(transaction);
            assert!(!called.load(Ordering::SeqCst));
        } else {
            resume.send(()).unwrap();
            let error = transaction.await.unwrap_err();
            assert!(matches!(error, TransactionError::Rejected(_)));
            assert!(called.load(Ordering::SeqCst));
        }
        assert_eq!(watch.status(), MssqlCommitStatus::Prevented);
    }
    Ok(())
}

async fn owned_submission(
    database: &Database<MssqlBackend>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = MutationContext::begin(database, TransactionMode::StateMachine).await?;
    let watch = ctx.set_mssql_commit_gate(|| -> Option<()> { panic!("unpolled commit") })?;
    drop(ctx.commit_and_emit());
    assert_eq!(watch.status(), MssqlCommitStatus::Prevented);

    let mut ctx = MutationContext::begin(database, TransactionMode::Default).await?;
    let watch = ctx.set_mssql_commit_gate(|| None::<()>)?;
    let outcome = graphql_orm::graphql::errors::MutationOutcomeTracker::new();
    outcome.write_attempted();
    assert!(ctx.commit_and_emit_tracked(Some(&outcome)).await.is_err());
    assert_eq!(watch.status(), MssqlCommitStatus::Prevented);
    assert_eq!(
        outcome.outcome(),
        graphql_orm::graphql::errors::MutationOutcome::Failed
    );

    let mut ctx = MutationContext::begin(database, TransactionMode::Default).await?;
    let watch = ctx.set_mssql_commit_gate(|| Some(()))?;
    ctx.commit_and_emit().await?;
    assert_eq!(watch.status(), MssqlCommitStatus::Acknowledged);
    Ok(())
}

pub(super) async fn lost_connection(
    connection_string: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    use graphql_orm::db::mssql::{MssqlPool, MssqlPoolOptions};
    let options =
        MssqlPoolOptions::default().query_timeout(Some(std::time::Duration::from_secs(2)));
    let config = graphql_orm::tiberius::Config::from_ado_string(connection_string)?;
    let pool = MssqlPool::with_options_external_writable(config, options);
    let database = Database::<MssqlBackend>::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    // The driver's statement timeout discards the socket before admission.
    failed_statement(&database, "WAITFOR DELAY '00:00:10'").await
}

async fn failed_statement(
    database: &Database<MssqlBackend>,
    statement: &'static str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut events = database.ensure_event_sender::<u32>().subscribe();
    for owned in [false, true] {
        let (send, watch) = oneshot::channel();
        let called = Arc::new(AtomicBool::new(false));
        let dispatched = Arc::new(AtomicBool::new(false));
        let at_entry = called.clone();
        let action = dispatched.clone();
        let setup = move |ctx: &mut MutationContext<'_, MssqlBackend>| {
            let progress = ctx.set_mssql_commit_gate(move || {
                at_entry.store(true, Ordering::SeqCst);
                Some(())
            })?;
            send.send(progress).unwrap();
            ctx.queue_event(23_u32);
            ctx.defer(move |_| async move {
                action.store(true, Ordering::SeqCst);
                Ok::<_, String>(())
            });
            Ok::<_, OrmPublicError>(())
        };
        if owned {
            let mut ctx = MutationContext::begin(database, TransactionMode::Default).await?;
            setup(&mut ctx)?;
            catch_statement_error(&mut ctx, statement).await;
            assert!(ctx.commit_and_emit().await.is_err());
        } else {
            let result = database
                .transaction(TransactionMode::Default, move |ctx| {
                    Box::pin(async move {
                        setup(ctx)?;
                        catch_statement_error(ctx, statement).await;
                        Ok(())
                    })
                })
                .await;
            assert!(result.is_err());
        }
        assert_eq!(watch.await?.status(), MssqlCommitStatus::Prevented);
        assert!(!called.load(Ordering::SeqCst));
        assert!(events.try_recv().is_err());
        assert!(!dispatched.load(Ordering::SeqCst));
    }
    Ok(())
}

async fn catch_statement_error(ctx: &mut MutationContext<'_, MssqlBackend>, statement: &str) {
    let failure = ctx.execute(statement, &[]).await.unwrap_err();
    if statement.starts_with("WAITFOR") {
        assert!(
            matches!(failure, sqlx::Error::Io(ref e) if e.kind() == std::io::ErrorKind::TimedOut),
            "{failure}"
        );
    } else {
        assert!(failure.as_database_error().is_some(), "{failure}");
    }
}
