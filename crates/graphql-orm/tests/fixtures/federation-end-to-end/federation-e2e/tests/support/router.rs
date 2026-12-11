use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use graphql_orm_router::{RouterConfig, StaticSubgraph};

pub(super) const SCOPE_HEADER: &str = "x-caller-scopes";

pub(super) struct RunningRouter {
    pub(super) address: SocketAddr,
    pub(super) composition_warnings: Vec<String>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl RunningRouter {
    pub(super) fn url(&self) -> String {
        format!("http://{}/graphql", self.address)
    }
}

impl Drop for RunningRouter {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Picks a free loopback port by binding and releasing it.
///
/// The router binds by address rather than accepting a listener, so the port
/// has to be chosen before it starts.
fn free_port() -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("reserve a router port");
    listener.local_addr().expect("reserved router address")
}

/// Starts the router on its own Ntex system thread.
///
/// The preparation result crosses back before the server starts so a
/// composition failure is reported as a composition failure rather than as a
/// connection refusal later.
pub(super) fn start_router(
    zones: SocketAddr,
    readings: SocketAddr,
) -> Result<RunningRouter, String> {
    let address = free_port();
    let (ready_sender, ready_receiver) = std::sync::mpsc::channel();
    let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("federation-e2e-router".to_string())
        .spawn(move || {
            ntex::rt::System::build()
                .name("federation-e2e-router")
                .build(ntex::rt::DefaultRuntime)
                .block_on(async move {
                    // The join test introspects the composed `Zone` type, and
                    // the router serves introspection only when enabled.
                    let config = RouterConfig::new(address)
                        .allow_anonymous_development(true)
                        .with_introspection(true)
                        .forward_header(SCOPE_HEADER)
                        .with_subgraph(StaticSubgraph::new(
                            "zones",
                            format!("http://{zones}/graphql"),
                            format!("http://{zones}/sdl"),
                        ))
                        .with_subgraph(StaticSubgraph::new(
                            "readings",
                            format!("http://{readings}/graphql"),
                            format!("http://{readings}/sdl"),
                        ));
                    let prepared = match config.prepare().await {
                        Ok(prepared) => prepared,
                        Err(error) => {
                            let _ = ready_sender.send(Err(error.to_string()));
                            return;
                        }
                    };
                    let _ = ready_sender.send(Ok(prepared.composition_warnings().to_vec()));
                    prepared
                        .run_until_shutdown(async move {
                            let _ = shutdown_signal.await;
                        })
                        .await
                        .expect("the router runs until it is asked to stop");
                });
        })
        .expect("spawn the router thread");

    let composition_warnings = ready_receiver
        .recv_timeout(Duration::from_secs(30))
        .expect("the router reports its preparation result")?;
    Ok(RunningRouter {
        address,
        composition_warnings,
        shutdown: Some(shutdown),
        thread: Some(thread),
    })
}

pub(super) async fn wait_until_ready(client: &reqwest::Client, address: SocketAddr) {
    let url = format!("http://{address}/readiness");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = client.get(&url).send().await
            && response.status().is_success()
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the router became ready within the deadline"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
