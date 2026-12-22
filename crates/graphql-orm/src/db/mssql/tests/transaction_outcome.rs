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
    /// Reading the id of a transaction that has already begun.
    Identify,
    /// A callback's statement.
    Statement,
    Rollback,
    Commit,
}

/// How the endpoint answers one request.
#[derive(Clone, Copy, Debug)]
enum Answer {
    Done,
    /// The begin batch's row, with this transaction id.
    Begun(Option<i64>),
    /// An ending batch's row: a transaction id and the open count.
    Ended(Option<i64>, i32),
    /// The row that proves the end, under other column names.
    Renamed,
    /// The row that proves the end, twice.
    TwoRows,
    /// Most of the row that proves the end, then a closed connection.
    Truncated,
    /// A server error of this number and severity.
    Error(u32, u8),
    Close,
    /// No answer at all; the connection stays open.
    Silence,
}

const ENDED: [&str; 2] = [transaction_column!(), open_column!()];

#[derive(Clone)]
struct Request {
    session: usize,
    step: Step,
    /// The id of the transaction the session began last, unique to it.
    transaction: i64,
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
    } else if carries(body, open_column!()) {
        Step::Rollback
    } else if carries(body, transaction_column!()) {
        Step::Identify
    } else {
        assert!(carries(body, SESSION_RESET), "unexpected batch");
        Step::Reset
    }
}

/// Rows of nullable `BIGINT` columns; the last of several is an `INT`.
fn rows(names: &[&str], values: &[Option<i64>], count: u64) -> Vec<u8> {
    let width = |column: usize| if column == 1 { 4 } else { 8 };
    let mut tokens = vec![0x81, u8::try_from(names.len()).unwrap(), 0];
    for (column, name) in names.iter().enumerate() {
        tokens.extend([0, 0, 0, 0, 0, 0, 0x26, width(column)]);
        tokens.push(u8::try_from(name.len()).unwrap());
        tokens.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
    }
    let mut row = vec![0xD1];
    for (column, value) in values.iter().enumerate() {
        match value {
            Some(value) => {
                let width = width(column);
                row.push(width);
                row.extend(&value.to_le_bytes()[..usize::from(width)]);
            }
            None => row.push(0),
        }
    }
    for _ in 0..count {
        tokens.extend(&row);
    }
    tokens.extend([0xFD, 0x10, 0, 0, 0]);
    tokens.extend(count.to_le_bytes());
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
    let mut transaction = i64::try_from(session).unwrap() << 33;
    loop {
        let (packet, body) = read_tds_request(&mut stream).await?;
        let step = classify(packet, &body);
        transaction += i64::from(step == Step::Begin);
        let request = Request {
            session,
            step,
            transaction,
            body,
        };
        requests.lock().unwrap().push(request.clone());
        let tokens = match script(&request) {
            Answer::Done => tds_done(),
            Answer::Begun(id) => rows(&ENDED[..1], &[id], 1),
            Answer::Ended(id, open) => rows(&ENDED, &[id, Some(open.into())], 1),
            Answer::Renamed => rows(&["other", "names"], &[Some(transaction), Some(0)], 1),
            Answer::TwoRows => rows(&ENDED, &[Some(transaction), Some(0)], 2),
            Answer::Error(number, class) => server_error(number, class),
            Answer::Close => return Ok(()),
            Answer::Silence => {
                silent.notify_one();
                continue;
            }
            Answer::Truncated => {
                // The whole row arrives; the end of the message never does.
                let mut tokens = rows(&ENDED, &[Some(transaction), Some(0)], 1);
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
        Step::Begin if carries(&request.body, transaction_column!()) => {
            Answer::Begun(Some(request.transaction))
        }
        Step::Identify => Answer::Begun(Some(request.transaction)),
        Step::Rollback | Step::Commit if carries(&request.body, open_column!()) => {
            Answer::Ended(Some(request.transaction), 0)
        }
        _ => Answer::Done,
    }
}

/// Answers that end the batch without proving what it ended, and whether the
/// connection may serve another request.
const UNPROVEN: [(Answer, bool); 6] = [
    // Not the answer of this batch.
    (Answer::Done, false),
    (Answer::Renamed, false),
    (Answer::TwoRows, false),
    // No transaction was open, or another one was. The id of the first
    // transaction of the first session is known in advance.
    (Answer::Ended(None, 0), true),
    (Answer::Ended(Some(FIRST - 1), 0), true),
    // The right transaction, but one is still open.
    (Answer::Ended(Some(FIRST), 1), true),
];

/// The id of the first transaction on the first session.
const FIRST: i64 = (1 << 33) + 1;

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
    let failed = [
        // The connection ends before, during or without the answer.
        (Answer::Close, false),
        (Answer::Truncated, false),
        (Answer::Silence, false),
        // The server failed the batch.
        (Answer::Error(50000, 16), false),
        (Answer::Error(596, 21), false),
    ];
    for (answer, reused) in failed.into_iter().chain(UNPROVEN) {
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
    for (open, expected) in [(true, RolledBack), (false, Unknown)] {
        let endpoint = Endpoint::start(move |request| match request.step {
            Step::Statement => Answer::Error(1205, 13),
            Step::Rollback if !open => Answer::Ended(None, 0),
            _ => healthy(request),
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
async fn a_commit_of_another_transaction_is_unknown_and_keeps_the_result() {
    for (answer, reused) in UNPROVEN {
        let endpoint = Endpoint::start(move |request| {
            if request.step == Step::Commit && request.transaction == FIRST {
                answer
            } else {
                healthy(request)
            }
        })
        .await;
        let database = endpoint.database();
        // The batch succeeded, so the result is that of `transaction_with_auth`.
        for expected in [Unknown, Committed] {
            let (result, outcome) = bounded(database.transaction_with_outcome(
                TransactionMode::Default,
                None,
                write_and_accept,
            ))
            .await;
            assert_eq!((result.unwrap(), outcome), (7, expected), "{answer:?}");
        }
        let sessions = if reused { 1 } else { 2 };
        assert_eq!(endpoint.sessions(), sessions, "{answer:?}");
    }
}

/// A server without `CURRENT_TRANSACTION_ID` runs the work and proves nothing.
#[tokio::test]
async fn a_transaction_without_an_id_is_never_claimed() {
    for answer in [Answer::Begun(None), Answer::Done, Answer::TwoRows] {
        let endpoint = Endpoint::start(only(Step::Begin, answer)).await;
        let database = endpoint.database();
        assert_eq!(refuse(&database).await, Unknown, "{answer:?}");
        let (result, outcome) = database
            .transaction_with_outcome(TransactionMode::Default, None, write_and_accept)
            .await;
        assert_eq!((result.unwrap(), outcome), (7, Unknown), "{answer:?}");
        // It is ended by the batches of an ordinary transaction.
        use Step::{Begin, Commit, Reset, Statement};
        assert_eq!(
            endpoint.steps(1),
            [Begin, Statement, Reset, Begin, Statement, Commit],
            "{answer:?}"
        );
        let requests = endpoint.requests.lock().unwrap();
        assert!(!carries(
            &requests.last().unwrap().body,
            "CURRENT_TRANSACTION_ID"
        ));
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
    let result = database
        .transaction(TransactionMode::Default, write_and_accept)
        .await;
    assert_eq!(result.unwrap(), 7);
    assert_eq!(refuse(&database).await, RolledBack);
    let requests = endpoint.requests.lock().unwrap();
    let sent = |step: Step| {
        requests
            .iter()
            .filter(|request| request.step == step)
            .map(|request| request.body.as_slice())
            .collect::<Vec<_>>()
    };
    let utf16 = |text: &str| {
        text.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    };
    let [first, second, reported] = sent(Step::Begin)[..] else {
        panic!("three transactions began");
    };
    assert_eq!(first, second);
    assert!(!carries(first, transaction_column!()));
    // The reported begin is the ordinary one, which then reads its id.
    assert_eq!(reported, [first, &utf16(IDENTIFY_BEGUN)].concat());
    // The ordinary batches carry their constant and nothing after it.
    let [opened, rolled_back] = sent(Step::Reset)[..] else {
        panic!("one reset opened the connection and one ended the transaction");
    };
    assert_eq!(opened, rolled_back);
    assert!(rolled_back.ends_with(&utf16(SESSION_RESET)));
    let [committed] = sent(Step::Commit)[..] else {
        panic!("one transaction committed");
    };
    let headers = rolled_back.len() - utf16(SESSION_RESET).len();
    assert_eq!(committed[headers..], utf16(COMMIT_AND_RESET));
    assert_eq!(sent(Step::Rollback).len(), 1);
}

/// Every state an external create's driver transaction published.
#[derive(Default)]
struct Evidence(Mutex<Vec<ExternalCreateOutcome>>);

impl ExternalProgress for Evidence {
    fn publish(&self, outcome: ExternalCreateOutcome) {
        self.0.lock().unwrap().push(outcome);
    }
}

/// End an external create's transaction against a script.
async fn external(
    commit: bool,
    script: impl Fn(&Request) -> Answer + Send + Sync + 'static,
) -> (crate::Result<()>, Vec<ExternalCreateOutcome>) {
    let endpoint = Endpoint::start(script).await;
    let database = endpoint.database();
    let begun = database
        .pool()
        .begin_transaction(TransactionMode::Default, None);
    let mut transaction = begun.await.unwrap();
    transaction.identify().await.unwrap();
    let evidence = Arc::new(Evidence::default());
    transaction.external_create = Some(evidence.clone());
    transaction.execute(WRITE, &[]).await.unwrap();
    let ended = if commit {
        transaction.commit().await
    } else {
        transaction.rollback().await
    };
    let evidence = evidence.0.lock().unwrap().clone();
    (ended, evidence)
}

#[tokio::test]
async fn an_external_create_claims_only_the_transaction_it_began() {
    use ExternalCreateOutcome::{Acknowledged, Indeterminate, RolledBack};
    let (ended, evidence) = external(false, healthy).await;
    assert_eq!((ended.is_ok(), evidence), (true, vec![RolledBack]));
    let (ended, evidence) = external(true, healthy).await;
    let committed = vec![Indeterminate, Acknowledged];
    assert_eq!((ended.is_ok(), evidence), (true, committed));

    for (answer, _) in UNPROVEN {
        let (ended, evidence) = external(false, only(Step::Rollback, answer)).await;
        assert_eq!(evidence, [Indeterminate], "{answer:?}");
        assert!(ended.is_ok(), "{answer:?}");
        // An error keeps the claim from being finalized.
        let (ended, evidence) = external(true, only(Step::Commit, answer)).await;
        assert_eq!(evidence, [Indeterminate], "{answer:?}");
        assert!(ended.is_err(), "{answer:?}");
    }

    // Without transaction ids the work stands and nothing is claimed.
    for commit in [false, true] {
        let (ended, evidence) = external(commit, only(Step::Identify, Answer::Begun(None))).await;
        assert_eq!((ended.is_ok(), evidence), (true, vec![Indeterminate]));
    }
}

async fn answer(client: &mut MssqlClient, sql: &str) -> crate::Result<Vec<Vec<tiberius::Row>>> {
    run_batch(client, sql)
        .await
        .map_err(|failure| failure.error)
}

#[tokio::test]
#[ignore = "requires Docker for an owned SQL Server"]
async fn the_server_side_of_the_proof_fails_closed() {
    let mut owned = owned_mssql::OwnedSqlServer::start().await.unwrap();
    let pool = MssqlPool::connect_ado_external_writable(&owned.connection_string)
        .await
        .unwrap();
    let mut lease = pool.acquire().await.unwrap();
    let client = &mut lease.client;

    // Every server has XACT_ABORT, but not every one has the function. Its
    // absence reads as NULL and neither dooms the transaction nor changes the
    // session.
    let read = read_transaction_id_sql!("NO_SUCH_FUNCTION");
    let absent = format!(
        "SET XACT_ABORT ON; BEGIN TRANSACTION; {read} \
         SELECT @gorm_transaction AS id, CAST(XACT_STATE() AS INT) AS state, \
         @@OPTIONS & 16384 AS abort; ROLLBACK TRANSACTION; SET XACT_ABORT OFF;"
    );
    let results = answer(client, &absent).await.unwrap();
    let row = only_row(&results, &["id", "state", "abort"]).unwrap();
    assert_eq!(row.get::<i64, _>("id"), None);
    assert_eq!(row.get::<i32, _>("state"), Some(1));
    assert_eq!(row.get::<i32, _>("abort"), Some(16384));

    // The begin batch and both ending batches agree on one transaction.
    for (ending, count) in [(IDENTIFIED_ROLLBACK, 0), (IDENTIFIED_COMMIT, 1)] {
        answer(
            client,
            "IF OBJECT_ID(N'dbo.proof') IS NULL CREATE TABLE dbo.proof (id INT)",
        )
        .await
        .unwrap();
        let begin = format!("BEGIN TRANSACTION; {IDENTIFY_BEGUN}");
        let begun = begun_transaction(&answer(client, &begin).await.unwrap());
        assert!(begun.is_some());
        answer(client, "INSERT dbo.proof VALUES (1)").await.unwrap();
        let ended = ended_transaction(&answer(client, ending).await.unwrap()).unwrap();
        assert_eq!((ended.transaction, ended.open), (begun, 0));
        let rows = answer(client, "SELECT COUNT(*) AS n FROM dbo.proof").await;
        assert_eq!(rows.unwrap()[0][0].get::<i32, _>("n"), Some(count));
        // With no transaction left, neither batch names one.
        if count == 0 {
            let none = ended_transaction(&answer(client, ending).await.unwrap()).unwrap();
            assert_eq!((none.transaction, none.open), (None, 0));
        }
    }

    // Another session bound to the transaction could end it just after it was
    // read. That is an error, never a rollback of the transaction named.
    let raced = IDENTIFIED_ROLLBACK.replacen(
        "IF @gorm_transaction IS NOT NULL",
        "COMMIT TRANSACTION; IF @gorm_transaction IS NOT NULL",
        1,
    );
    assert_ne!(raced, IDENTIFIED_ROLLBACK);
    let raced = answer(client, &format!("BEGIN TRANSACTION; {raced}")).await;
    assert!(raced.is_err());
    drop(lease);
    owned.cleanup().unwrap();
}
