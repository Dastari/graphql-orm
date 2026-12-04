use bytes::Bytes;
use graphql_orm_storage::{
    BlobPutOptions, BlobStore, S3StorageBackend, S3StorageConfig, StorageByteStream,
    collect_storage_stream, sha256_hex,
};
use uuid::Uuid;

#[tokio::test]
async fn s3_blob_store_round_trip_when_env_is_configured() {
    let Some(backend) = backend_from_env() else {
        return;
    };

    let key = "objects/test.txt";
    let copy_key = "objects/test-copy.txt";

    let outcome = backend
        .put_blob(
            key,
            StorageByteStream::from_bytes(Bytes::from_static(b"hello s3 storage")),
            BlobPutOptions {
                content_type: Some("text/plain".to_string()),
            },
        )
        .await
        .expect("put object");
    assert_eq!(outcome.size_bytes, 16);
    assert_eq!(outcome.sha256_hex, sha256_hex(b"hello s3 storage"));

    assert!(backend.blob_exists(key).await.expect("exists"));

    let metadata = backend
        .head_blob(key)
        .await
        .expect("head")
        .expect("metadata");
    assert_eq!(metadata.key, key);
    assert_eq!(metadata.size_bytes, Some(16));

    let body = backend.get_blob(key).await.expect("get object");
    let bytes = collect_storage_stream(body.body).await.expect("collect");
    assert_eq!(bytes, Bytes::from_static(b"hello s3 storage"));

    let ranged = backend
        .get_blob_range(key, 6..8)
        .await
        .expect("range object");
    let ranged_bytes = collect_storage_stream(ranged.body)
        .await
        .expect("collect range");
    assert_eq!(ranged_bytes, Bytes::from_static(b"s3"));

    let conditional = backend
        .put_blob_if_not_exists(
            key,
            StorageByteStream::from_bytes(Bytes::from_static(b"replacement")),
            BlobPutOptions::default(),
        )
        .await
        .expect("conditional write");
    assert_eq!(conditional, None);

    backend.copy_blob(key, copy_key).await.expect("copy object");
    let page = backend
        .list_blobs_page("objects", None, 1)
        .await
        .expect("list page");
    assert_eq!(page.keys.len(), 1);
    assert!(page.next_continuation.is_some());

    backend.delete_blob(key).await.expect("delete object");
    backend
        .delete_blob(copy_key)
        .await
        .expect("delete copied object");
}

fn backend_for_env_config(config: S3StorageConfig) -> S3StorageBackend {
    let allow_http = config
        .endpoint_url
        .trim()
        .get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"));
    let backend = S3StorageBackend::new(config);
    if allow_http {
        backend.with_allow_insecure_http(true)
    } else {
        backend
    }
}

fn backend_from_env() -> Option<S3StorageBackend> {
    let endpoint_url = std::env::var("S3_TEST_ENDPOINT").ok()?;
    let bucket = std::env::var("S3_TEST_BUCKET").ok()?;
    let region = std::env::var("S3_TEST_REGION").unwrap_or_else(|_| "us-east-1".to_string());
    let access_key_id =
        std::env::var("S3_TEST_ACCESS_KEY").unwrap_or_else(|_| "minioadmin".to_string());
    let secret_access_key =
        std::env::var("S3_TEST_SECRET_KEY").unwrap_or_else(|_| "minioadmin".to_string());
    let path_style = std::env::var("S3_TEST_PATH_STYLE")
        .map(|value| value != "false")
        .unwrap_or(true);

    Some(backend_for_env_config(S3StorageConfig {
        endpoint_url,
        region,
        bucket,
        key_prefix: Some(format!("graphql-orm-storage-tests/{}", Uuid::new_v4())),
        access_key_id,
        secret_access_key,
        path_style,
    }))
}

#[tokio::test]
async fn single_attempt_delete_does_not_replay_after_lost_response_and_replacement() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    let listener = TcpListener::bind("127.0.0.1:0").expect("owned loopback listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    let deletes = Arc::new(AtomicUsize::new(0));
    let replacement_alive = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let server_deletes = Arc::clone(&deletes);
    let server_replacement = Arc::clone(&replacement_alive);
    let server_done = Arc::clone(&done);
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !server_done.load(Ordering::SeqCst) && Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(error) => panic!("accept: {error}"),
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).expect("request headers");
                request.push(byte[0]);
                assert!(request.len() < 32_768, "bounded headers");
            }
            let headers = String::from_utf8(request).expect("HTTP headers");
            let content_length = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map(|(_, value)| value.trim().parse::<usize>().expect("content length"))
                .unwrap_or(0);
            assert!(content_length < 65_536, "bounded fixture body");
            let mut body = vec![0; content_length];
            stream.read_exact(&mut body).expect("request body");
            let request_line = headers.lines().next().expect("request line");
            let mut request_parts = request_line.split_whitespace();
            let method = request_parts.next().expect("method");
            let path = request_parts
                .next()
                .expect("target")
                .split('?')
                .next()
                .expect("path");
            if method == "DELETE" && path == "/fixture/locks/repository.lock" {
                let attempt = server_deletes.fetch_add(1, Ordering::SeqCst);
                // The server applies the deletion, but the first response is lost.
                server_replacement.store(false, Ordering::SeqCst);
                if attempt == 0 {
                    drop(stream);
                    continue;
                }
                stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").expect("delete response");
            } else if method == "PUT" && path == "/fixture/locks/repository.lock" {
                assert!(headers.to_ascii_lowercase().contains("if-none-match: *"));
                server_replacement.store(true, Ordering::SeqCst);
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nETag: \"replacement\"\r\nConnection: close\r\n\r\n").expect("create response");
            } else {
                panic!("unexpected request method/path: {method} {path}");
            }
        }
    });
    // This fixture tests other behaviour; it asserts enforcement instead of
    // answering the conditional-create probe.
    let backend = S3StorageBackend::new(S3StorageConfig {
        endpoint_url: endpoint,
        region: "us-east-1".to_string(),
        bucket: "fixture".to_string(),
        key_prefix: None,
        access_key_id: "owned-fixture".to_string(),
        secret_access_key: "owned-fixture-secret".to_string(),
        path_style: true,
    })
    .with_allow_insecure_http(true)
    .with_conditional_writes_verified_by_host();
    let (release, replacement) = tokio::time::timeout(Duration::from_secs(12), async {
        tokio::join!(backend.delete_blob_once("locks/repository.lock"), async {
            while deletes.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            backend
                .put_blob_if_not_exists(
                    "locks/repository.lock",
                    StorageByteStream::from_bytes(Bytes::from_static(b"new-owner")),
                    BlobPutOptions::default(),
                )
                .await
        })
    })
    .await
    .expect("bounded fixture execution");
    done.store(true, Ordering::SeqCst);
    server.join().expect("fixture thread");
    let release_error = release.expect_err("lost response must remain ambiguous, without retry");
    assert!(!release_error.is_retryable());
    assert!(replacement.expect("replacement create").is_some());
    assert_eq!(deletes.load(Ordering::SeqCst), 1);
    assert!(replacement_alive.load(Ordering::SeqCst));
}

/// A `key_prefix` in the reserved internal namespace makes every operation
/// fail before any request, listings included.
#[tokio::test]
async fn a_key_prefix_in_the_reserved_namespace_is_refused_without_a_request() {
    for key_prefix in [".graphql-orm-storage", ".GRAPHQL-ORM-STORAGE/tenant"] {
        let backend = S3StorageBackend::new(S3StorageConfig {
            // Nothing listens here; a request would fail with another error.
            endpoint_url: "http://127.0.0.1:9".to_string(),
            region: "us-east-1".to_string(),
            bucket: "bucket".to_string(),
            key_prefix: Some(key_prefix.to_string()),
            access_key_id: "access".to_string(),
            secret_access_key: "secret".to_string(),
            path_style: true,
        });
        let refused = |result: Result<(), graphql_orm_storage::StorageError>| {
            assert!(
                matches!(
                    result,
                    Err(graphql_orm_storage::StorageError::InvalidStorageKey { .. })
                ),
                "{key_prefix}: {result:?}"
            );
        };
        refused(backend.list_blobs("").await.map(drop));
        refused(backend.list_blobs("a").await.map(drop));
        refused(backend.blob_exists("a").await.map(drop));
        refused(
            backend
                .put_blob(
                    "a",
                    StorageByteStream::from_bytes(Bytes::from_static(b"x")),
                    BlobPutOptions::default(),
                )
                .await
                .map(drop),
        );
    }
}

/// One canned S3 response for a method and path.
struct CannedResponse {
    method: &'static str,
    path: &'static str,
    status: &'static str,
    code: Option<&'static str>,
    message: String,
}

/// Serves `responses` on an owned loopback listener until `done` is set,
/// answering every matching request (the SDK may retry) the same way.
fn serve_canned_s3_responses(
    responses: Vec<CannedResponse>,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> (String, std::thread::JoinHandle<()>) {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::atomic::Ordering,
        time::{Duration, Instant},
    };

    let listener = TcpListener::bind("127.0.0.1:0").expect("owned loopback listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done.load(Ordering::SeqCst) && Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(error) => panic!("accept: {error}"),
            };
            stream.set_nonblocking(false).expect("blocking stream");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).expect("request headers");
                request.push(byte[0]);
                assert!(request.len() < 32_768, "bounded headers");
            }
            let headers = String::from_utf8(request).expect("HTTP headers");
            let content_length = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map(|(_, value)| value.trim().parse::<usize>().expect("content length"))
                .unwrap_or(0);
            assert!(content_length < 65_536, "bounded fixture body");
            let mut body = vec![0; content_length];
            stream.read_exact(&mut body).expect("request body");
            let mut request_parts = headers
                .lines()
                .next()
                .expect("request line")
                .split_whitespace();
            let method = request_parts.next().expect("method");
            let path = request_parts
                .next()
                .expect("target")
                .split('?')
                .next()
                .expect("path");
            let response = responses
                .iter()
                .find(|response| response.method == method && response.path == path)
                .unwrap_or_else(|| panic!("unexpected request {method} {path}"));
            let request_id = format!("REQ-{}", response.path.trim_start_matches("/fixture/"));
            // A HEAD response carries no body, so it has no error code.
            let body = match response.code {
                Some(code) if method != "HEAD" => format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>{code}</Code>\
                     <Message>{}</Message><RequestId>{request_id}</RequestId></Error>",
                    response.message
                ),
                _ => String::new(),
            };
            let head = format!(
                "HTTP/1.1 {}\r\nContent-Type: application/xml\r\nx-amz-request-id: {request_id}\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n",
                response.status,
                body.len()
            );
            stream.write_all(head.as_bytes()).expect("response head");
            if method != "HEAD" {
                stream.write_all(body.as_bytes()).expect("response body");
            }
        }
    });
    (endpoint, server)
}

/// S3 errors are classified from the response's error code and HTTP status,
/// not from text in the SDK's debug output, and their message is a short
/// summary rather than an SDK dump.
#[tokio::test]
async fn s3_errors_are_classified_from_structured_metadata() {
    use graphql_orm_storage::StorageError;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let canned = |method, path, status, code, message: &str| CannedResponse {
        method,
        path,
        status,
        code,
        message: message.to_string(),
    };
    let done = Arc::new(AtomicBool::new(false));
    let (endpoint, server) = serve_canned_s3_responses(
        vec![
            canned(
                "GET",
                "/fixture/missing-key.bin",
                "404 Not Found",
                Some("NoSuchKey"),
                "The specified key does not exist.",
            ),
            canned(
                "GET",
                "/fixture/missing-bucket.bin",
                "404 Not Found",
                Some("NoSuchBucket"),
                "The specified bucket does not exist",
            ),
            canned(
                "HEAD",
                "/fixture/missing-key.bin",
                "404 Not Found",
                None,
                "",
            ),
            canned(
                "HEAD",
                "/fixture/empty-range-missing.bin",
                "404 Not Found",
                None,
                "",
            ),
            canned(
                "GET",
                "/fixture/forbidden.bin",
                "403 Forbidden",
                Some("AccessDenied"),
                "Access Denied",
            ),
            // A message that names transient conditions, but a client error.
            canned(
                "GET",
                "/fixture/misleading.bin",
                "400 Bad Request",
                Some("InvalidArgument"),
                &format!(
                    "connection timed out; status: 503; temporarily throttled {}",
                    "x".repeat(8_000)
                ),
            ),
            canned(
                "GET",
                "/fixture/throttled.bin",
                "503 Service Unavailable",
                Some("SlowDown"),
                "Please reduce your request rate.",
            ),
            canned(
                "PUT",
                "/fixture/taken.bin",
                "412 Precondition Failed",
                Some("PreconditionFailed"),
                "At least one of the pre-conditions you specified did not hold",
            ),
        ],
        Arc::clone(&done),
    );
    // This fixture tests other behaviour; it asserts enforcement instead of
    // answering the conditional-create probe.
    let backend = S3StorageBackend::new(S3StorageConfig {
        endpoint_url: endpoint,
        region: "us-east-1".to_string(),
        bucket: "fixture".to_string(),
        key_prefix: None,
        access_key_id: "owned-fixture".to_string(),
        secret_access_key: "owned-fixture-secret".to_string(),
        path_style: true,
    })
    .with_allow_insecure_http(true)
    .with_conditional_writes_verified_by_host();

    assert!(matches!(
        backend.get_blob_range("empty-range-missing.bin", 0..0).await,
        Err(StorageError::MissingBlob { key }) if key == "empty-range-missing.bin"
    ));

    let provider_error = |result: Result<graphql_orm_storage::BlobBody, StorageError>| {
        let error = result.map(drop).expect_err("a provider error");
        assert!(
            matches!(error, StorageError::Provider { .. }),
            "expected a provider error, got {error:?}"
        );
        let message = error.to_string();
        for dump in [
            "Response {",
            "SdkBody",
            "HeaderMap",
            "headers",
            "raw:",
            "source:",
        ] {
            assert!(!message.contains(dump), "SDK dump in {message:?}");
        }
        assert!(message.len() < 1_024, "unbounded message: {message:?}");
        error
    };

    assert!(matches!(
        backend.get_blob("missing-key.bin").await.map(drop),
        Err(StorageError::MissingBlob { .. })
    ));
    assert!(
        backend
            .head_blob("missing-key.bin")
            .await
            .expect("head missing")
            .is_none()
    );
    // A missing bucket is a provider failure, not a missing key.
    let missing_bucket = provider_error(backend.get_blob("missing-bucket.bin").await);
    assert!(!missing_bucket.is_retryable(), "{missing_bucket}");
    assert!(missing_bucket.to_string().contains("NoSuchBucket"));
    // A response header such as `Connection: close` never makes an error
    // retryable.
    let forbidden = provider_error(backend.get_blob("forbidden.bin").await);
    assert!(!forbidden.is_retryable(), "{forbidden}");
    let message = forbidden.to_string();
    assert!(message.contains("AccessDenied"), "{message}");
    assert!(message.contains("403"), "{message}");
    assert!(message.contains("REQ-forbidden.bin"), "{message}");
    // Nor does the server's message text.
    let misleading = provider_error(backend.get_blob("misleading.bin").await);
    assert!(!misleading.is_retryable(), "{misleading}");
    assert!(misleading.to_string().contains("InvalidArgument"));
    let throttled = provider_error(backend.get_blob("throttled.bin").await);
    assert!(throttled.is_retryable(), "{throttled}");
    assert!(throttled.to_string().contains("SlowDown"));
    // A failed condition is a collision, not an error.
    assert!(
        backend
            .put_blob_if_not_exists(
                "taken.bin",
                StorageByteStream::from_bytes(Bytes::from_static(b"x")),
                BlobPutOptions::default(),
            )
            .await
            .expect("conditional put")
            .is_none()
    );

    done.store(true, Ordering::SeqCst);
    server.join().expect("fixture thread");
}

/// One request a scripted fixture received.
struct ScriptedRequest {
    method: String,
    path: String,
    query: String,
    headers: String,
    body: Vec<u8>,
}

/// What a scripted fixture does with a request.
enum ScriptedReply {
    /// Close the connection without a response, as when a response is lost.
    Drop,
    /// Send this status line, extra header lines and body.
    Respond(&'static str, String, String),
}

/// Serves `handle` on an owned loopback listener until `done` is set. Request
/// bodies may be up to 16 MiB, enough for a two-part multipart upload.
fn serve_scripted_s3<F>(
    handle: F,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> (String, std::thread::JoinHandle<()>)
where
    F: Fn(&ScriptedRequest) -> ScriptedReply + Send + 'static,
{
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::atomic::Ordering,
        time::{Duration, Instant},
    };

    let listener = TcpListener::bind("127.0.0.1:0").expect("owned loopback listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done.load(Ordering::SeqCst) && Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(error) => panic!("accept: {error}"),
            };
            stream.set_nonblocking(false).expect("blocking stream");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                if stream.read_exact(&mut byte).is_err() {
                    break;
                }
                request.push(byte[0]);
                assert!(request.len() < 32_768, "bounded headers");
            }
            if !request.ends_with(b"\r\n\r\n") {
                continue;
            }
            let headers = String::from_utf8(request).expect("HTTP headers");
            let content_length = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map(|(_, value)| value.trim().parse::<usize>().expect("content length"))
                .unwrap_or(0);
            assert!(content_length <= 16 * 1024 * 1024, "bounded fixture body");
            let mut body = vec![0; content_length];
            stream.read_exact(&mut body).expect("request body");
            let mut request_parts = headers
                .lines()
                .next()
                .expect("request line")
                .split_whitespace();
            let method = request_parts.next().expect("method").to_string();
            let target = request_parts.next().expect("target");
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            let request = ScriptedRequest {
                method,
                path: path.to_string(),
                query: query.to_string(),
                headers: headers.to_ascii_lowercase(),
                body,
            };
            match handle(&request) {
                ScriptedReply::Drop => drop(stream),
                ScriptedReply::Respond(status, extra, body) => {
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/xml\r\n{extra}\
                         Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    stream.write_all(head.as_bytes()).expect("response head");
                    if request.method != "HEAD" {
                        stream.write_all(body.as_bytes()).expect("response body");
                    }
                }
            }
        }
    });
    (endpoint, server)
}

/// A backend for scripted fixtures that test other behaviour than the
/// conditional-create probe: the host asserts enforcement.
fn fixture_backend(endpoint: String) -> S3StorageBackend {
    probing_fixture_backend(endpoint).with_conditional_writes_verified_by_host()
}

/// A backend that probes before its first conditional create.
fn probing_fixture_backend(endpoint: String) -> S3StorageBackend {
    S3StorageBackend::new(S3StorageConfig {
        endpoint_url: endpoint,
        region: "us-east-1".to_string(),
        bucket: "fixture".to_string(),
        key_prefix: None,
        access_key_id: "owned-fixture".to_string(),
        secret_access_key: "owned-fixture-secret".to_string(),
        path_style: true,
    })
    .with_allow_insecure_http(true)
}

fn precondition_failed() -> ScriptedReply {
    ScriptedReply::Respond(
        "412 Precondition Failed",
        String::new(),
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>PreconditionFailed</Code>\
         <Message>At least one of the pre-conditions you specified did not hold</Message>\
         </Error>"
            .to_string(),
    )
}

/// A conditional create whose response is lost is never retried by the SDK:
/// a retry would fail the condition against this writer's own object and
/// report the key as taken. The unknown outcome is a non-retryable
/// single-attempt error, as on the local and SMB backends (#657).
#[tokio::test]
async fn conditional_put_is_one_attempt_after_a_lost_response() {
    use graphql_orm_storage::StorageError;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    let puts = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let server_puts = Arc::clone(&puts);
    let (endpoint, server) = serve_scripted_s3(
        move |request| {
            assert_eq!(
                (request.method.as_str(), request.path.as_str()),
                ("PUT", "/fixture/locks/repository.lock")
            );
            assert!(request.headers.contains("if-none-match: *"));
            // The server creates the object, but the response is lost; the
            // object then exists for any later attempt.
            if server_puts.fetch_add(1, Ordering::SeqCst) == 0 {
                ScriptedReply::Drop
            } else {
                precondition_failed()
            }
        },
        Arc::clone(&done),
    );
    let backend = fixture_backend(endpoint);
    let result = backend
        .put_blob_if_not_exists(
            "locks/repository.lock",
            StorageByteStream::from_bytes(Bytes::from_static(b"owner")),
            BlobPutOptions::default(),
        )
        .await;
    done.store(true, Ordering::SeqCst);
    server.join().expect("fixture thread");

    let error = result.expect_err("a lost response is an unknown outcome, never `Ok(None)`");
    assert!(
        matches!(error, StorageError::SingleAttemptFailed { .. }),
        "{error:?}"
    );
    assert!(!error.is_retryable());
    assert_eq!(puts.load(Ordering::SeqCst), 1, "the create is not replayed");
}

/// The committing request of a conditional multipart write runs once too: a
/// lost completion response is a single-attempt failure, not a collision or
/// a retry against an upload that may already be the object (#657).
#[tokio::test]
async fn conditional_multipart_completion_is_one_attempt_after_a_lost_response() {
    use graphql_orm_storage::StorageError;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    let completions = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let server_completions = Arc::clone(&completions);
    let (endpoint, server) = serve_scripted_s3(
        move |request| {
            assert_eq!(request.path, "/fixture/objects/large.bin");
            let query = request.query.as_str();
            match request.method.as_str() {
                "POST" if query.starts_with("uploads") => ScriptedReply::Respond(
                    "200 OK",
                    String::new(),
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><InitiateMultipartUploadResult>\
                     <Bucket>fixture</Bucket><Key>objects/large.bin</Key>\
                     <UploadId>upload-1</UploadId></InitiateMultipartUploadResult>"
                        .to_string(),
                ),
                "PUT" if query.contains("partNumber=") => {
                    assert!(!request.body.is_empty());
                    ScriptedReply::Respond(
                        "200 OK",
                        "ETag: \"part\"\r\n".to_string(),
                        String::new(),
                    )
                }
                "POST" if query.contains("uploadId=upload-1") => {
                    assert!(request.headers.contains("if-none-match: *"));
                    if server_completions.fetch_add(1, Ordering::SeqCst) == 0 {
                        ScriptedReply::Drop
                    } else {
                        precondition_failed()
                    }
                }
                "DELETE" if query.contains("uploadId=upload-1") => ScriptedReply::Respond(
                    "404 Not Found",
                    String::new(),
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>NoSuchUpload</Code>\
                     <Message>The specified upload does not exist.</Message></Error>"
                        .to_string(),
                ),
                other => panic!("unexpected request {other} {}?{query}", request.path),
            }
        },
        Arc::clone(&done),
    );
    let backend = fixture_backend(endpoint);
    // Larger than one 8 MiB part, so the write uses a multipart upload.
    let body = Bytes::from(vec![7_u8; 8 * 1024 * 1024 + 1]);
    let result = backend
        .put_blob_if_not_exists(
            "objects/large.bin",
            StorageByteStream::from_bytes(body),
            BlobPutOptions::default(),
        )
        .await;
    done.store(true, Ordering::SeqCst);
    server.join().expect("fixture thread");

    let error = result.expect_err("a lost completion is an unknown outcome, never `Ok(None)`");
    assert!(
        matches!(error, StorageError::SingleAttemptFailed { .. }),
        "{error:?}"
    );
    assert!(!error.is_retryable());
    assert_eq!(
        completions.load(Ordering::SeqCst),
        1,
        "the completion is not replayed"
    );
}

/// A refused or failed conditional create whose request the server answered
/// keeps its classification: a failed condition is a collision, and a
/// client error is an ordinary provider error that did not create the key.
#[tokio::test]
async fn answered_conditional_put_failures_keep_their_classification() {
    use graphql_orm_storage::StorageError;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let done = Arc::new(AtomicBool::new(false));
    let (endpoint, server) = serve_scripted_s3(
        |request| match request.path.as_str() {
            "/fixture/taken.bin" => precondition_failed(),
            "/fixture/forbidden.bin" => ScriptedReply::Respond(
                "403 Forbidden",
                String::new(),
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>AccessDenied</Code>\
                 <Message>Access Denied</Message></Error>"
                    .to_string(),
            ),
            "/fixture/broken.bin" => ScriptedReply::Respond(
                "500 Internal Server Error",
                String::new(),
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>InternalError</Code>\
                 <Message>We encountered an internal error.</Message></Error>"
                    .to_string(),
            ),
            other => panic!("unexpected request {other}"),
        },
        Arc::clone(&done),
    );
    let backend = fixture_backend(endpoint);
    let put = |key: &'static str| {
        let backend = backend.clone();
        async move {
            backend
                .put_blob_if_not_exists(
                    key,
                    StorageByteStream::from_bytes(Bytes::from_static(b"x")),
                    BlobPutOptions::default(),
                )
                .await
        }
    };
    assert!(put("taken.bin").await.expect("collision").is_none());
    let forbidden = put("forbidden.bin").await.expect_err("refused");
    assert!(
        matches!(forbidden, StorageError::Provider { .. }),
        "{forbidden:?}"
    );
    // A server failure may have been applied: its outcome is unknown.
    let broken = put("broken.bin").await.expect_err("server failure");
    assert!(
        matches!(broken, StorageError::SingleAttemptFailed { .. }),
        "{broken:?}"
    );
    assert!(!broken.is_retryable());
    done.store(true, Ordering::SeqCst);
    server.join().expect("fixture thread");
}

/// Objects an in-memory fixture holds, by request path.
type FixtureObjects = std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>>;

/// A running in-memory S3 fixture.
struct ProbeFixture {
    endpoint: String,
    server: std::thread::JoinHandle<()>,
    objects: FixtureObjects,
    /// `METHOD path` of every request, in order.
    requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl ProbeFixture {
    fn probe_requests(&self) -> usize {
        self.requests
            .lock()
            .expect("requests")
            .iter()
            .filter(|request| request.contains("/.graphql-orm-probe-"))
            .count()
    }
}

/// An in-memory S3 for the conditional-create probe. `honours_put` and
/// `honours_complete` select whether `If-None-Match: *` is enforced on
/// `PutObject` and on `CompleteMultipartUpload`.
fn probe_fixture(
    honours_put: bool,
    honours_complete: bool,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> ProbeFixture {
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };
    let objects: FixtureObjects = Arc::default();
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let uploads: Arc<Mutex<BTreeMap<String, Vec<u8>>>> = Arc::default();
    let server_objects = Arc::clone(&objects);
    let server_requests = Arc::clone(&requests);
    let (endpoint, server) = serve_scripted_s3(
        move |request| {
            server_requests
                .lock()
                .expect("requests")
                .push(format!("{} {}", request.method, request.path));
            let mut objects = server_objects.lock().expect("objects");
            let mut uploads = uploads.lock().expect("uploads");
            let key = request.path.clone();
            let conditional = request.headers.contains("if-none-match: *");
            let ok = |extra: &str, body: String| {
                ScriptedReply::Respond("200 OK", extra.to_string(), body)
            };
            match request.method.as_str() {
                "PUT" if request.query.contains("partNumber=") => {
                    uploads.insert(key, request.body.clone());
                    ok("ETag: \"part-1\"\r\n", String::new())
                }
                "PUT" => {
                    if conditional && honours_put && objects.contains_key(&key) {
                        return precondition_failed();
                    }
                    objects.insert(key, request.body.clone());
                    ok("ETag: \"object\"\r\n", String::new())
                }
                "POST" if request.query.starts_with("uploads") => ok(
                    "",
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><InitiateMultipartUploadResult>\
                     <UploadId>probe-upload</UploadId></InitiateMultipartUploadResult>"
                        .to_string(),
                ),
                "POST" => {
                    if conditional && honours_complete && objects.contains_key(&key) {
                        return precondition_failed();
                    }
                    let body = uploads.remove(&key).expect("an uploaded part");
                    objects.insert(key, body);
                    ok(
                        "",
                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                         <CompleteMultipartUploadResult><ETag>\"multipart\"</ETag>\
                         </CompleteMultipartUploadResult>"
                            .to_string(),
                    )
                }
                "GET" => match objects.get(&key) {
                    Some(body) => {
                        // The probe content is ASCII hex.
                        let body = String::from_utf8(body.clone()).expect("ASCII probe content");
                        ok("", body)
                    }
                    None => ScriptedReply::Respond(
                        "404 Not Found",
                        String::new(),
                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>NoSuchKey</Code>\
                         </Error>"
                            .to_string(),
                    ),
                },
                "DELETE" if request.query.contains("uploadId=") => {
                    uploads.remove(&key);
                    ScriptedReply::Respond("204 No Content", String::new(), String::new())
                }
                "DELETE" => {
                    objects.remove(&key);
                    ScriptedReply::Respond("204 No Content", String::new(), String::new())
                }
                other => panic!("unexpected request {other} {key}"),
            }
        },
        done,
    );
    ProbeFixture {
        endpoint,
        server,
        objects,
        requests,
    }
}

/// The conditional-create probe passes on a provider that enforces
/// `If-None-Match: *` and fails closed, without leaving its probe object, on
/// one that ignores it for a single put or a multipart completion (#478).
#[tokio::test]
async fn conditional_create_probe_refuses_a_provider_that_ignores_if_none_match() {
    use graphql_orm_storage::StorageError;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    for (honours_put, honours_complete) in [(true, true), (false, true), (true, false)] {
        let done = Arc::new(AtomicBool::new(false));
        let fixture = probe_fixture(honours_put, honours_complete, Arc::clone(&done));
        let objects = Arc::clone(&fixture.objects);
        let backend = probing_fixture_backend(fixture.endpoint.clone());
        let result = backend.probe_conditional_create().await;
        done.store(true, Ordering::SeqCst);
        fixture.server.join().expect("fixture thread");
        if honours_put && honours_complete {
            result.expect("an enforcing provider passes the probe");
        } else {
            let error = result.expect_err("an ignored condition fails the probe");
            assert!(
                matches!(error, StorageError::UnsupportedOperation { .. }),
                "put {honours_put}, complete {honours_complete}: {error:?}"
            );
            assert!(!error.is_retryable());
        }
        assert!(
            objects.lock().expect("objects").is_empty(),
            "the probe removes its object: {:?}",
            objects.lock().expect("objects").keys().collect::<Vec<_>>()
        );
    }
}

/// Conditional creates fail closed: an instance probes before its first
/// conditional create, a provider that ignores `If-None-Match` makes lock
/// acquisition fail with a typed, non-retryable error, an enforcing one
/// probes once per instance, and the host assertion skips the probe (#478).
#[tokio::test]
async fn conditional_creates_require_a_verified_provider() {
    use graphql_orm_storage::{StorageError, StorageProviderErrorKind};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let lock = |backend: S3StorageBackend| async move {
        backend
            .put_blob_if_not_exists(
                "locks/repository.lock",
                StorageByteStream::from_bytes(Bytes::from_static(b"owner")),
                BlobPutOptions::default(),
            )
            .await
    };

    // A provider that ignores the condition: no lock is ever acquired.
    let done = Arc::new(AtomicBool::new(false));
    let fixture = probe_fixture(false, true, Arc::clone(&done));
    let backend = probing_fixture_backend(fixture.endpoint.clone());
    for _ in 0..2 {
        let error = lock(backend.clone()).await.expect_err("fails closed");
        assert!(
            matches!(
                error,
                StorageError::RemoteProvider {
                    kind: StorageProviderErrorKind::ConditionalCreateUnverified,
                    retryable: false,
                    ..
                }
            ),
            "{error:?}"
        );
        assert!(!error.is_retryable());
    }
    assert!(
        fixture.objects.lock().expect("objects").is_empty(),
        "no lock object and no probe object remain"
    );
    // A failed probe is not cached: each attempt probes again.
    assert!(fixture.probe_requests() > 4, "{:?}", fixture.requests);
    done.store(true, Ordering::SeqCst);
    fixture.server.join().expect("fixture thread");

    // An enforcing provider: probed once per instance, clones included.
    let done = Arc::new(AtomicBool::new(false));
    let fixture = probe_fixture(true, true, Arc::clone(&done));
    let backend = probing_fixture_backend(fixture.endpoint.clone());
    assert!(lock(backend.clone()).await.expect("acquired").is_some());
    let after_first = fixture.probe_requests();
    assert!(after_first > 0, "the first conditional create probes");
    assert!(lock(backend.clone()).await.expect("held").is_none());
    assert_eq!(fixture.probe_requests(), after_first, "probed once");
    done.store(true, Ordering::SeqCst);
    fixture.server.join().expect("fixture thread");

    // The host assertion skips the probe, even on an ignoring provider.
    let done = Arc::new(AtomicBool::new(false));
    let fixture = probe_fixture(false, false, Arc::clone(&done));
    let backend = probing_fixture_backend(fixture.endpoint.clone())
        .with_conditional_writes_verified_by_host();
    assert!(lock(backend).await.expect("written").is_some());
    assert_eq!(fixture.probe_requests(), 0);
    done.store(true, Ordering::SeqCst);
    fixture.server.join().expect("fixture thread");
}

/// `head_blob`, `get_blob` and `get_blob_range` report the provider's
/// `Last-Modified` time (#540).
#[tokio::test]
async fn s3_metadata_reports_the_last_modified_time() {
    use std::sync::{Arc, atomic::AtomicBool};
    use time::OffsetDateTime;

    let done = Arc::new(AtomicBool::new(false));
    let (endpoint, server) = serve_scripted_s3(
        |request| {
            assert_eq!(request.path, "/fixture/dated.bin");
            let ranged = request.headers.contains("\r\nrange:");
            let (status, body) = if ranged {
                ("206 Partial Content", "at")
            } else {
                ("200 OK", "dated")
            };
            ScriptedReply::Respond(
                status,
                "Last-Modified: Wed, 01 Jan 2020 00:00:00 GMT\r\nETag: \"fixture\"\r\n".to_string(),
                body.to_string(),
            )
        },
        Arc::clone(&done),
    );
    let backend = fixture_backend(endpoint);
    let expected = Some(OffsetDateTime::from_unix_timestamp(1_577_836_800).expect("2020"));

    let head = backend
        .head_blob("dated.bin")
        .await
        .expect("head")
        .expect("present");
    assert_eq!(head.last_modified, expected);
    let body = backend.get_blob("dated.bin").await.expect("get");
    assert_eq!(body.metadata.expect("metadata").last_modified, expected);
    let range = backend
        .get_blob_range("dated.bin", 1..3)
        .await
        .expect("range");
    assert_eq!(range.metadata.expect("metadata").last_modified, expected);

    done.store(true, std::sync::atomic::Ordering::SeqCst);
    server.join().expect("fixture thread");
}

#[tokio::test]
async fn copy_blob_percent_encodes_copy_source_header() {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    let done = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_server = Arc::clone(&seen);
    let (endpoint, server) = serve_scripted_s3(
        move |request| {
            let copy_source = request
                .headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("x-amz-copy-source"))
                .map(|(_, value)| value.trim().to_string())
                .expect("x-amz-copy-source header");
            seen_server.lock().expect("seen lock").push(copy_source);
            ScriptedReply::Respond(
                "200 OK",
                "Content-Type: application/xml\r\n".to_string(),
                "<CopyObjectResult><ETag>\"copied\"</ETag></CopyObjectResult>".to_string(),
            )
        },
        Arc::clone(&done),
    );
    let backend = fixture_backend(endpoint);

    let cases = [
        (
            "docs/file?versionId=old123",
            "fixture/docs/file%3fversionid%3dold123",
        ),
        ("docs/a#b%20+c d.txt", "fixture/docs/a%23b%2520%2bc%20d.txt"),
        (
            "café/日本語.txt",
            "fixture/caf%c3%a9/%e6%97%a5%e6%9c%ac%e8%aa%9e.txt",
        ),
    ];
    for (index, (from, _)) in cases.iter().enumerate() {
        backend
            .copy_blob(from, &format!("copied/{index}.bin"))
            .await
            .expect("copy_blob");
    }

    done.store(true, Ordering::SeqCst);
    server.join().expect("fixture thread");

    // `serve_scripted_s3` lowercases headers for matching; unit tests in `s3.rs`
    // also assert uppercase `%XX` hex and original case of `versionId`.
    let recorded = seen.lock().expect("seen lock").clone();
    let expected: Vec<String> = cases.iter().map(|(_, enc)| (*enc).to_string()).collect();
    assert_eq!(recorded, expected);
}

#[tokio::test]
async fn s3_refuses_plaintext_http_without_explicit_opt_in() {
    use graphql_orm_storage::{
        MultipartBlobStore, MultipartStartOptions, StorageError, StorageProviderErrorKind,
    };
    use std::{
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    let listener = TcpListener::bind("127.0.0.1:0").expect("owned loopback listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    let connections = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let server_connections = Arc::clone(&connections);
    let server_done = Arc::clone(&done);
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !server_done.load(Ordering::SeqCst) && Instant::now() < deadline {
            match listener.accept() {
                Ok(_) => {
                    server_connections.fetch_add(1, Ordering::SeqCst);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });

    let backend = S3StorageBackend::new(S3StorageConfig {
        endpoint_url: endpoint,
        region: "us-east-1".to_string(),
        bucket: "fixture".to_string(),
        key_prefix: None,
        access_key_id: "access".to_string(),
        secret_access_key: "secret".to_string(),
        path_style: true,
    });

    let assert_refused = |result: Result<(), StorageError>, label: &str| {
        let err = result.expect_err(label);
        assert!(!err.is_retryable(), "{label}: {err:?}");
        assert!(
            matches!(
                err,
                StorageError::RemoteProvider {
                    kind: StorageProviderErrorKind::SecurityNegotiation,
                    ..
                }
            ),
            "{label}: expected SecurityNegotiation, got {err:?}"
        );
    };

    assert_refused(backend.get_blob("a").await.map(drop), "get_blob");
    assert_refused(backend.head_blob("a").await.map(drop), "head_blob");
    assert_refused(backend.blob_exists("a").await.map(drop), "blob_exists");
    assert_refused(
        backend
            .put_blob(
                "a",
                StorageByteStream::from_bytes(Bytes::from_static(b"x")),
                BlobPutOptions::default(),
            )
            .await
            .map(drop),
        "put_blob",
    );
    assert_refused(backend.copy_blob("a", "b").await, "copy_blob");
    assert_refused(backend.delete_blob("a").await, "delete_blob");
    assert_refused(backend.delete_blob_once("a").await, "delete_blob_once");
    assert_refused(backend.list_blobs("").await.map(drop), "list_blobs");
    assert_refused(
        backend
            .start_multipart("a", MultipartStartOptions::default())
            .await
            .map(drop),
        "start_multipart",
    );
    assert_refused(
        backend.probe_conditional_create().await,
        "probe_conditional_create",
    );

    done.store(true, Ordering::SeqCst);
    server.join().expect("server thread");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        0,
        "plaintext http:// refusal must happen before any network connection"
    );
}

#[tokio::test]
async fn env_test_helper_opts_into_plaintext_http_for_http_endpoints() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    let listener = TcpListener::bind("127.0.0.1:0").expect("owned loopback listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    let connections = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let server_connections = Arc::clone(&connections);
    let server_done = Arc::clone(&done);
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !server_done.load(Ordering::SeqCst) && Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(error) => panic!("accept: {error}"),
            };
            server_connections.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && request.len() < 16_384 {
                if stream.read_exact(&mut byte).is_err() {
                    break;
                }
                request.push(byte[0]);
            }
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.flush();
            break;
        }
    });

    let backend = backend_for_env_config(S3StorageConfig {
        endpoint_url: endpoint,
        region: "us-east-1".to_string(),
        bucket: "test-bucket".to_string(),
        key_prefix: None,
        access_key_id: "fixture-key".to_string(),
        secret_access_key: "fixture-secret".to_string(),
        path_style: true,
    });

    let exists = backend
        .blob_exists("objects/probe.txt")
        .await
        .expect("http:// env test helper must opt into plaintext HTTP");
    assert!(!exists);

    done.store(true, Ordering::SeqCst);
    server.join().expect("server thread");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "http:// env test helper must reach the configured local endpoint"
    );
}

#[tokio::test]
async fn completed_multipart_matches_composite_sha256_with_an_opaque_etag() {
    assert_completed_multipart_matches(
        "v106/7c+/S7Gw2rTES3ZM+/tY8Thy//PqI4nWcFE8tg=-1",
        "COMPOSITE",
        "\"opaque-etag\"",
        "\"opaque-part-etag\"",
    )
    .await;
}

#[tokio::test]
async fn completed_multipart_falls_back_to_etag_for_non_matching_sha256() {
    // SHA-256 of "a" for the full-object case. Adding the suffix gives an
    // unrelated composite checksum, which must also fall back to the ETag.
    for (checksum, checksum_type) in [
        (
            "ypeBEsobvcr6wjGzmiPcTaeG7/gUfE5yuYB3ha/uSLs=",
            "FULL_OBJECT",
        ),
        (
            "ypeBEsobvcr6wjGzmiPcTaeG7/gUfE5yuYB3ha/uSLs=-1",
            "COMPOSITE",
        ),
    ] {
        assert_completed_multipart_matches(
            checksum,
            checksum_type,
            "\"b6ff9a06b7e20bcb2858c5b8ff744aea-1\"",
            "\"0cc175b9c0f1b6a831c399e269772661\"",
        )
        .await;
    }
}

async fn assert_completed_multipart_matches(
    checksum: &'static str,
    checksum_type: &'static str,
    etag: &'static str,
    part_etag: &str,
) {
    use graphql_orm_storage::{
        MultipartBlobStore, MultipartUploadHandle, PartReceipt, StorageBackend,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let done = Arc::new(AtomicBool::new(false));
    let (endpoint, server) = serve_scripted_s3(
        move |request| match request.method.as_str() {
            "GET" => ScriptedReply::Respond(
                "404 Not Found",
                String::new(),
                "<Error><Code>NoSuchUpload</Code></Error>".to_string(),
            ),
            "HEAD" => {
                assert!(request.headers.contains("x-amz-checksum-mode: enabled"));
                ScriptedReply::Respond(
                    "200 OK",
                    format!(
                        "ETag: {etag}\r\nx-amz-checksum-sha256: {checksum}\r\nx-amz-checksum-type: {checksum_type}\r\n"
                    ),
                    "a".to_string(),
                )
            }
            other => panic!("unexpected request {other}"),
        },
        Arc::clone(&done),
    );
    let backend = fixture_backend(endpoint);
    let result = backend
        .complete_multipart(
            &MultipartUploadHandle {
                backend: StorageBackend::S3,
                key: "already-published.bin".to_string(),
                upload_id: "completed".to_string(),
                if_not_exists: false,
            },
            &[PartReceipt {
                part_number: 1,
                size_bytes: 1,
                sha256: sha256_hex(b"a"),
                provider_tag: part_etag.to_string(),
            }],
        )
        .await;
    done.store(true, Ordering::SeqCst);
    server.join().expect("fixture thread");
    assert_eq!(result.expect("recognised object").size_bytes, 1);
}

#[tokio::test]
async fn missing_completed_multipart_distinguishes_a_missing_bucket() {
    use graphql_orm_storage::{
        MultipartBlobStore, MultipartUploadHandle, PartReceipt, StorageBackend, StorageError,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let done = Arc::new(AtomicBool::new(false));
    let (endpoint, server) = serve_scripted_s3(
        |request| {
            let code = match request.method.as_str() {
                "GET" if request.query.contains("uploadId=") => "NoSuchUpload",
                "HEAD" => {
                    return ScriptedReply::Respond("404 Not Found", String::new(), String::new());
                }
                "GET" => {
                    assert!(request.headers.contains("range: bytes=0-0"));
                    "NoSuchBucket"
                }
                other => panic!("unexpected request {other}"),
            };
            ScriptedReply::Respond(
                "404 Not Found",
                String::new(),
                format!("<Error><Code>{code}</Code></Error>"),
            )
        },
        Arc::clone(&done),
    );
    let backend = fixture_backend(endpoint);
    let result = backend
        .complete_multipart(
            &MultipartUploadHandle {
                backend: StorageBackend::S3,
                key: "unknown.bin".to_string(),
                upload_id: "completed".to_string(),
                if_not_exists: false,
            },
            &[PartReceipt {
                part_number: 1,
                size_bytes: 1,
                sha256: sha256_hex(b"a"),
                provider_tag: "\"0cc175b9c0f1b6a831c399e269772661\"".to_string(),
            }],
        )
        .await;
    done.store(true, Ordering::SeqCst);
    server.join().expect("fixture thread");
    assert!(
        matches!(result, Err(StorageError::Provider { .. })),
        "{result:?}"
    );
}
