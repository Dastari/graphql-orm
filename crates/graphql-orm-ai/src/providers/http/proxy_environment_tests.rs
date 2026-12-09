//! Proxy environment variables are process-wide, so the probe runs in a child
//! copy of this test binary instead of mutating the parent environment.

const CHILD_MODE: &str = "GRAPHQL_ORM_AI_PROXY_PROBE";
const CHILD_TEST: &str = "providers::http::proxy_environment_tests::proxy_environment_probe";

/// Sends one request through a provider client. Runs only when spawned by
/// [`run_probe`].
#[tokio::test]
#[ignore = "spawned by the proxy environment tests"]
async fn proxy_environment_probe() {
    let Some(mode) = std::env::var_os(CHILD_MODE) else {
        return;
    };
    let builder = if mode == "environment" {
        super::client::client_builder_with_proxy(super::ProviderProxy::Environment)
    } else {
        super::client::client_builder()
    };
    let client = builder
        .expect("builder")
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .expect("client");
    let _ = client.get("http://proxy-probe.invalid/").send().await;
}

/// Returns whether the child's request reached the proxy named in its
/// environment.
fn run_probe(mode: &str) -> bool {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("proxy listener");
    let proxy = format!("http://{}", listener.local_addr().expect("proxy address"));
    let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            CHILD_TEST,
            "--exact",
            "--ignored",
            "--test-threads=1",
            "--quiet",
        ])
        .env(CHILD_MODE, mode)
        .env("HTTP_PROXY", &proxy)
        .env("http_proxy", &proxy)
        .env("ALL_PROXY", &proxy)
        .env("all_proxy", &proxy)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .status()
        .expect("probe child should run");
    assert!(status.success(), "probe child failed: {status}");
    listener
        .set_nonblocking(true)
        .expect("non-blocking listener");
    listener.accept().is_ok()
}

#[test]
fn provider_clients_ignore_proxy_environment_by_default() {
    assert!(
        !run_probe("default"),
        "a provider client followed the proxy environment"
    );
}

#[test]
fn provider_clients_follow_proxy_environment_only_when_opted_in() {
    assert!(
        run_probe("environment"),
        "an opted-in provider client should use the proxy environment"
    );
}
