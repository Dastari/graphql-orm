//! The in-flight buffer budget of automatic S3 multipart writes, and the abort
//! of a refused or cancelled write (#1094).
//!
//! Every test owns a loopback server that holds each part response until the
//! test answers it, and a body that counts the bytes the writer has read.

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use bytes::Bytes;
use graphql_orm_storage::{
    BlobPutOptions, BlobStore, S3StorageBackend, S3StorageConfig, StorageByteStream, StorageError,
};

const MIB: usize = 1024 * 1024;
/// The part size of an automatic multipart write without a large size hint.
const PART: usize = 8 * MIB;
/// The largest part body these tests send.
const MAX_FIXTURE_BODY: usize = 40 * MIB;
const KEY: &str = "objects/large.bin";
const UPLOAD: &str = "uploadId=upload-1";
/// How long a held state must not change before it counts as settled.
const SETTLE: Duration = Duration::from_millis(500);
const WAIT: Duration = Duration::from_secs(30);

/// What the server has seen, and how the test has answered it.
#[derive(Default)]
struct Log {
    /// Body length of every part received, by part number.
    parts: BTreeMap<u32, usize>,
    /// Whether to accept or refuse a part. An unanswered part is held.
    answers: BTreeMap<u32, bool>,
    in_flight: usize,
    peak_in_flight: usize,
    completions: usize,
    aborts: usize,
    unexpected: Vec<String>,
    closed: bool,
}

impl Log {
    fn held(&self) -> Vec<u32> {
        self.parts
            .keys()
            .filter(|number| !self.answers.contains_key(number))
            .copied()
            .collect()
    }
}

#[derive(Default)]
struct Shared {
    log: Mutex<Log>,
    changed: Condvar,
    refuse_completion: bool,
}

/// A loopback S3 that serves each connection on its own thread, so that
/// several part requests can be outstanding at once.
struct HoldingS3 {
    endpoint: String,
    shared: Arc<Shared>,
    server: Option<JoinHandle<()>>,
}

impl HoldingS3 {
    fn start(refuse_completion: bool) -> Self {
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("owned loopback listener");
        listener.set_nonblocking(true).expect("nonblocking");
        let endpoint = format!("http://{}", listener.local_addr().expect("address"));
        let shared = Arc::new(Shared {
            refuse_completion,
            ..Shared::default()
        });
        let server_shared = Arc::clone(&shared);
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(120);
            let mut connections = Vec::new();
            while !server_shared.log.lock().expect("log").closed && Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let shared = Arc::clone(&server_shared);
                        connections.push(std::thread::spawn(move || serve(&shared, stream)));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("accept: {error}"),
                }
            }
            for connection in connections {
                // A cancelled write closes its connections mid-request.
                let _ = connection.join();
            }
        });
        Self {
            endpoint,
            shared,
            server: Some(server),
        }
    }

    fn backend(&self) -> S3StorageBackend {
        S3StorageBackend::new(S3StorageConfig {
            endpoint_url: self.endpoint.clone(),
            region: "us-east-1".to_string(),
            bucket: "fixture".to_string(),
            key_prefix: None,
            access_key_id: "owned-fixture".to_string(),
            secret_access_key: "owned-fixture-secret".to_string(),
            path_style: true,
        })
        .with_allow_insecure_http(true)
        .with_conditional_writes_verified_by_host()
    }

    fn read<T>(&self, read: impl FnOnce(&Log) -> T) -> T {
        read(&self.shared.log.lock().expect("log"))
    }

    fn answer(&self, part: u32, accept: bool) {
        let mut log = self.shared.log.lock().expect("log");
        log.answers.insert(part, accept);
        self.shared.changed.notify_all();
    }

    async fn wait_until(&self, what: &str, ready: impl Fn(&Log) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !self.read(&ready) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: held {:?}, completions {}, aborts {}, \
                 unexpected {:?}",
                self.read(Log::held),
                self.read(|log| log.completions),
                self.read(|log| log.aborts),
                self.read(|log| log.unexpected.clone()),
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Waits for the `expected` parts to be held, then requires that the
    /// writer sends no further part while they stay unanswered.
    async fn expect_held(&self, expected: &[u32]) {
        self.wait_until(&format!("parts {expected:?}"), |log| {
            expected.iter().all(|part| log.parts.contains_key(part))
        })
        .await;
        tokio::time::sleep(SETTLE).await;
        assert_eq!(self.read(Log::held), expected, "parts in flight");
    }

    fn assert_no_unexpected_requests(&self) {
        assert_eq!(
            self.read(|log| log.unexpected.clone()),
            Vec::<String>::new()
        );
    }
}

impl Drop for HoldingS3 {
    fn drop(&mut self) {
        // A poisoned log already failed the test.
        if let Ok(mut log) = self.shared.log.lock() {
            log.closed = true;
        }
        self.shared.changed.notify_all();
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

/// Serves the one request of a connection.
fn serve(shared: &Shared, mut stream: TcpStream) {
    stream.set_nonblocking(false).expect("blocking stream");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    let mut headers = Vec::new();
    let mut byte = [0];
    while !headers.ends_with(b"\r\n\r\n") {
        if stream.read_exact(&mut byte).is_err() {
            return;
        }
        headers.push(byte[0]);
        assert!(headers.len() < 32_768, "bounded headers");
    }
    let headers = String::from_utf8(headers).expect("HTTP headers");
    let content_length = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.trim().parse::<usize>().expect("content length"))
        .unwrap_or(0);
    assert!(content_length <= MAX_FIXTURE_BODY, "bounded fixture body");
    let mut body = vec![0; content_length];
    if stream.read_exact(&mut body).is_err() {
        return;
    }
    drop(body);

    let mut request_line = headers
        .lines()
        .next()
        .expect("request line")
        .split_whitespace();
    let method = request_line.next().expect("method");
    let target = request_line.next().expect("target");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let part = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("partNumber="))
        .map(|number| number.parse::<u32>().expect("part number"));
    let known_path = path == format!("/fixture/{KEY}");

    let mut log = shared.log.lock().expect("log");
    let (status, extra, body) = match (method, part) {
        ("POST", None) if known_path && query.starts_with("uploads") => (
            "200 OK",
            String::new(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><InitiateMultipartUploadResult>\
             <UploadId>upload-1</UploadId></InitiateMultipartUploadResult>"
                .to_string(),
        ),
        ("PUT", Some(number)) if known_path && query.contains(UPLOAD) => {
            log.parts.insert(number, content_length);
            log.in_flight += 1;
            log.peak_in_flight = log.peak_in_flight.max(log.in_flight);
            while !log.closed && !log.answers.contains_key(&number) {
                log = shared.changed.wait(log).expect("log");
            }
            // Counted before the response, which lets the writer continue.
            log.in_flight -= 1;
            match log.answers.get(&number) {
                Some(true) => (
                    "200 OK",
                    format!("ETag: \"part-{number}\"\r\n"),
                    String::new(),
                ),
                Some(false) => ("403 Forbidden", String::new(), error_body("AccessDenied")),
                None => return,
            }
        }
        ("POST", None) if known_path && query.contains(UPLOAD) => {
            log.completions += 1;
            if shared.refuse_completion {
                (
                    "412 Precondition Failed",
                    String::new(),
                    error_body("PreconditionFailed"),
                )
            } else {
                (
                    "200 OK",
                    String::new(),
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><CompleteMultipartUploadResult>\
                     <ETag>\"object\"</ETag></CompleteMultipartUploadResult>"
                        .to_string(),
                )
            }
        }
        ("DELETE", None) if known_path && query.contains(UPLOAD) => {
            log.aborts += 1;
            ("204 No Content", String::new(), String::new())
        }
        _ => {
            log.unexpected.push(format!("{method} {target}"));
            (
                "400 Bad Request",
                String::new(),
                error_body("InvalidRequest"),
            )
        }
    };
    drop(log);
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/xml\r\n{extra}\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    // A cancelled write may have closed the connection.
    let _ = stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body.as_bytes()));
}

fn error_body(code: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>{code}</Code>\
         <Message>refused by the fixture</Message></Error>"
    )
}

/// A body of `size` bytes in 1 MiB frames, and the bytes read from it so far.
fn counted_body(size: usize, size_hint: Option<u64>) -> (StorageByteStream, Arc<AtomicUsize>) {
    let read = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&read);
    let frame = Bytes::from(vec![7_u8; MIB]);
    let frames = Box::pin(futures_util::stream::iter((0..size).step_by(MIB).map(
        move |offset| {
            let chunk = frame.slice(..MIB.min(size - offset));
            counter.fetch_add(chunk.len(), Ordering::SeqCst);
            Ok::<_, StorageError>(chunk)
        },
    )));
    let body = match size_hint {
        Some(size_hint) => StorageByteStream::with_size_hint(frames, size_hint),
        None => StorageByteStream::new(frames),
    };
    (body, read)
}

/// Writes six parts, answering the oldest held part one at a time. At every
/// step exactly `window` parts (fewer at the end) are in flight, and the body
/// has not been read beyond them: the budget covers queued and assembling
/// parts together.
async fn assert_in_flight_window(budget: Option<usize>, window: u32) {
    const PARTS: u32 = 6;
    let server = HoldingS3::start(false);
    let mut backend = server.backend();
    if let Some(budget) = budget {
        backend = backend.with_multipart_buffer_budget(budget);
    }
    let size = PARTS as usize * PART;
    let (body, read) = counted_body(size, None);
    let write =
        tokio::spawn(async move { backend.put_blob(KEY, body, BlobPutOptions::default()).await });

    for oldest in 1..=PARTS {
        let newest = (oldest + window - 1).min(PARTS);
        server
            .expect_held(&(oldest..=newest).collect::<Vec<_>>())
            .await;
        assert_eq!(read.load(Ordering::SeqCst), newest as usize * PART);
        server.answer(oldest, true);
    }

    let outcome = write.await.expect("write task").expect("write");
    assert_eq!(outcome.size_bytes, size as u64);
    server.read(|log| {
        assert_eq!(log.peak_in_flight, window as usize);
        assert!(log.parts.values().all(|length| *length == PART));
        assert_eq!((log.completions, log.aborts), (1, 0));
    });
    server.assert_no_unexpected_requests();
}

#[tokio::test]
async fn default_budget_keeps_at_most_four_parts_in_flight() {
    assert_in_flight_window(None, 4).await;
}

#[tokio::test]
async fn a_larger_budget_keeps_the_four_part_limit() {
    assert_in_flight_window(Some(64 * MIB), 4).await;
}

#[tokio::test]
async fn a_16_mib_budget_keeps_two_parts_in_flight() {
    assert_in_flight_window(Some(16 * MIB), 2).await;
}

#[tokio::test]
async fn a_zero_budget_sends_one_part_at_a_time() {
    assert_in_flight_window(Some(0), 1).await;
}

/// A large size hint raises later parts to 40 MiB, above the default 32 MiB
/// budget. Such a part is read only once nothing else is queued, and nothing
/// further is read while it is in flight.
#[tokio::test]
async fn a_part_larger_than_the_budget_runs_alone() {
    const LARGE: usize = 40 * MIB;
    // The first part is 8 MiB, and the hint spreads the rest over the
    // remaining 9,999 part numbers.
    let size_hint = PART as u64 + 9_999 * LARGE as u64;
    let server = HoldingS3::start(false);
    let backend = server.backend();
    let size = PART + LARGE + MIB;
    let (body, read) = counted_body(size, Some(size_hint));
    let write =
        tokio::spawn(async move { backend.put_blob(KEY, body, BlobPutOptions::default()).await });

    for (part, read_so_far) in [(1, PART), (2, PART + LARGE), (3, size)] {
        server.expect_held(&[part]).await;
        assert_eq!(read.load(Ordering::SeqCst), read_so_far);
        server.answer(part, true);
    }

    let outcome = write.await.expect("write task").expect("write");
    assert_eq!(outcome.size_bytes, size as u64);
    server.read(|log| {
        assert_eq!(
            log.parts.values().copied().collect::<Vec<_>>(),
            [PART, LARGE, MIB]
        );
        assert_eq!(log.peak_in_flight, 1);
        assert_eq!((log.completions, log.aborts), (1, 0));
    });
    server.assert_no_unexpected_requests();
}

#[tokio::test]
async fn a_refused_part_aborts_the_upload() {
    let server = HoldingS3::start(false);
    let backend = server.backend();
    let (body, read) = counted_body(6 * PART, None);
    let write =
        tokio::spawn(async move { backend.put_blob(KEY, body, BlobPutOptions::default()).await });

    server.expect_held(&[1, 2, 3, 4]).await;
    server.answer(1, false);

    let error = write
        .await
        .expect("write task")
        .expect_err("a refused part fails the write");
    assert!(matches!(error, StorageError::Provider { .. }), "{error:?}");
    // The abort has been answered by the time the write returns.
    server.read(|log| assert_eq!((log.completions, log.aborts), (0, 1)));
    assert_eq!(read.load(Ordering::SeqCst), 4 * PART);
    server.assert_no_unexpected_requests();
}

#[tokio::test]
async fn a_refused_conditional_completion_aborts_the_upload() {
    let server = HoldingS3::start(true);
    server.answer(1, true);
    server.answer(2, true);
    let (body, _) = counted_body(PART + MIB, None);

    let outcome = server
        .backend()
        .put_blob_if_not_exists(KEY, body, BlobPutOptions::default())
        .await
        .expect("a failed condition is a collision");

    assert!(outcome.is_none(), "{outcome:?}");
    server.read(|log| assert_eq!((log.completions, log.aborts), (1, 1)));
    server.assert_no_unexpected_requests();
}

#[tokio::test]
async fn a_cancelled_write_aborts_the_upload() {
    let server = HoldingS3::start(false);
    let backend = server.backend();
    let (body, _) = counted_body(6 * PART, None);
    let write =
        tokio::spawn(async move { backend.put_blob(KEY, body, BlobPutOptions::default()).await });

    server.expect_held(&[1, 2, 3, 4]).await;
    write.abort();
    assert!(write.await.expect_err("cancelled write").is_cancelled());

    server.wait_until("the abort", |log| log.aborts > 0).await;
    tokio::time::sleep(SETTLE).await;
    server.read(|log| assert_eq!((log.completions, log.aborts), (0, 1)));
    server.assert_no_unexpected_requests();
}
