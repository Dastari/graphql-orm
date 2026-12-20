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
