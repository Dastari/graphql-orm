//! Contains panics to the request or WebSocket operation that caused them.
//!
//! A panic that unwinds out of a request handler would end the connection task
//! that runs it, and with it every other request on that connection. These
//! helpers turn it into the same generic internal error that clients get for
//! any other unexpected failure.
//!
//! The log entry names the stage only. A panic message can quote a document, a
//! variable or a credential, so it is never logged here. The process-wide panic
//! hook still receives it: the `graphql-orm-router` executable installs one that
//! prints the location only, and an embedding host decides for itself.

use std::{any::Any, future::Future, panic::AssertUnwindSafe};

use futures::{FutureExt as _, future::LocalBoxFuture};
use hive_router::{
    http::StatusCode,
    ntex::{
        SharedCfg,
        http::{Request, Response},
        service::{Middleware, Service, ServiceCtx},
        web,
    },
};

/// Message and code of the error that replaces the result of a panicked
/// request.
pub(crate) const INTERNAL_ERROR: (&str, &str) = ("Internal server error", "INTERNAL_SERVER_ERROR");

/// Logs a contained panic by stage and discards its payload.
pub(crate) fn report(stage: &'static str, panic: Box<dyn Any + Send>) {
    hive_router::tracing::error!(stage, "recovered from an unexpected panic");
    // A payload's own destructor may panic as well. Leaking it is safer than
    // unwinding again.
    if let Err(second) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(panic))) {
        std::mem::forget(second);
    }
}

/// Runs `work`, and returns `None` after reporting if it panics.
///
/// Callers must not use state that `work` may have left half-changed.
pub(crate) async fn contain<T>(stage: &'static str, work: impl Future<Output = T>) -> Option<T> {
    match AssertUnwindSafe(work).catch_unwind().await {
        Ok(value) => Some(value),
        Err(panic) => {
            report(stage, panic);
            None
        }
    }
}

/// [`contain`] for code that does not wait, such as a host's own callbacks.
pub(crate) fn contain_now<T>(stage: &'static str, work: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(AssertUnwindSafe(work)) {
        Ok(value) => Some(value),
        Err(panic) => {
            report(stage, panic);
            None
        }
    }
}

/// Answers a panicked HTTP request with a generic internal error.
///
/// This wraps the whole application, including its routing and middleware, and
/// works on plain HTTP requests because the inner request no longer exists
/// after unwinding.
pub(crate) struct PanicContainment;

impl<S> Middleware<S, SharedCfg> for PanicContainment {
    type Service = PanicContainmentService<S>;

    fn create(&self, service: S, _cfg: SharedCfg) -> Self::Service {
        PanicContainmentService { service }
    }
}

pub(crate) struct PanicContainmentService<S> {
    service: S,
}

impl<S> PanicContainmentService<S>
where
    S: Service<Request, Response = web::WebResponse, Error = web::Error>,
{
    /// Keeps the large future of a whole request off the stack, where it would
    /// take room that Hive's recursion needs. A function of its own, so that
    /// its stack frame is gone before the future runs.
    #[inline(never)]
    fn handle<'a>(
        &'a self,
        request: Request,
        ctx: &'a ServiceCtx<'_, Self>,
    ) -> LocalBoxFuture<'a, Result<web::WebResponse, web::Error>> {
        Box::pin(ctx.call(&self.service, request))
    }
}

impl<S> Service<Request> for PanicContainmentService<S>
where
    S: Service<Request, Response = web::WebResponse, Error = web::Error>,
{
    type Response = Response;
    type Error = S::Error;

    hive_router::ntex::forward_ready!(service);

    async fn call(
        &self,
        request: Request,
        ctx: ServiceCtx<'_, Self>,
    ) -> Result<Self::Response, Self::Error> {
        match contain("HTTP request", self.handle(request, &ctx)).await {
            Some(result) => result.map(Into::into),
            None => Ok(internal_error_response()),
        }
    }
}

fn internal_error_response() -> Response {
    let (message, code) = INTERNAL_ERROR;
    Response::build(StatusCode::INTERNAL_SERVER_ERROR).json(&serde_json::json!({
        "errors": [{"message": message, "extensions": {"code": code}}]
    }))
}
