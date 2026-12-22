//! A request-local exchange for one authorized fetch. Neither peer supplies
//! metadata through the GraphQL envelope. Only the inner page enters Hive.
use std::sync::{Arc, OnceLock, Weak};

use hive_router::{
    GraphQLError, RouterAppState, RouterPaths, SubgraphHttpResponse,
    ntex::{
        ServiceFactory,
        http::{
            Method, Payload, Request,
            body::{Body, ResponseBody},
            header,
        },
        service::IntoServiceFactory,
        web,
    },
    pipeline::request_identifiers::RequestIdentifiersService,
    plugins::{
        hooks::{
            on_execute::OnExecuteStartHookPayload,
            on_subgraph_http_request::OnSubgraphHttpRequestHookPayload,
        },
        plugin_context::PluginContext,
        plugins_service::PluginService,
    },
    query_planner::{
        planner::plan_nodes::PlanNode,
        state::supergraph_state::{OperationKind, SupergraphState},
    },
    tokio::{sync::Semaphore, time::Instant},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{AuthenticatedPrincipal, RouterConfig, containment::contain, http_body::fetch_bounded};
use crate::{deadlines::DeadlineLayer, drain::Drain};

mod admission;
mod shape;
pub(crate) use admission::SharedExecutor;
use shape::PageShape;

const MEDIA: &str = "application/vnd.graphql-orm.continuation.v1+json";
const MAX_REPLY: usize = 16 * 1024 * 1024;

/// An in-process capability for one static subgraph. Does not hold credentials.
#[derive(Clone)]
pub struct ContinuationClient {
    app: Weak<OnceLock<RouterAppState>>,
    path: String,
    deadlines: DeadlineLayer,
    drain: Drain,
    target: Arc<Target>,
}

struct Target {
    subgraph: String,
    endpoint: reqwest::Url,
    http: reqwest::Client,
}

/// One complete GraphQL response and its verified private revision.
/// This type deliberately has no serialization or debug representation.
pub struct ContinuationPage {
    response: Value,
    revision: [u8; 32],
}

impl ContinuationPage {
    /// The ordinary GraphQL envelope, without transport metadata.
    pub fn response(&self) -> &Value {
        &self.response
    }

    /// The opaque value to present on the next invocation.
    pub fn revision(&self) -> &[u8; 32] {
        &self.revision
    }
}

/// A refusal or failed private exchange. Contains no upstream diagnostics.
#[derive(Debug, thiserror::Error)]
#[error("private query failed")]
pub struct ContinuationError;

impl ContinuationClient {
    pub(crate) fn new(
        config: &RouterConfig,
        subgraph: &str,
        app: Weak<OnceLock<RouterAppState>>,
        deadlines: DeadlineLayer,
        drain: Drain,
    ) -> Result<Self, ContinuationError> {
        config.authentication.as_ref().ok_or(ContinuationError)?;
        let selected = config
            .subgraphs
            .iter()
            .find(|s| s.name == subgraph)
            .ok_or(ContinuationError)?;
        let endpoint = reqwest::Url::parse(&selected.graphql_url).map_err(|_| ContinuationError)?;
        crate::config::require_secure_transport(&endpoint, false, "private endpoint")
            .map_err(|_| ContinuationError)?;
        let http = reqwest::Client::builder()
            .pool_max_idle_per_host(config.max_subgraph_connections_per_host)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| ContinuationError)?;
        Ok(Self {
            app,
            path: config.graphql_path.clone(),
            deadlines,
            drain,
            target: Arc::new(Target {
                subgraph: subgraph.to_owned(),
                endpoint,
                http,
            }),
        })
    }

    pub(crate) fn origin(&self) -> url::Origin {
        self.target.endpoint.origin()
    }

    /// Execute one named query on the running router's Ntex runtime.
    ///
    /// Supply a fresh delegated bearer (without the scheme), its expected
    /// subject, the exact document, operation name and JSON variables object.
    /// Use `None` on the first page. The returned future owns the only slot
    /// for this invocation's evidence. Dropping it discards the result.
    pub async fn query(
        &self,
        bearer: &str,
        subject: &str,
        document: &str,
        name: &str,
        variables: Value,
        previous: Option<[u8; 32]>,
    ) -> Result<ContinuationPage, ContinuationError> {
        if !variables.is_object() || name.is_empty() {
            return Err(ContinuationError);
        }
        // The router finishes this query before a graceful shutdown ends,
        // and accepts none after it has started.
        let _active = self.drain.begin().ok_or(ContinuationError)?;
        let state = self
            .app
            .upgrade()
            .and_then(|app| app.get().cloned())
            .ok_or(ContinuationError)?;
        let operation =
            json!({"query": document, "operationName": name, "variables": variables}).to_string();
        let call = Arc::new(Invocation {
            target: self.target.clone(),
            subject: subject.to_owned(),
            operation,
            previous,
            schema: OnceLock::new(),
            authorized: OnceLock::new(),
            dispatched: OnceLock::new(),
            page: OnceLock::new(),
        });
        let request = self.boxed_request(state, bearer, call.clone());
        let result = contain("private query", request)
            .await
            .ok_or(ContinuationError)??;
        let page = call.page.get().ok_or(ContinuationError)?;
        // Also reject failures during projection, missing fields replaced
        // with nulls, or any other divergence from the attested page.
        if result != page.response {
            return Err(ContinuationError);
        }
        Ok(ContinuationPage {
            response: result,
            revision: page.revision,
        })
    }

    // As in OutermostLayer, release the stack frame used to construct the
    // Ntex pipeline future before polling it. Hosts can join several queries.
    #[inline(never)]
    fn boxed_request<'a>(
        &'a self,
        state: RouterAppState,
        bearer: &'a str,
        call: Arc<Invocation>,
    ) -> futures::future::LocalBoxFuture<'a, Result<Value, ContinuationError>> {
        Box::pin(self.execute(state, bearer, call))
    }

    async fn execute(
        &self,
        state: RouterAppState,
        bearer: &str,
        call: Arc<Invocation>,
    ) -> Result<Value, ContinuationError> {
        // Reuse the running schema, plugin registry, persisted-document gate,
        // authentication, limits, planner and executor. No private listener.
        let paths = RouterPaths::new(self.path.clone(), None, None);
        let app = web::App::<RouterAppState>::new()
            .middleware(RequestIdentifiersService)
            .middleware(PluginService::new(paths.clone(), None))
            .middleware(self.deadlines.clone())
            .configure(move |routes| hive_router::configure_ntex_app(routes, &paths, None))
            .into_factory()
            .pipeline(state)
            .await
            .map_err(|_| ContinuationError)?;
        let body = call.operation.clone();
        let len = body.len();
        let mut request =
            Request::with_payload(Payload::from_stream(futures::stream::once(async move {
                Ok(body.into())
            })));
        request.head_mut().method = Method::POST;
        *request.uri_mut() = self.path.parse().map_err(|_| ContinuationError)?;
        let headers = request.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        );
        headers.insert(
            header::CONTENT_LENGTH,
            len.to_string().parse().map_err(|_| ContinuationError)?,
        );
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {bearer}")
                .parse()
                .map_err(|_| ContinuationError)?,
        );
        request.extensions_mut().insert(call);
        let mut result = Box::pin(app.call(request))
            .await
            .map_err(|_| ContinuationError)?;
        if result.status() != hive_router::http::StatusCode::OK {
            return Err(ContinuationError);
        }
        match result.take_body() {
            ResponseBody::Body(Body::Bytes(bytes)) | ResponseBody::Other(Body::Bytes(bytes)) => {
                serde_json::from_slice(&bytes).map_err(|_| ContinuationError)
            }
            _ => Err(ContinuationError),
        }
    }
}

pub(crate) struct Invocation {
    target: Arc<Target>,
    subject: String,
    operation: String,
    previous: Option<[u8; 32]>,
    schema: OnceLock<Arc<SupergraphState>>,
    authorized: OnceLock<PageShape>,
    dispatched: OnceLock<()>,
    page: OnceLock<ContinuationPage>,
}

#[derive(Serialize)]
struct Exchange<'a> {
    invocation: [u8; 32],
    subject: &'a str,
    subgraph: &'a str,
    operation: &'a str,
    delegated: &'a str,
    previous: Option<[u8; 32]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    evidence: [u8; 32],
    revision: [u8; 32],
    response: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Complete {
    data: serde_json::Map<String, Value>,
}

impl Invocation {
    pub(crate) fn subgraph(&self) -> &str {
        &self.target.subgraph
    }

    pub(crate) fn private_media_type(headers: &hive_router::ntex::http::HeaderMap) -> bool {
        headers.get_all(header::CONTENT_TYPE).any(|value| {
            value.to_str().is_ok_and(|s| {
                s.split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .eq_ignore_ascii_case(MEDIA)
            })
        })
    }

    pub(crate) fn selected(context: &PluginContext) -> Option<Arc<Self>> {
        context.get_ref::<Arc<Self>>().map(|call| Arc::clone(&call))
    }

    pub(crate) fn failure() -> GraphQLError {
        GraphQLError::from_message_and_code("private query failed", "PRIVATE_QUERY_FAILED")
    }

    pub(crate) fn pin_schema(&self, schema: &Arc<SupergraphState>) {
        self.schema.get_or_init(|| schema.clone());
    }

    pub(crate) fn permits(
        &self,
        payload: &OnExecuteStartHookPayload<'_>,
        principal: Option<&AuthenticatedPrincipal>,
    ) -> bool {
        if principal.is_none_or(|p| p.subject() != self.subject)
            || !payload.errors.is_empty()
            || !matches!(payload.operation_for_plan.parts().0, OperationKind::Query)
            || !matches!(payload.query_plan.node(), Some(PlanNode::Fetch(fetch)) if fetch.service_name == self.target.subgraph)
        {
            return false;
        }
        let Some(schema) = self.schema.get() else {
            return false;
        };
        PageShape::compile(
            schema,
            &payload.operation_for_plan.selection_set,
            payload.variable_values.as_ref(),
        )
        .is_some_and(|shape| self.authorized.set(shape).is_ok())
    }

    pub(crate) async fn exchange(
        &self,
        payload: &OnSubgraphHttpRequestHookPayload<'_>,
        slots: Option<&Semaphore>,
        deadline: Instant,
    ) -> Result<String, ContinuationError> {
        admission::private_exchange(slots, deadline, &self.page, self.fetch(payload, deadline))
            .await
    }

    async fn fetch(
        &self,
        payload: &OnSubgraphHttpRequestHookPayload<'_>,
        deadline: Instant,
    ) -> Result<(ContinuationPage, String), ContinuationError> {
        let shape = self.authorized.get().ok_or(ContinuationError)?;
        self.dispatched.set(()).map_err(|_| ContinuationError)?;
        if payload.subgraph_name != self.target.subgraph
            || reqwest::Url::parse(&payload.endpoint.to_string())
                .ok()
                .as_ref()
                != Some(&self.target.endpoint)
            || !payload.execution_request.is_query
        {
            return Err(ContinuationError);
        }
        let mut credentials = payload
            .execution_request
            .headers
            .get_all(reqwest::header::AUTHORIZATION)
            .iter();
        let credential = credentials.next().ok_or(ContinuationError)?;
        if credentials.next().is_some() {
            return Err(ContinuationError);
        }
        let mut invocation = [0; 32];
        getrandom::fill(&mut invocation).map_err(|_| ContinuationError)?;
        let request = serde_json::to_vec(&Exchange {
            invocation,
            subject: &self.subject,
            subgraph: payload.subgraph_name,
            operation: &self.operation,
            delegated: std::str::from_utf8(&payload.body).map_err(|_| ContinuationError)?,
            previous: self.previous,
        })
        .map_err(|_| ContinuationError)?;
        let digest = Sha256::new().chain_update(&request);
        let result = fetch_bounded(
            self.target
                .http
                .post(self.target.endpoint.clone())
                .header(reqwest::header::AUTHORIZATION, credential)
                .header(reqwest::header::CONTENT_TYPE, MEDIA)
                .body(request)
                .timeout(admission::remaining(deadline)?),
            MAX_REPLY,
            false,
            |r| {
                let mut types = r.headers().get_all(reqwest::header::CONTENT_TYPE).iter();
                if r.status() == reqwest::StatusCode::OK
                    && types.next().is_some_and(|t| t == MEDIA)
                    && types.next().is_none()
                {
                    Ok(())
                } else {
                    Err(ContinuationError)
                }
            },
            |_| ContinuationError,
        )
        .await?;
        let (page, body) = verify(digest, self.previous, &result.bytes)?;
        if !shape.matches(&page.response["data"]) {
            return Err(ContinuationError);
        }
        Ok((page, body))
    }

    pub(crate) fn subgraph_response(
        result: Result<String, ContinuationError>,
    ) -> SubgraphHttpResponse {
        // Never hand private wire bytes or upstream diagnostics to the engine,
        // including when a host enables full subgraph error logging.
        let body = result
            .unwrap_or_else(|_| r#"{"errors":[{"message":"private query failed"}]}"#.to_owned());
        let mut headers = hive_router::http::HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        SubgraphHttpResponse {
            status: reqwest::StatusCode::OK,
            headers: Arc::new(headers),
            body: body.into(),
        }
    }
}

fn verify(
    digest: Sha256,
    previous: Option<[u8; 32]>,
    bytes: &[u8],
) -> Result<(ContinuationPage, String), ContinuationError> {
    // Serde also accepts positional arrays for structs. Only named
    // objects are valid here, with each required field present once.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(ContinuationError);
    }
    let Reply {
        evidence,
        revision,
        response,
    } = serde_json::from_slice(bytes).map_err(|_| ContinuationError)?;
    let expected = digest
        .chain_update(revision)
        .chain_update(response.as_bytes())
        .finalize();
    if !bool::from(evidence.ct_eq(expected.as_slice()))
        || previous.is_some_and(|prior| !bool::from(prior.ct_eq(&revision)))
    {
        return Err(ContinuationError);
    }
    if !response.trim_start().starts_with('{') {
        return Err(ContinuationError);
    }
    let Complete { data } = serde_json::from_str(&response).map_err(|_| ContinuationError)?;
    if data.is_empty() || data.values().any(Value::is_null) {
        return Err(ContinuationError);
    }
    Ok((
        ContinuationPage {
            response: json!({"data": data}),
            revision,
        },
        response,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(request: &[u8], response: &str) -> Value {
        let revision = [6_u8; 32];
        let evidence: [u8; 32] = Sha256::new()
            .chain_update(request)
            .chain_update(revision)
            .chain_update(response)
            .finalize()
            .into();
        json!({"revision": revision, "evidence":evidence, "response":response})
    }

    #[test]
    fn evidence_cannot_be_reused_across_invocations_or_mixed_with_other_pages() {
        let request = json!({"subject":"reader","subgraph":"items","operation":"Page","delegated":"query { items }","variables":{"after":1},"invocation":[1],"previous":null});
        let bytes = serde_json::to_vec(&request).unwrap();
        let good = reply(&bytes, r#"{"data":{"items":[]}}"#);
        let encoded = serde_json::to_vec(&good).unwrap();
        let digest = Sha256::new().chain_update(&bytes);
        assert!(verify(digest.clone(), None, &encoded).is_ok());
        for field in request.as_object().unwrap().keys() {
            let mut different = request.clone();
            different[field] = json!("other");
            assert!(
                verify(
                    Sha256::new().chain_update(different.to_string()),
                    None,
                    &encoded
                )
                .is_err()
            );
        }
        for (field, value) in [
            ("response", json!(r#"{"data":{"items":[1]}}"#)),
            ("revision", json!(([5_u8; 32]))),
            ("evidence", json!(([1_u8; 31]))),
            ("extra", json!(true)),
        ] {
            let mut mixed = good.clone();
            mixed[field] = value;
            assert!(verify(digest.clone(), None, mixed.to_string().as_bytes()).is_err());
        }
        for field in ["revision", "response", "evidence"] {
            let mut missing = good.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(verify(digest.clone(), None, missing.to_string().as_bytes()).is_err());
            let duplicate = format!(r#"{{"{field}":{},{}"#, good[field], &good.to_string()[1..]);
            assert!(verify(digest.clone(), None, duplicate.as_bytes()).is_err());
        }
    }

    #[test]
    fn valid_evidence_cannot_turn_a_partial_response_into_a_page() {
        for partial in [
            r#"{"data":null}"#,
            r#"{"data":{}}"#,
            r#"{"data":{"items":null}}"#,
            r#"{"data":{"items":[]},"errors":[{"message":"sensitive"}]}"#,
            r#"{"data":{"items":[]},"extensions":{}}"#,
            r#"{"data":{"items":[]},"hasNext":true}"#,
            r#"{"data":{"items":[]},"data":{"items":[]}}"#,
            r#"[{"items":[]}]"#,
        ] {
            assert!(
                verify(
                    Sha256::new(),
                    None,
                    reply(b"", partial).to_string().as_bytes()
                )
                .is_err()
            );
        }
    }
}
