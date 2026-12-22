//! One drain for everything a router serves.
//!
//! Each Ntex worker has a runtime of its own, but the workers share pooled
//! subgraph, key-set, continuation and byte-route connections. The task that
//! drives a connection stays on the runtime that opened it. Ntex stops each
//! worker as soon as its own HTTP connections have ended, so an idle worker
//! took connections away from operations that still ran on other workers. It
//! also never counts upgraded WebSocket connections.
//!
//! [`Drain`] counts all accepted work of one router. A worker that has finished
//! its own keeps its runtime alive until the count is zero. Ntex bounds that
//! wait with the graceful shutdown timeout, so the time limit does not change.

use std::{cell::Cell, io, net::TcpListener, sync::Arc};

use hive_router::{
    ntex::{
        self, SharedCfg,
        http::{HttpService, Request, Response, ResponseError},
        io::Io,
        server::{ServerAppConfig, ServerBuilder},
        service::{Ctx, IntoServiceFactory, Service, ServiceFactory, State},
    },
    tokio::sync::watch,
};

/// Every open WebSocket connection waits for `stopping`, so a change notifies
/// only when it can end a wait: `stopping` turning true, and the last work
/// ending after that. The flag and the count change under one lock, so of a
/// `stop` and a last `drop` at the same moment the later one notifies.
#[derive(Default)]
struct Progress {
    stopping: bool,
    active: usize,
}

/// Shared by every worker, WebSocket connection and private query of a router.
#[derive(Clone)]
pub(crate) struct Drain(Arc<watch::Sender<Progress>>);

/// Work that keeps the workers running until it is dropped.
pub(crate) struct Active(Drain);

impl Default for Drain {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(Progress::default())))
    }
}

impl Drain {
    /// Counts new work, or refuses it once the shutdown has started.
    pub(crate) fn begin(&self) -> Option<Active> {
        let mut accepted = false;
        self.0.send_if_modified(|progress| {
            accepted = !progress.stopping;
            progress.active += usize::from(accepted);
            false
        });
        accepted.then(|| Active(self.clone()))
    }

    /// Counts something that ends by itself during a shutdown.
    pub(crate) fn track(&self) -> Active {
        self.0.send_if_modified(|progress| {
            progress.active += 1;
            false
        });
        Active(self.clone())
    }

    pub(crate) fn stop(&self) {
        self.0
            .send_if_modified(|progress| !std::mem::replace(&mut progress.stopping, true));
    }

    pub(crate) fn is_stopping(&self) -> bool {
        self.0.borrow().stopping
    }

    pub(crate) async fn stopping(&self) {
        // The sender lives in `self`, so the channel cannot close.
        let _ = self.0.subscribe().wait_for(|now| now.stopping).await;
    }

    /// Resolves once nothing is active. Without a [`Drain::stop`], the end of
    /// the last work does not wake a caller that already waits.
    async fn finished(&self) {
        let _ = self.0.subscribe().wait_for(|now| now.active == 0).await;
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.0.0.send_if_modified(|progress| {
            progress.active -= 1;
            progress.stopping && progress.active == 0
        });
    }
}

/// Backlog that `ntex::web::HttpServer` uses for the listeners it binds.
const BACKLOG: i32 = 1024;

/// Binds an address as `ntex::web::HttpServer` does.
pub(crate) fn bind(address: std::net::SocketAddr) -> io::Result<TcpListener> {
    ntex::server::create_tcp_listener(address, BACKLOG)
}

/// Serves a web application on a listener, as `ntex::web::HttpServer` does.
/// That type offers no way to extend how a worker stops.
pub(crate) fn listen<Cfg, F, I, Sf>(
    server: ServerBuilder<Cfg>,
    listener: TcpListener,
    config: SharedCfg,
    drain: Drain,
    application: F,
) -> io::Result<ServerBuilder<Cfg>>
where
    Cfg: ServerAppConfig,
    Cfg::State: 'static,
    F: AsyncFn(&Cfg::State) -> I + Send + Clone + 'static,
    I: IntoServiceFactory<Sf, Cfg::State, Request> + 'static,
    Sf: ServiceFactory<Cfg::State, Request> + 'static,
    Sf::Res: Into<Response>,
    Sf::Error: ResponseError,
    Sf::InitError: ntex::error::IntoFailure,
{
    let name = format!("ntex-web-service-{}", listener.local_addr()?);
    server.listen(name, listener, config, async move |state: &Cfg::State| {
        Worker {
            http: HttpService::<_, State<Cfg::State, Io>, _>::new(application(state).await),
            active: Cell::new(Some(drain.track())),
            drain: drain.clone(),
        }
    })
}

/// The HTTP service of one worker.
struct Worker<H> {
    http: H,
    active: Cell<Option<Active>>,
    drain: Drain,
}

impl<H, St> Service<St, Io> for Worker<H>
where
    St: Clone,
    H: Service<St, State<St, Io>>,
{
    type Res = H::Res;
    type Error = H::Error;

    ntex::forward_bind!(St, http);
    ntex::forward_ready!(St, http);

    async fn call(&self, io: Io, ctx: Ctx<'_, Self, St>) -> Result<Self::Res, Self::Error> {
        let state = ctx.st().clone();
        ctx.call(&self.http, State { req: io, state }).await
    }

    async fn shutdown(&self, ctx: Ctx<'_, Self, St>) {
        // Off Unix, Ntex may stop its servers on a signal by itself.
        self.drain.stop();
        ctx.shutdown(&self.http).await;
        drop(self.active.take());
        self.drain.finished().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt as _;
    use std::{
        future::Future,
        pin::pin,
        sync::atomic::{AtomicUsize, Ordering},
        task::{Context, Poll, Wake, Waker},
    };

    #[derive(Default)]
    struct Wakes(AtomicUsize);

    impl Wake for Wakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Wakes {
        fn count(&self) -> usize {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn work_wakes_waiters_only_when_it_ends_the_wait() {
        let drain = Drain::default();
        let connections = Arc::new(Wakes::default());
        let waker = Waker::from(connections.clone());
        let mut open: Vec<_> = (0..3).map(|_| Box::pin(drain.stopping())).collect();
        for connection in &mut open {
            assert!(
                connection
                    .as_mut()
                    .poll(&mut Context::from_waker(&waker))
                    .is_pending()
            );
        }
        // Another connection opens and closes, and a private query runs.
        drop(drain.track());
        drop(drain.begin().unwrap());
        let [first, last] = [drain.track(), drain.begin().unwrap()];
        assert_eq!(connections.count(), 0, "ordinary work woke connections");
        drain.stop();
        assert_eq!(connections.count(), 3);

        let worker = Arc::new(Wakes::default());
        let waker = Waker::from(worker.clone());
        let mut finished = pin!(drain.finished());
        let mut poll = || finished.as_mut().poll(&mut Context::from_waker(&waker));
        assert!(poll().is_pending());
        drop(first);
        drop(drain.track());
        assert_eq!(worker.count(), 0, "work that is not the last woke a worker");
        drop(last);
        assert_eq!(worker.count(), 1);
        assert!(poll().is_ready());
    }

    /// The flag and the count change under one lock, so a `stop` and the end of
    /// the last work always happen in one of these orders, and a worker starts
    /// to wait at one of these points.
    #[test]
    fn no_order_of_stop_last_work_and_waiting_loses_the_wakeup() {
        for order in ["swd", "sdw", "wsd", "wds", "dws", "dsw"] {
            let drain = Drain::default();
            let mut last = Some(drain.track());
            let worker = Arc::new(Wakes::default());
            let waker = Waker::from(worker.clone());
            let mut finished = pin!(drain.finished());
            let mut done = false;
            for (step, event) in order.chars().enumerate() {
                match event {
                    's' => drain.stop(),
                    'd' => drop(last.take()),
                    _ => {
                        done = finished
                            .as_mut()
                            .poll(&mut Context::from_waker(&waker))
                            .is_ready()
                    }
                }
                // A runtime polls a waiting worker again only after a wake-up.
                if !done && worker.0.swap(0, Ordering::SeqCst) > 0 {
                    done =
                        finished.as_mut().poll(&mut Context::from_waker(&waker)) == Poll::Ready(());
                }
                assert!(!done || last.is_none(), "{order}: ended early at {step}");
            }
            assert!(done, "{order}: the worker was never woken");
        }
    }

    #[test]
    fn a_finished_worker_waits_for_all_accepted_work() {
        let drain = Drain::default();
        let idle_worker = drain.track();
        let busy_worker = drain.track();
        let operation = drain.begin().unwrap();
        assert!(drain.stopping().now_or_never().is_none());

        drain.stop();
        drain.stop();
        assert!(drain.is_stopping());
        assert!(drain.stopping().now_or_never().is_some());
        assert!(drain.begin().is_none(), "no new work after the signal");

        drop(idle_worker);
        assert!(drain.finished().now_or_never().is_none());
        drop(busy_worker);
        assert!(drain.finished().now_or_never().is_none());
        drop(operation);
        assert!(drain.finished().now_or_never().is_some());
    }

    /// `stop` and the end of the last work race on real threads, so they can also
    /// meet halfway through each other.
    #[test]
    fn a_waiting_worker_wakes_when_the_last_work_ends() {
        let runtime = hive_router::tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        for round in 0..2_000 {
            let drain = Drain::default();
            let last = drain.track();
            let start = std::sync::Barrier::new(3);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    drain.stop();
                });
                scope.spawn(|| {
                    start.wait();
                    drop(last);
                });
                let finished = runtime.block_on(async {
                    start.wait();
                    let limit = std::time::Duration::from_secs(30);
                    hive_router::tokio::time::timeout(limit, drain.finished()).await
                });
                assert!(
                    finished.is_ok(),
                    "round {round}: the worker was never woken"
                );
            });
        }
    }
}
