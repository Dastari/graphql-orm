use super::{CommitGate, CommitPermit, MutationContext};
use crate::db::{
    Database,
    mssql::{MssqlCommitStatus, MssqlPool},
};
use crate::graphql::orm::MssqlBackend;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::oneshot;

type Context = MutationContext<'static, MssqlBackend>;

fn database() -> Database<MssqlBackend> {
    Database::<MssqlBackend>::builder(MssqlPool::new(tiberius::Config::new())).build()
}

struct Permit(Arc<AtomicBool>);

impl Drop for Permit {
    fn drop(&mut self) {
        assert!(!self.0.swap(true, Ordering::SeqCst));
    }
}

// A delayed acknowledgement makes cancellation deterministic without a socket.
struct Driver(Arc<AtomicBool>);

impl Drop for Driver {
    fn drop(&mut self) {
        assert!(!self.0.load(Ordering::SeqCst), "driver outlived its permit");
    }
}

impl Driver {
    async fn commit(self, response: oneshot::Receiver<crate::Result<()>>) -> crate::Result<()> {
        response.await.unwrap()
    }
}

#[tokio::test]
async fn inline_cancellation_after_admission_reports_unknown_and_drops_driver_first() {
    use crate::db::{TransactionObservation, TransactionOutcome};
    let (send, observed) = std::sync::mpsc::channel();
    let db = database().with_transaction_observer(move |obs: &TransactionObservation| {
        send.send(obs.outcome).unwrap();
    });
    let (_, probe) = db
        .transaction_probe_clock(super::TransactionMode::Default)
        .observe(Ok(()))
        .unwrap();
    let released = Arc::new(AtomicBool::new(false));
    let permit = Permit(released.clone());
    let (gate, watch) = CommitGate::new(move || Some(permit));
    let (_send, recv) = oneshot::channel();
    let commit = CommitPermit::wrap(
        gate.enter(),
        Box::pin(Driver(released.clone()).commit(recv)),
    );
    let mut driver = Box::pin(Context::finish_commit(
        &db,
        commit,
        None,
        vec![],
        vec![],
        None,
        probe,
    ));
    assert!(futures::poll!(&mut driver).is_pending());
    assert_eq!(watch.status(), MssqlCommitStatus::InFlight);
    assert!(!released.load(Ordering::SeqCst));
    drop(driver);
    assert_eq!(watch.status(), MssqlCommitStatus::Unknown);
    assert!(released.load(Ordering::SeqCst));
    assert_eq!(db.detached_writes_in_flight(), 0);
    assert_eq!(observed.try_recv().unwrap(), TransactionOutcome::Dropped);
}

#[tokio::test]
async fn detached_owner_keeps_permit_until_acknowledgement_or_driver_error() {
    for acknowledge in [true, false] {
        let db = database();
        let released = Arc::new(AtomicBool::new(false));
        let permit = Permit(released.clone());
        let (gate, watch) = CommitGate::new(move || Some(permit));
        let (send, recv) = oneshot::channel();
        let commit = CommitPermit::wrap(
            gate.enter(),
            Box::pin(Driver(released.clone()).commit(recv)),
        );
        let mut events = db.ensure_event_sender::<u32>().subscribe();
        let dispatched = Arc::new(AtomicBool::new(false));
        let action = dispatched.clone();
        let mut driver = Box::pin(Context::finish_owned_commit(
            &db,
            commit,
            None,
            vec![Box::new(super::DeferredEvent::<_, _, true> {
                event: 23_u32,
                publish: Database::emit_event,
            })],
            vec![Box::new(super::DeferredAction {
                action: Some(move |_| async move {
                    action.store(true, Ordering::SeqCst);
                    Ok::<_, String>(())
                }),
            })],
            None,
        ));
        assert!(futures::poll!(&mut driver).is_pending());
        drop(driver);
        tokio::task::yield_now().await;
        assert_eq!(db.detached_writes_in_flight(), 1);
        assert!(!released.load(Ordering::SeqCst));
        assert_eq!(watch.status(), MssqlCommitStatus::InFlight);
        let expected = if acknowledge {
            send.send(Ok(())).unwrap();
            MssqlCommitStatus::Acknowledged
        } else {
            send.send(Err(sqlx::Error::Protocol("acknowledgement lost".into())))
                .unwrap();
            MssqlCommitStatus::Unknown
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            db.drain_detached_writes(),
        )
        .await
        .unwrap();
        assert_eq!(watch.status(), expected);
        assert_eq!(events.try_recv().ok(), acknowledge.then_some(23));
        assert_eq!(dispatched.load(Ordering::SeqCst), acknowledge);
        assert!(released.load(Ordering::SeqCst));
    }
}
