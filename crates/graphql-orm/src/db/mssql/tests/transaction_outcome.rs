//! Outcomes of `Database::transaction_with_outcome` against a scripted TDS
//! endpoint, where every answer and every loss of the connection is exact.

use super::*;
use crate::db::Database;
use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
use crate::graphql::orm::{MssqlBackend, MutationContext, TransactionError, TransactionMode};
use futures::FutureExt;
use futures::future::BoxFuture;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::{Barrier, Notify, oneshot};

use MssqlTransactionOutcome::{Committed, NotStarted, RolledBack, Unknown};

/// A request as the endpoint classifies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The session reset of a new connection, or of a plain rollback.
    Reset,
    Begin,
    /// A callback's statement.
    Statement,
    Rollback,
    Commit,
}

/// How the endpoint answers one request.
#[derive(Clone, Copy, Debug)]
enum Answer {
    Done,
    /// One row with one INT column of this name.
    Row(&'static str, i32),
    /// Two rows of the expected column.
    TwoRows,
    /// Half of the confirming response, then a closed connection.
    Truncated,
    /// A server error of this number and severity.
    Error(u32, u8),
    Close,
    /// No answer at all; the connection stays open.
    Silence,
}

const CONFIRMED: Answer = Answer::Row(ROLLED_BACK_COLUMN, 1);

#[derive(Clone)]
struct Request {
    session: usize,
    step: Step,
    body: Vec<u8>,
}

/// Whether a request carries `text`, at any alignment.
fn carries(body: &[u8], text: &str) -> bool {
    let needle = text
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    body.windows(needle.len()).any(|window| window == needle)
}

fn classify(packet: u8, body: &[u8]) -> Step {
    if packet != 0x01 {
        Step::Statement
    } else if carries(body, "BEGIN TRANSACTION;") {
        Step::Begin
    } else if carries(body, "COMMIT TRANSACTION;") {
        Step::Commit
    } else if carries(body, ROLLED_BACK_COLUMN) {
        Step::Rollback
    } else {
        assert!(carries(body, SESSION_RESET), "unexpected batch");
        Step::Reset
    }
}

fn int_rows(name: &str, values: &[i32]) -> Vec<u8> {
    let mut tokens = vec![0x81, 1, 0, 0, 0, 0, 0, 0, 0, 0x38];
    tokens.push(u8::try_from(name.len()).unwrap());
    tokens.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
    for value in values {
        tokens.push(0xD1);
        tokens.extend(value.to_le_bytes());
    }
    tokens.extend([0xFD, 0x10, 0, 0, 0]);
    tokens.extend(u64::try_from(values.len()).unwrap().to_le_bytes());
    tokens
}

fn server_error(number: u32, class: u8) -> Vec<u8> {
    let message = "scripted".encode_utf16().collect::<Vec<_>>();
    let mut body = number.to_le_bytes().to_vec();
    body.extend([1, class]);
    body.extend(u16::try_from(message.len()).unwrap().to_le_bytes());
    body.extend(message.iter().flat_map(|unit| unit.to_le_bytes()));
    body.extend([0, 0]); // server and procedure names
    body.extend(1u32.to_le_bytes());
    let mut tokens = vec![0xAA];
    tokens.extend(u16::try_from(body.len()).unwrap().to_le_bytes());
    tokens.extend(body);
    tokens.extend([0xFD, 0x02, 0, 0, 0]);
    tokens.extend(0u64.to_le_bytes());
    tokens
}

type Script = dyn Fn(&Request) -> Answer + Send + Sync;

struct Endpoint {
    port: u16,
    requests: Arc<Mutex<Vec<Request>>>,
    /// Signalled when a request is left without an answer.
    silent: Arc<Notify>,
    /// Signalled when a session ends, whichever side closed it.
    closed: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Endpoint {
    async fn start(script: impl Fn(&Request) -> Answer + Send + Sync + 'static) -> Self {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let silent = Arc::new(Notify::new());
        let closed = Arc::new(Notify::new());
        let script: Arc<Script> = Arc::new(script);
        let task = tokio::spawn({
            let (requests, silent, closed) = (requests.clone(), silent.clone(), closed.clone());
            async move {
                let mut sessions = tokio::task::JoinSet::new();
                let mut session = 0;
                while let Ok((stream, _)) = listener.accept().await {
                    session += 1;
                    let stream = tokio_util::compat::TokioAsyncReadCompatExt::compat(stream);
                    let served = serve(
                        stream,
                        session,
                        script.clone(),
                        requests.clone(),
                        silent.clone(),
                    );
                    let closed = closed.clone();
                    sessions.spawn(async move {
                        let _ = served.await;
                        closed.notify_one();
                    });
                }
            }
        });
        Self {
            port,
            requests,
            silent,
            closed,
            task,
        }
    }

    fn database(&self) -> Database<MssqlBackend> {
        self.database_with(MssqlPoolOptions::new().query_timeout(None))
    }

    /// Only silence needs a timeout. Elsewhere one could end a slow run early.
    fn database_answering(&self, answer: Answer) -> Database<MssqlBackend> {
        let timeout = matches!(answer, Answer::Silence).then_some(Duration::from_secs(2));
        self.database_with(MssqlPoolOptions::new().query_timeout(timeout))
    }

    fn database_with(&self, options: MssqlPoolOptions) -> Database<MssqlBackend> {
        let options = options
            .connect_timeout(Duration::from_secs(5))
            .transport(MssqlTransportPolicy::verified().insecure_allow_login_only_encryption());
        Database::<MssqlBackend>::builder(MssqlPool::with_options_external_writable(
            endpoint_config(self.port),
            options,
        ))
        .schema_policy(crate::graphql::orm::SchemaPolicy::ExternalWritable)
        .build()
    }

    /// The steps of one session after the reset that opened it.
    fn steps(&self, session: usize) -> Vec<Step> {
        let requests = self.requests.lock().unwrap();
        let mut steps = requests
            .iter()
            .filter(|request| request.session == session)
            .map(|request| request.step);
        assert_eq!(steps.next(), Some(Step::Reset));
        steps.collect()
    }

    fn sessions(&self) -> usize {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .map(|request| request.session)
            .max()
            .unwrap_or(0)
    }

    fn count(&self, step: Step) -> usize {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|request| request.step == step)
            .count()
    }
}

async fn serve(
    mut stream: FakeStream,
    session: usize,
    script: Arc<Script>,
    requests: Arc<Mutex<Vec<Request>>>,
    silent: Arc<Notify>,
) -> std::io::Result<()> {
    use futures::io::AsyncWriteExt;
    read_tds_login(&mut stream).await?;
    write_tds_message(&mut stream, 0x04, &tds_done()).await?;
    loop {
        let (packet, body) = read_tds_request(&mut stream).await?;
        let request = Request {
            session,
            step: classify(packet, &body),
            body,
        };
        requests.lock().unwrap().push(request.clone());
        let tokens = match script(&request) {
            Answer::Done => tds_done(),
            Answer::Row(name, value) => int_rows(name, &[value]),
            Answer::TwoRows => int_rows(ROLLED_BACK_COLUMN, &[1, 1]),
            Answer::Error(number, class) => server_error(number, class),
            Answer::Close => return Ok(()),
            Answer::Silence => {
                silent.notify_one();
                continue;
            }
            Answer::Truncated => {
                // The whole row arrives; the end of the message never does.
                let mut tokens = int_rows(ROLLED_BACK_COLUMN, &[1]);
                tokens.truncate(tokens.len() - 13);
                let length = u16::try_from(tokens.len() + 8).unwrap();
                let mut packet = vec![0x04, 0x00];
                packet.extend(length.to_be_bytes());
                packet.extend([0, 0, 1, 0]);
                packet.extend(tokens);
                stream.write_all(&packet).await?;
                return stream.flush().await;
            }
        };
        write_tds_message(&mut stream, 0x04, &tokens).await?;
    }
}

fn endpoint_config(port: u16) -> Config {
    let mut config = Config::new();
    config.host("127.0.0.1");
    config.port(port);
    config.authentication(tiberius::AuthMethod::sql_server("owned", "owned"));
    config.encryption(tiberius::EncryptionLevel::NotSupported);
    config
}

/// The answers of a healthy server.
fn healthy(request: &Request) -> Answer {
    match request.step {
        Step::Rollback => CONFIRMED,
        _ => Answer::Done,
    }
}

/// A healthy server except for one step.
fn only(step: Step, answer: Answer) -> impl Fn(&Request) -> Answer + Send + Sync + 'static {
    move |request| {
        if request.step == step {
            answer
        } else {
            healthy(request)
        }
    }
}

type Context<'a> = MutationContext<'a, MssqlBackend>;

const WRITE: &str = "UPDATE owned SET units = 1";

/// The error a host callback authors, which every outcome must hand back.
fn refusal() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::ConstraintViolation, "the host refused")
}

/// Write one statement, ignore whether it worked, then refuse.
fn write_and_refuse<'tx>(tx: &'tx mut Context<'_>) -> BoxFuture<'tx, Result<(), OrmPublicError>> {
    Box::pin(async move {
        let _ = tx.execute(WRITE, &[]).await;
        Err(refusal())
    })
}

fn write_and_accept<'tx>(tx: &'tx mut Context<'_>) -> BoxFuture<'tx, Result<u8, OrmPublicError>> {
    Box::pin(async move {
        tx.execute(WRITE, &[]).await.map_err(|_| refusal())?;
        Ok(7)
    })
}

#[track_caller]
fn assert_refusal<T: std::fmt::Debug>(result: Result<T, TransactionError>) {
    match result {
        Err(TransactionError::Rejected(error)) => {
            assert_eq!(error.code, OrmErrorCode::ConstraintViolation);
            assert_eq!(error.message, refusal().message);
        }
        other => panic!("the callback's own error was replaced: {other:?}"),
    }
}

async fn refuse(database: &Database<MssqlBackend>) -> MssqlTransactionOutcome {
    let (result, outcome) = bounded(database.transaction_with_outcome(
        TransactionMode::Default,
        None,
        write_and_refuse,
    ))
    .await;
    assert_refusal(result);
    outcome
}

/// A lost wakeup must fail a test, not hang it.
async fn bounded<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), work)
        .await
        .expect("the scripted exchange did not finish")
}

#[tokio::test]
async fn a_confirmed_rollback_keeps_the_error_and_the_connection() {
    let endpoint = Endpoint::start(healthy).await;
    let database = endpoint.database();
    for mode in [TransactionMode::Default, TransactionMode::StateMachine] {
        let (result, outcome) = database
            .transaction_with_outcome(mode, None, write_and_refuse)
            .await;
        assert_refusal(result);
        assert_eq!(outcome, RolledBack);
    }
    // A retryable refusal keeps its classification and is not retried.
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let (result, outcome) = database
        .transaction_with_outcome(TransactionMode::Default, None, move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err::<(), _>(refusal().retryable()) })
        })
        .await;
    assert!(matches!(result, Err(TransactionError::Retryable(_))));
    assert_eq!((outcome, calls.load(Ordering::SeqCst)), (RolledBack, 1));
    use Step::{Begin, Rollback, Statement};
    assert_eq!(
        endpoint.steps(1),
        [
            Begin, Statement, Rollback, Begin, Statement, Rollback, Begin, Rollback
        ]
    );
    assert_eq!(endpoint.sessions(), 1, "the connection was reused");
}

#[tokio::test]
async fn an_unproven_rollback_is_unknown_and_never_repeated() {
    for (answer, reused) in [
        // The connection ends before, during or without the answer.
        (Answer::Close, false),
        (Answer::Truncated, false),
        (Answer::Silence, false),
        // The server failed the batch, or answered something else.
        (Answer::Error(50000, 16), false),
        (Answer::Error(596, 21), false),
        (Answer::Done, false),
        (Answer::TwoRows, false),
        (Answer::Row("other", 1), false),
        // The session is clean, but the transaction had already ended.
        (Answer::Row(ROLLED_BACK_COLUMN, 0), true),
    ] {
        let first = AtomicBool::new(true);
        let endpoint = Endpoint::start(move |request| {
            if request.step == Step::Rollback && first.swap(false, Ordering::SeqCst) {
                answer
            } else {
                healthy(request)
            }
        })
        .await;
        let database = endpoint.database_answering(answer);
        assert_eq!(refuse(&database).await, Unknown, "{answer:?}");
        assert_eq!(endpoint.count(Step::Rollback), 1, "{answer:?}");
        // The next call reports its own transaction.
        assert_eq!(refuse(&database).await, RolledBack, "{answer:?}");
        let sessions = if reused { 1 } else { 2 };
        assert_eq!(endpoint.sessions(), sessions, "{answer:?}");
    }
}

#[tokio::test]
async fn a_connection_lost_in_a_statement_never_confirms() {
    use crate::graphql::orm::TransactionCommitOutcome;
    for answer in [Answer::Close, Answer::Silence, Answer::Error(596, 21)] {
        let endpoint = Endpoint::start(only(Step::Statement, answer)).await;
        let database = endpoint.database_answering(answer);
        let (result, outcome) = bounded(database.transaction_with_outcome(
            TransactionMode::Default,
            None,
            write_and_refuse,
        ))
        .await;
        // The error variant alone cannot tell this from a real rollback.
        assert_eq!(
            result.as_ref().unwrap_err().commit_outcome(),
            TransactionCommitOutcome::RolledBack
        );
        assert_refusal(result);
        assert_eq!(outcome, Unknown, "{answer:?}");
        assert_eq!(endpoint.steps(1), [Step::Begin, Step::Statement]);

        // A callback that hides the loss cannot commit either.
        let (result, outcome) =
            bounded(
                database.transaction_with_outcome(TransactionMode::Default, None, |tx| {
                    Box::pin(async move {
                        let _ = tx.execute(WRITE, &[]).await;
                        Ok(())
                    })
                }),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(outcome, Unknown, "{answer:?}");
        assert_eq!(endpoint.count(Step::Commit), 0);
    }
}

#[tokio::test]
async fn a_refused_statement_rolls_back_only_while_its_transaction_is_open() {
    for (open, expected) in [(1, RolledBack), (0, Unknown)] {
        let endpoint = Endpoint::start(move |request| match request.step {
            Step::Statement => Answer::Error(1205, 13),
            Step::Rollback => Answer::Row(ROLLED_BACK_COLUMN, open),
            _ => Answer::Done,
        })
        .await;
        let database = endpoint.database();
        assert_eq!(refuse(&database).await, expected);
        // The callback returned `Ok` over the failed statement.
        let (result, outcome) = database
            .transaction_with_outcome(TransactionMode::Default, None, |tx| {
                Box::pin(async move {
                    let _ = tx.execute(WRITE, &[]).await;
                    Ok(())
                })
            })
            .await;
        assert!(result.is_err());
        assert_eq!(outcome, expected);
        assert_eq!(endpoint.count(Step::Commit), 0);
        assert_eq!(endpoint.sessions(), 1);
    }
}

#[tokio::test]
async fn only_an_acknowledged_commit_is_committed() {
    let endpoint = Endpoint::start(healthy).await;
    let (result, outcome) = endpoint
        .database()
        .transaction_with_outcome(TransactionMode::Default, None, write_and_accept)
        .await;
    assert_eq!((result.unwrap(), outcome), (7, Committed));

    for answer in [
        Answer::Close,
        Answer::Truncated,
        Answer::Silence,
        Answer::Error(50000, 16),
        Answer::Error(1205, 13),
    ] {
        let endpoint = Endpoint::start(only(Step::Commit, answer)).await;
        let database = endpoint.database_answering(answer);
        let (result, outcome) = bounded(database.transaction_with_outcome(
            TransactionMode::Default,
            None,
            write_and_accept,
        ))
        .await;
        assert!(result.is_err());
        assert_eq!(outcome, Unknown, "{answer:?}");
        // One commit, no retry, and no rollback that could seem to confirm.
        assert_eq!(
            endpoint.steps(1),
            [Step::Begin, Step::Statement, Step::Commit]
        );
        assert_eq!(endpoint.sessions(), 1);
    }
}

#[tokio::test]
async fn a_refused_commit_gate_is_a_confirmed_rollback() {
    let endpoint = Endpoint::start(healthy).await;
    let (send, watch) = oneshot::channel();
    let (result, outcome) = endpoint
        .database()
        .transaction_with_outcome(TransactionMode::Default, None, move |tx| {
            Box::pin(async move {
                let _ = send.send(tx.set_mssql_commit_gate(|| None::<()>)?);
                Ok(())
            })
        })
        .await;
    assert!(matches!(result, Err(TransactionError::Rejected(_))));
    assert_eq!(outcome, RolledBack);
    assert_eq!(watch.await.unwrap().status(), MssqlCommitStatus::Prevented);
    assert_eq!(endpoint.count(Step::Commit), 0);
}

/// Call with a callback that records that it ran, expecting an error.
async fn attempt(
    ran: Arc<AtomicBool>,
    database: Database<MssqlBackend>,
    mode: TransactionMode,
) -> (TransactionError, MssqlTransactionOutcome) {
    let (result, outcome) =
        bounded(
            database.transaction_with_outcome(mode, None, move |_: &mut Context<'_>| {
                ran.store(true, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            }),
        )
        .await;
    (result.unwrap_err(), outcome)
}

#[tokio::test]
async fn a_transaction_that_never_started_says_so() {
    let ran = Arc::new(AtomicBool::new(false));
    let attempt = |database, mode| attempt(ran.clone(), database, mode);
    let default = TransactionMode::Default;

    // Refused before a connection is used.
    let endpoint = Endpoint::start(healthy).await;
    let (error, outcome) = attempt(endpoint.database(), TransactionMode::ReadSnapshot).await;
    assert_eq!(error.public_error().code, OrmErrorCode::InvalidInput);
    assert_eq!(outcome, NotStarted);
    let read_only =
        Database::<MssqlBackend>::builder(MssqlPool::new(endpoint_config(endpoint.port))).build();
    assert_eq!(attempt(read_only, default).await.1, NotStarted);
    let database = endpoint.database();
    let (nested, inner_ran) = (database.clone(), ran.clone());
    let inner = database
        .transaction_with_outcome(default, None, move |_| {
            Box::pin(async move { Ok(self::attempt(inner_ran, nested, default).await) })
        })
        .await;
    assert_eq!(inner.1, Committed);
    let (error, outcome) = inner.0.unwrap();
    assert_eq!(error.public_error().code, OrmErrorCode::Conflict);
    assert_eq!(outcome, NotStarted);

    // No connection to be had.
    let closed = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let unreachable =
        Database::<MssqlBackend>::builder(MssqlPool::new_external_writable(endpoint_config(port)))
            .build();
    assert_eq!(attempt(unreachable, default).await.1, NotStarted);

    // The server answered the begin batch with an error.
    let refused = Endpoint::start(only(Step::Begin, Answer::Error(50000, 16))).await;
    assert_eq!(attempt(refused.database(), default).await.1, NotStarted);
    assert_eq!(refused.steps(1), [Step::Begin]);

    // Without that answer nothing is known about the server's side.
    for answer in [Answer::Close, Answer::Silence, Answer::Error(596, 21)] {
        let lost = Endpoint::start(only(Step::Begin, answer)).await;
        let database = lost.database_answering(answer);
        assert_eq!(attempt(database, default).await.1, Unknown, "{answer:?}");
    }
    assert!(!ran.load(Ordering::SeqCst), "no refused callback ran");
}

#[tokio::test]
async fn concurrent_calls_each_report_their_own_transaction() {
    let endpoint = Endpoint::start(|request| {
        if request.step == Step::Statement && carries(&request.body, "lose") {
            Answer::Close
        } else {
            healthy(request)
        }
    })
    .await;
    let database = endpoint.database_with(
        MssqlPoolOptions::new()
            .max_connections(9)
            .query_timeout(None),
    );
    let together = Arc::new(Barrier::new(9));
    let calls = (0..9).map(|call| {
        let (database, together) = (database.clone(), together.clone());
        async move {
            let sql = ["UPDATE keep", "UPDATE undo", "UPDATE lose"][call % 3];
            let (result, outcome) = database
                .transaction_with_outcome(TransactionMode::Default, None, move |tx| {
                    Box::pin(async move {
                        // Every transaction is open before any of them ends.
                        together.wait().await;
                        let written = tx.execute(sql, &[]).await;
                        if call % 3 == 0 {
                            written.map_err(|_| refusal())?;
                            Ok(call)
                        } else {
                            Err(refusal())
                        }
                    })
                })
                .await;
            if call % 3 == 0 {
                assert_eq!(result.unwrap(), call);
            } else {
                assert_refusal(result);
            }
            outcome
        }
    });
    let outcomes = bounded(futures::future::join_all(calls)).await;
    assert_eq!(outcomes, [Committed, RolledBack, Unknown].repeat(3));
    assert_eq!(endpoint.sessions(), 9);
}

#[tokio::test]
async fn a_panicking_callback_reports_nothing_and_discards_its_connection() {
    let endpoint = Endpoint::start(healthy).await;
    let database = endpoint.database();
    let call = database.transaction_with_outcome(TransactionMode::Default, None, |tx| {
        Box::pin(async move {
            tx.execute(WRITE, &[]).await.map_err(|_| refusal())?;
            if true {
                std::panic::panic_any("host panic");
            }
            Ok(())
        })
    });
    let panic = bounded(std::panic::AssertUnwindSafe(call).catch_unwind())
        .await
        .expect_err("the panic reaches the caller, without an outcome");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"host panic"));
    bounded(endpoint.closed.notified()).await;
    assert_eq!(endpoint.steps(1), [Step::Begin, Step::Statement]);
    assert_eq!(refuse(&database).await, RolledBack);
    assert_eq!(endpoint.sessions(), 2);
}

#[tokio::test]
async fn a_dropped_call_reports_nothing_and_discards_its_connection() {
    // Lost while the callback, the rollback or the commit waits.
    for step in [Step::Statement, Step::Rollback, Step::Commit] {
        let endpoint = Endpoint::start(move |request| {
            if request.session == 1 && request.step == step {
                Answer::Silence
            } else {
                healthy(request)
            }
        })
        .await;
        let database = endpoint.database();
        let commit = step == Step::Commit;
        let (send, watch) = oneshot::channel();
        let mut call = Box::pin(database.transaction_with_outcome(
            TransactionMode::Default,
            None,
            move |tx| {
                Box::pin(async move {
                    let _ = send.send(tx.set_mssql_commit_gate(|| Some(()))?);
                    let _ = tx.execute(WRITE, &[]).await;
                    if commit { Ok(()) } else { Err(refusal()) }
                })
            },
        ));
        bounded(async {
            tokio::select! {
                (result, outcome) = &mut call => panic!("ended early: {result:?} {outcome:?}"),
                () = endpoint.silent.notified() => {}
            }
        })
        .await;
        drop(call);
        bounded(endpoint.closed.notified()).await;
        // A gate's watch is what survives: never evidence of a rollback.
        let status = watch.await.unwrap().status();
        if commit {
            assert_eq!(status, MssqlCommitStatus::Unknown);
        } else {
            assert_eq!(status, MssqlCommitStatus::Prevented);
        }
        assert_eq!(refuse(&database).await, RolledBack);
        assert_eq!(endpoint.sessions(), 2, "{step:?}");
        assert!(endpoint.count(step) >= 1);
    }
}

#[tokio::test]
async fn ordinary_transactions_send_the_batches_they_always_sent() {
    let endpoint = Endpoint::start(healthy).await;
    let database = endpoint.database();
    let result = database
        .transaction(TransactionMode::Default, write_and_refuse)
        .await;
    assert_refusal(result);
    assert_eq!(refuse(&database).await, RolledBack);
    let requests = endpoint.requests.lock().unwrap();
    let sent = |step: Step| {
        requests
            .iter()
            .filter(|request| request.step == step)
            .collect::<Vec<_>>()
    };
    let [ordinary, reported] = sent(Step::Begin)[..] else {
        panic!("two transactions began");
    };
    // The reported begin is the ordinary one followed by its lock.
    let lock = HOLD_OUTCOME_LOCK
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    assert!(!carries(&ordinary.body, "graphql_orm_transaction_outcome"));
    let expected = [ordinary.body.as_slice(), &lock].concat();
    assert_eq!(reported.body, expected);
    // The ordinary rollback is the plain session reset, byte for byte.
    let [opened, rolled_back] = sent(Step::Reset)[..] else {
        panic!("one reset opened the connection and one ended the transaction");
    };
    assert_eq!(opened.body, rolled_back.body);
    assert_eq!(sent(Step::Rollback).len(), 1);
}
