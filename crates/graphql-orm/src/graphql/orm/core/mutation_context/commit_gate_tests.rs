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
    let db = database();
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
        None,
    ));
    assert!(futures::poll!(&mut driver).is_pending());
    assert_eq!(watch.status(), MssqlCommitStatus::InFlight);
    assert!(!released.load(Ordering::SeqCst));
    drop(driver);
    assert_eq!(watch.status(), MssqlCommitStatus::Unknown);
    assert!(released.load(Ordering::SeqCst));
    assert_eq!(db.detached_writes_in_flight(), 0);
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
        let mut driver = Box::pin(Context::finish_owned_commit(
            &db,
            commit,
            None,
            vec![],
            vec![],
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
        assert!(released.load(Ordering::SeqCst));
    }
}
