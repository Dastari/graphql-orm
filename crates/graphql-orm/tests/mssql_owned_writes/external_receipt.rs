//! A host journal for an externally administered target. The mutex and map
//! stand in for serialized, durable host transactions. A production host must
//! retain pending claims across process loss and coordinate every writer.
use super::owned_mssql::{OwnedSqlServer, execute_batch};
use graphql_orm::db::mssql::{MssqlCommitStatus, MssqlCommitWatch, MssqlPool};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;
use graphql_orm::tiberius::Config;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use tokio::sync::{Notify, OwnedMutexGuard};

#[derive(async_graphql::InputObject)]
struct Attempt {
    token: String,
    revision: i32,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    schema_policy = "external_writable",
    table = "dbo.lines",
    plural = "Lines",
    default_sort = "line_no ASC",
    mutation_shapes = "create",
    auth = "required",
    notify_with = "notify",
    transient_input(type = "Attempt", on = "create", name = "attempt"),
    external_create_receipt = "Receipt"
)]
struct Line {
    #[primary_key]
    #[sortable]
    line_no: String,
    #[graphql_orm(mssql_type = "SMALLINT")]
    units: u32,
    note: String,
}

schema_roots! {
    backend: "mssql", schema_policy: "external_writable",
    generated_mutations: "allowlist", generated_mutation_allowlist: [Line],
    query_custom_ops: [], entities: [Line]
}

#[derive(Clone, async_graphql::SimpleObject)]
struct Receipt {
    original: String,
}

#[derive(PartialEq)]
struct Binding {
    actor: String,
    line: String,
    units: u32,
    note: String,
    revision: i32,
}

#[derive(Default)]
struct Journal {
    entries: Mutex<HashMap<String, (Binding, Option<Receipt>)>>,
    serial: Arc<tokio::sync::Mutex<()>>,
    outcomes: Mutex<Vec<(String, ExternalCreateOutcome)>>,
    lookups: AtomicUsize,
    transforms: AtomicUsize,
    hooks: AtomicUsize,
    nested_hooks: AtomicUsize,
    notifications: AtomicUsize,
    deny_field: AtomicBool,
    deny_receipt: AtomicBool,
    paused: Notify,
    resume: Notify,
    hold_reply: AtomicBool,
    reservations: Mutex<HashMap<String, Arc<Reservation>>>,
}

// The supervisor keeps the watch even when the request future is dropped.
#[derive(Default)]
struct Reservation {
    watch: OnceLock<MssqlCommitWatch>,
    revoked: AtomicBool,
    checked: AtomicBool,
    decided: AtomicBool,
    held: AtomicBool,
}

impl Reservation {
    fn status(&self) -> MssqlCommitStatus {
        self.watch.get().unwrap().status()
    }
}

struct Permit(Arc<Reservation>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.held.store(false, SeqCst);
    }
}

impl Journal {
    fn reserve(&self, token: &str) -> Arc<Reservation> {
        let reservation = Arc::new(Reservation::default());
        self.reservations
            .lock()
            .unwrap()
            .insert(token.into(), reservation.clone());
        reservation
    }
}

struct Claim {
    journal: Arc<Journal>,
    token: String,
    original: OnceLock<String>,
    reservation: Option<Arc<Reservation>>,
    _guard: OwnedMutexGuard<()>,
}

impl ExternalCreateReceipt<Line, CreateLineInput, Attempt> for Receipt {
    type Claim = Claim;

    async fn admit(
        ctx: &async_graphql::Context<'_>,
        input: &CreateLineInput,
        attempt: Option<&Attempt>,
    ) -> async_graphql::Result<ExternalCreateDecision<Self, Claim>> {
        let journal = ctx.data::<Arc<Journal>>()?;
        let attempt = attempt.ok_or("private missing attempt")?;
        if attempt.revision < 1 {
            return Err("private admission denial".into());
        }
        let binding = Binding {
            actor: ctx.auth_subject()?.id,
            units: input.units,
            line: input.line_no.clone(),
            note: input.note.clone(),
            revision: attempt.revision,
        };
        journal.lookups.fetch_add(1, SeqCst);
        let guard = journal.serial.clone().lock_owned().await;
        let token = attempt.token.clone();
        let mut entries = journal.entries.lock().unwrap();
        if let Some((saved, receipt)) = entries.get(&token) {
            if saved == &binding
                && let Some(receipt) = receipt
            {
                return Ok(ExternalCreateDecision::Replay(receipt.clone()));
            }
            return Err("private conflict or unresolved claim".into());
        }
        entries.insert(token.clone(), (binding, None));
        Ok(ExternalCreateDecision::Claimed(Claim {
            journal: journal.clone(),
            reservation: journal.reservations.lock().unwrap().get(&token).cloned(),
            token,
            original: OnceLock::new(),
            _guard: guard,
        }))
    }

    fn commit_gate(claim: &Claim) -> async_graphql::Result<Option<ExternalCreateCommitGate>> {
        let Some(reservation) = claim.reservation.clone() else {
            return Ok(None);
        };
        if claim.token == "setup" {
            return Err("private gate setup".into());
        }
        let supervisor = reservation.clone();
        let transfer_fails = claim.token == "transfer";
        Ok(Some(ExternalCreateCommitGate::new(
            move || {
                assert!(reservation.checked.load(SeqCst));
                assert!(!reservation.decided.swap(true, SeqCst));
                if reservation.revoked.load(SeqCst) {
                    return None;
                }
                reservation.held.store(true, SeqCst);
                Some(Permit(reservation))
            },
            move |watch| {
                assert_eq!(watch.status(), MssqlCommitStatus::Pending);
                supervisor.watch.set(watch).unwrap();
                if transfer_fails {
                    return Err("private supervisor failure".into());
                }
                Ok(())
            },
        )))
    }

    async fn before_commit(claim: &Claim) -> async_graphql::Result<()> {
        if let Some(reservation) = &claim.reservation {
            assert!(claim.original.get().is_some(), "After hook must have run");
            assert_eq!(reservation.status(), MssqlCommitStatus::Pending);
            if matches!(claim.token.as_str(), "deny" | "cancel-check" | "fail-check") {
                claim.journal.paused.notify_one();
                claim.journal.resume.notified().await;
            }
            if claim.token == "fail-check" {
                return Err("private final check failure".into());
            }
            reservation.checked.store(true, SeqCst);
        }
        Ok(())
    }

    async fn finalize(claim: &Claim) -> async_graphql::Result<Self> {
        let journal = &claim.journal;
        if let Some(reservation) = &claim.reservation {
            assert_eq!(reservation.status(), MssqlCommitStatus::Acknowledged);
            assert!(!reservation.held.load(SeqCst));
        }
        assert!(journal.serial.try_lock().is_err());
        if claim.token == "lost" {
            return Err("private journal failure".into());
        }
        if claim.token == "detach" {
            journal.paused.notify_one();
            journal.resume.notified().await;
        }
        let receipt = Self {
            original: claim.original.get().unwrap().clone(),
        };
        journal
            .entries
            .lock()
            .unwrap()
            .get_mut(&claim.token)
            .unwrap()
            .1 = Some(receipt.clone());
        Ok(receipt)
    }

    async fn authorize_read(
        &self,
        ctx: &async_graphql::Context<'_>,
        input: &CreateLineInput,
    ) -> async_graphql::Result<()> {
        assert_eq!(self.original, format!("{}!", input.note));
        if ctx.data::<Arc<Journal>>()?.deny_receipt.load(SeqCst) {
            return Err("private denial".into());
        }
        Ok(())
    }

    fn completed(claim: &Claim, outcome: ExternalCreateOutcome) {
        claim
            .journal
            .outcomes
            .lock()
            .unwrap()
            .push((claim.token.clone(), outcome));
    }
}

struct Hook(Arc<Journal>);
impl MutationHook for Hook {
    fn on_mutation<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        tx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            // Hooks never gain owner authority, including in an ungated invocation.
            assert!(tx.set_mssql_commit_gate(|| Some(())).is_err());
            if event.id == "nested" {
                self.0.nested_hooks.fetch_add(1, SeqCst);
                assert!(
                    tx.external_create_claim::<Claim>().is_none(),
                    "nested hook received the outer receipt claim"
                );
                return Ok(());
            }
            self.0.hooks.fetch_add(1, SeqCst);
            if tx.transient_input::<Attempt>().unwrap().token == "one" {
                // Re-enter the same hook using the same claim type in both phases.
                assert!(tx.external_create_claim::<Claim>().is_some());
                let mut nested = event.clone();
                nested.id = "nested".into();
                tx.run_mutation_hook(None, &nested).await?;
            }
            let claim = tx.external_create_claim::<Claim>().unwrap();
            if let Some(reservation) = &claim.reservation {
                assert_eq!(reservation.status(), MssqlCommitStatus::Pending);
            }
            assert_eq!(claim.token, tx.transient_input::<Attempt>().unwrap().token);
            assert!(tx.extension::<Claim>().is_none());
            if let Some(row) = event.after::<Line>()? {
                claim.original.set(row.note.clone()).unwrap();
                match claim.token.as_str() {
                    "rollback" => return Err("rejected".into()),
                    "cancel" => {
                        self.0.paused.notify_one();
                        std::future::pending::<()>().await;
                    }
                    "unknown" | "in-flight" => self.0.hold_reply.store(true, SeqCst),
                    _ => {}
                }
            }
            Ok(())
        })
    }
}
impl FieldPolicy for Hook {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let forbidden = value
                .and_then(|v| v.downcast_ref::<String>())
                .is_some_and(|v| v == "blocked!");
            Ok(!self.0.deny_field.load(SeqCst) && !forbidden)
        })
    }
}

impl WriteInputTransform for Hook {
    fn before_create<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        self.0.transforms.fetch_add(1, SeqCst);
        input
            .downcast_mut::<CreateLineInput>()
            .unwrap()
            .note
            .push('!');
        Box::pin(async { Ok(()) })
    }
}

async fn notify(
    ctx: &async_graphql::Context<'_>,
    _: &<DefaultBackend as OrmBackend>::Pool,
    _: &Line,
    _: ChangeAction,
) -> async_graphql::Result<()> {
    ctx.data::<Arc<Journal>>()?
        .notifications
        .fetch_add(1, SeqCst);
    Ok(())
}

fn database(config: Config, journal: &Arc<Journal>) -> Database {
    let pool = MssqlPool::with_max_connections_external_writable(config, 1);
    let mut db = Database::<MssqlBackend>::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    db.set_field_policy(Hook(journal.clone()));
    db.set_write_input_transform(Hook(journal.clone()));
    db.set_mutation_hook(Hook(journal.clone()));
    db
}

fn request(token: &str, line: &str, note: &str) -> async_graphql::Request {
    async_graphql::Request::new(format!(
        r#"mutation {{ createLine(input: {{lineNo:"{line}",units: 32767,note:"{note}"}}, attempt:{{token:"{token}",revision: 1}}) {{replayed receipt {{ original }} }} }}"#
    )).data(AuthSubject::new("actor"))
}

fn check(response: async_graphql::Response) -> serde_json::Value {
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response.data.into_json().unwrap()["createLine"].clone()
}

fn refused(response: async_graphql::Response) {
    assert!(!response.errors.is_empty(), "{response:?}");
    assert!(!format!("{response:?}").contains("private"));
    assert_eq!(response.data, async_graphql::Value::Null);
}

#[tokio::test]
async fn authorized_offline_replay_never_opens_a_target_connection() {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut config = Config::new();
    config.host("127.0.0.1");
    config.port(listener.local_addr().unwrap().port());
    let journal = Arc::new(Journal::default());
    journal.entries.lock().unwrap().insert(
        "one".into(),
        (
            Binding {
                actor: "actor".into(),
                units: 32767,
                line: "a".into(),
                note: "first".into(),
                revision: 1,
            },
            Some(Receipt {
                original: "first!".into(),
            }),
        ),
    );
    let db = database(config, &journal);
    let schema = schema_builder(db).data(journal.clone()).finish();
    let first = || request("one", "a", "first");
    let mut anonymous = first();
    anonymous.data = Default::default();
    refused(schema.execute(anonymous).await);
    journal.deny_field.store(true, SeqCst);
    refused(schema.execute(first()).await);
    journal.deny_field.store(false, SeqCst);
    let mut defaults = first();
    defaults.query = defaults
        .query
        .replace(
            "mutation",
            r#"mutation($arg: Attempt! = {token:"one", revision: 1})"#,
        )
        .replace(r#"{token:"one",revision: 1}"#, "$arg");
    refused(schema.execute(defaults).await);
    assert_eq!(journal.lookups.load(SeqCst), 0);
    let mut denied = first();
    denied.query = denied.query.replace("revision: 1", "revision: 0");
    refused(schema.execute(denied).await);
    assert_eq!(journal.lookups.load(SeqCst), 0);

    let mut invalid = request("out-of-range", "a", "first");
    invalid.query = invalid.query.replace("units: 32767", "units: 32768");
    let response =
        tokio::time::timeout(std::time::Duration::from_secs(2), schema.execute(invalid)).await;
    assert_eq!(
        journal.lookups.load(SeqCst),
        0,
        "invalid input reached the host journal"
    );
    assert!(!journal.entries.lock().unwrap().contains_key("out-of-range"));
    assert!(journal.outcomes.lock().unwrap().is_empty());
    let response = response.expect("local range check should not contact the target");
    assert_eq!(
        response
            .errors
            .first()
            .and_then(|e| e.extensions.as_ref())
            .and_then(|e| e.get("code")),
        Some(&async_graphql::Value::from("INVALID_INPUT")),
        "{response:?}"
    );
    let mut changed = first();
    changed.query = changed.query.replace("revision: 1", "revision: 2");
    assert_ne!(changed.query, first().query);
    refused(schema.execute(changed).await);
    refused(
        schema
            .execute(first().data(AuthSubject::new("other")))
            .await,
    );
    refused(schema.execute(request("one", "a", "changed")).await);
    journal.deny_receipt.store(true, SeqCst);
    refused(schema.execute(first()).await);
    journal.deny_receipt.store(false, SeqCst);
    assert_eq!(
        check(schema.execute(first()).await),
        serde_json::json!({"replayed":true, "receipt":{"original":"first!"}})
    );
    assert_eq!(journal.transforms.load(SeqCst), 0);
    assert_eq!(journal.hooks.load(SeqCst), 0);
    assert_eq!(journal.notifications.load(SeqCst), 0);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
#[ignore = "starts a test-owned SQL Server 2022 container"]
async fn external_journal_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
    use ExternalCreateOutcome::*;
    let mut server = OwnedSqlServer::start().await?;
    let dsn = &server.connection_string;
    execute_batch(
        dsn,
        "CREATE TABLE lines (line_no NVARCHAR(40) PRIMARY KEY, units SMALLINT NOT NULL, note NVARCHAR(100) NOT NULL)",
    )
    .await?;
    let journal = Arc::new(Journal::default());
    let first_gate = journal.reserve("one");
    let detached = journal.reserve("detach");
    let lost = journal.reserve("lost");
    let unknown = journal.reserve("unknown");
    let config = Config::from_ado_string(dsn)?;
    let db = database(config.clone(), &journal);
    let mut events = db.ensure_event_sender::<LineChangedEvent>().subscribe();
    let schema = schema_builder(db.clone()).data(journal.clone()).finish();
    let run = |token, line, note| schema.execute(request(token, line, note));
    let first = || run("one", "a", "first");
    let (a, b) = tokio::join!(first(), first());
    let (a, b) = (check(a), check(b));
    assert_ne!(a["replayed"], b["replayed"]);
    assert_eq!(first_gate.status(), MssqlCommitStatus::Acknowledged);
    assert_eq!(a["receipt"], b["receipt"]);
    events.try_recv()?;
    assert!(events.try_recv().is_err());
    assert_eq!(journal.transforms.load(SeqCst), 1);
    assert_eq!(journal.hooks.load(SeqCst), 2);
    assert_eq!(journal.nested_hooks.load(SeqCst), 2);
    assert_eq!(journal.notifications.load(SeqCst), 1);
    execute_batch(dsn, "UPDATE lines SET line_no = 'moved', note = 'edited'").await?;
    assert_eq!(
        check(run("two", "a", "replacement").await)["replayed"],
        false
    );
    assert_eq!(
        check(first().await),
        serde_json::json!({"replayed":true, "receipt":{"original":"first!"}})
    );
    events.try_recv()?;
    refused(run("rollback", "b", "failed").await);
    refused(run("blocked", "b", "blocked").await);
    assert!(events.try_recv().is_err());

    // Drop before submission, then while the first deferred action is pending.
    for (token, line) in [("cancel", "b"), ("detach", "c")] {
        let mut pending = Box::pin(run(token, line, "pending"));
        tokio::select! {
            result = &mut pending => panic!("ended early: {result:?}"),
            () = journal.paused.notified() => {}
        }
        drop(pending);
        if token == "detach" {
            assert_eq!(detached.status(), MssqlCommitStatus::Acknowledged);
            // The only connection has been released and the row is committed.
            assert_eq!(
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    db.pool()
                        .fetch_rows("SELECT note FROM lines WHERE line_no = 'c'", &[])
                )
                .await??
                .len(),
                1
            );
            assert!(journal.serial.try_lock().is_err());
            journal.resume.notify_one();
            db.drain_detached_writes().await;
            events.try_recv()?;
            assert_eq!(check(run(token, line, "pending").await)["replayed"], true);
        } else {
            refused(run(token, line, "pending").await);
        }
    }

    refused(run("lost", "b", "unfinished").await);
    events.try_recv()?;
    refused(run("lost", "b", "unfinished").await);
    journal.deny_receipt.store(true, SeqCst);
    refused(run("hidden", "d", "secret").await);
    events.try_recv()?;
    journal.deny_receipt.store(false, SeqCst);
    assert_eq!(check(run("hidden", "d", "secret").await)["replayed"], true);
    assert_eq!(journal.notifications.load(SeqCst), 2);
    assert!(events.try_recv().is_err());
    assert_eq!(lost.status(), MssqlCommitStatus::Acknowledged);
    commit_reply(config.clone(), &journal, None).await?;
    assert_eq!(unknown.status(), MssqlCommitStatus::Unknown);
    assert!(!unknown.held.load(SeqCst));
    refused(run("unknown", "e", "uncertain").await);
    assert_eq!(
        db.pool()
            .fetch_rows("SELECT note FROM lines WHERE line_no = 'e'", &[])
            .await?
            .len(),
        1
    );
    assert_eq!(
        *journal.outcomes.lock().unwrap(),
        [
            ("one".into(), Finalized),
            ("two".into(), Finalized),
            ("rollback".into(), RolledBack),
            ("blocked".into(), RolledBack),
            ("cancel".into(), NotSubmitted),
            ("detach".into(), Finalized),
            ("lost".into(), Acknowledged),
            ("hidden".into(), Finalized),
            ("unknown".into(), Indeterminate),
        ]
    );
    let limit = std::time::Duration::from_secs(30);
    tokio::time::timeout(limit, gated_creates(config.clone())).await??;
    tokio::time::timeout(limit, transaction_ended_by_a_trigger(dsn, config)).await??;
    server.cleanup()?;
    Ok(())
}

async fn gated_creates(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    use ExternalCreateOutcome::*;
    let journal = Arc::new(Journal::default());
    let db = database(config.clone(), &journal);
    let mut events = db.ensure_event_sender::<LineChangedEvent>().subscribe();
    let schema = schema_builder(db.clone()).data(journal.clone()).finish();
    let run = |token| schema.execute(request(token, "gated", "fresh"));

    let setup = journal.reserve("setup");
    refused(run("setup").await);
    assert!(setup.watch.get().is_none());
    let transfer = journal.reserve("transfer");
    refused(run("transfer").await);
    assert_eq!(transfer.status(), MssqlCommitStatus::Prevented);
    assert_eq!(journal.transforms.load(SeqCst), 0);
    assert_eq!(journal.hooks.load(SeqCst), 0);

    for token in ["fail-check", "deny", "cancel-check"] {
        let reservation = journal.reserve(token);
        let mut pending = Box::pin(run(token));
        tokio::select! {
            result = &mut pending => panic!("ended before final check: {result:?}"),
            () = journal.paused.notified() => {}
        }
        assert_eq!(reservation.status(), MssqlCommitStatus::Pending);
        assert!(!reservation.decided.load(SeqCst));
        if token == "cancel-check" {
            drop(pending);
        } else {
            // Even a successful asynchronous check cannot override revocation.
            reservation.revoked.store(true, SeqCst);
            journal.resume.notify_one();
            refused(pending.await);
        }
        assert_eq!(reservation.decided.load(SeqCst), token == "deny");
        assert_eq!(reservation.status(), MssqlCommitStatus::Prevented);
    }
    assert!(events.try_recv().is_err());
    assert_eq!(journal.notifications.load(SeqCst), 0);
    assert_eq!(
        *journal.outcomes.lock().unwrap(),
        [
            ("setup".into(), RolledBack),
            ("transfer".into(), RolledBack),
            ("fail-check".into(), RolledBack),
            ("deny".into(), RolledBack),
            ("cancel-check".into(), NotSubmitted),
        ]
    );
    // The same row key must still be available after all five refusals.
    let success = journal.reserve("allowed");
    assert_eq!(check(run("allowed").await)["replayed"], false);
    events.try_recv()?;
    assert_eq!(success.status(), MssqlCommitStatus::Acknowledged);
    success.revoked.store(true, SeqCst);
    assert_eq!(check(run("allowed").await)["replayed"], true);
    assert!(events.try_recv().is_err());
    assert_eq!(journal.notifications.load(SeqCst), 1);
    assert_eq!(
        journal.outcomes.lock().unwrap().last(),
        Some(&("allowed".into(), Finalized))
    );
    let in_flight = journal.reserve("in-flight");
    commit_reply(config, &journal, Some(&in_flight)).await?;
    assert_eq!(in_flight.status(), MssqlCommitStatus::Acknowledged);
    assert!(!in_flight.held.load(SeqCst));
    assert_eq!(
        journal.outcomes.lock().unwrap().last(),
        Some(&("in-flight".into(), Finalized))
    );
    Ok(())
}

/// A trigger that ends the create's transaction leaves nothing to confirm,
/// whether the create is then refused or committed.
async fn transaction_ended_by_a_trigger(
    dsn: &str,
    config: Config,
) -> Result<(), Box<dyn std::error::Error>> {
    execute_batch(
        dsn,
        "CREATE TRIGGER lines_end ON lines AFTER INSERT AS BEGIN \
         DECLARE @line NVARCHAR(40) = (SELECT line_no FROM inserted); \
         IF @line LIKE N'commits%' COMMIT TRANSACTION; \
         IF @line LIKE N'replaces%' BEGIN COMMIT TRANSACTION; BEGIN TRANSACTION; END; \
         IF @line LIKE N'reverts%' ROLLBACK TRANSACTION; \
         END",
    )
    .await?;
    let journal = Arc::new(Journal::default());
    let db = database(config, &journal);
    let mut events = db.ensure_event_sender::<LineChangedEvent>().subscribe();
    let schema = schema_builder(db.clone()).data(journal.clone()).finish();
    let replaced = journal.reserve("replaced");
    use ExternalCreateOutcome::*;
    for (token, line, outcome, durable) in [
        // The server raises error 3609, which refuses the create.
        ("committed", "commits", Indeterminate, true),
        ("reverted", "reverts", Indeterminate, false),
        // No error: the After hook refuses, then nothing does.
        ("rollback", "replaces-1", Indeterminate, true),
        ("replaced", "replaces-2", Indeterminate, true),
        // The same hook and an untouched transaction.
        ("rollback", "keeps", RolledBack, false),
    ] {
        journal.entries.lock().unwrap().remove(token);
        refused(schema.execute(request(token, line, "x")).await);
        let last = journal.outcomes.lock().unwrap().last().cloned();
        assert_eq!(last, Some((token.into(), outcome)), "{line}");
        let sql = format!("SELECT note FROM lines WHERE line_no = '{line}'");
        let rows = db.pool().fetch_rows(&sql, &[]).await?;
        assert_eq!(rows.len(), usize::from(durable), "{line}");
        // The claim stays pending: no receipt was finalized.
        assert!(journal.entries.lock().unwrap()[token].1.is_none(), "{line}");
    }
    assert_eq!(replaced.status(), MssqlCommitStatus::Unknown);
    assert!(events.try_recv().is_err());
    assert_eq!(journal.notifications.load(SeqCst), 0);
    execute_batch(dsn, "DROP TRIGGER lines_end").await?;
    Ok(())
}

// Control the commit reply on a single owned connection. Either discard it
// or hold it until the request is dropped, then let the detached driver finish.
async fn commit_reply(
    mut config: Config,
    journal: &Arc<Journal>,
    cancel: Option<&Reservation>,
) -> Result<(), Box<dyn std::error::Error>> {
    use graphql_orm::futures::io::{AsyncReadExt, AsyncWriteExt, copy};
    use graphql_orm::tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
    use tokio::net::{TcpListener, TcpStream};
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let target = config.get_addr();
    config.port(listener.local_addr()?.port());
    let proxy = async {
        let (mut client, _) = listener.accept().await?;
        let mut server = TcpStream::connect(target).await?;
        let (requests, replies) = client.split();
        let (input, output) = server.split();
        let mut input = input.compat();
        let mut output = output.compat_write();
        let mut replies = replies.compat_write();
        tokio::select! {
            result = copy(requests.compat(), &mut output) => panic!("client closed: {result:?}"),
            result = async {
                let mut buf = [0;8192];
                loop {
                    let n = input.read(&mut buf).await?;
                    assert_ne!(n,0);
                    if journal.hold_reply.swap(false, SeqCst) {
                        if cancel.is_none() {
                            return Ok::<_,std::io::Error>(());
                        }
                        journal.paused.notify_one();
                        journal.resume.notified().await;
                    }
                    replies.write_all(&buf[..n]).await?;
                }
            } => result,
        }
    };
    let db = database(config, journal);
    let schema = schema_builder(db.clone()).data(journal.clone()).finish();
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        if let Some(reservation) = cancel {
            let caller = async {
                let mut pending = Box::pin(schema.execute(request("in-flight", "f", "pending")));
                tokio::select! {
                    result = &mut pending => panic!("ended before cancellation: {result:?}"),
                    () = journal.paused.notified() => {}
                }
                drop(pending);
                assert_eq!(reservation.status(), MssqlCommitStatus::InFlight);
                assert!(reservation.held.load(SeqCst));
                journal.resume.notify_one();
                db.drain_detached_writes().await;
            };
            tokio::select! {
                result = proxy => panic!("connection ended early: {result:?}"),
                () = caller => {}
            }
        } else {
            let (result, response) =
                tokio::join!(proxy, schema.execute(request("unknown", "e", "uncertain")));
            result?;
            refused(response);
        }
        Ok::<_, std::io::Error>(())
    })
    .await??;
    Ok(())
}
