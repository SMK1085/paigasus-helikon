//! [`AgUiRoute`] — AG-UI 1.0 outside AgentCore, on a path of the developer's choice.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{header::WWW_AUTHENTICATE, HeaderValue, StatusCode},
    middleware::{from_fn_with_state, Next},
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use paigasus_helikon_runtime_axum::{with_health_route, AuthLayer, ServerError};

use crate::{
    agui::{marker, sse, types::Rules},
    server::{AgentCoreServer, AppState},
};

/// Builds an axum [`Router`] that serves the agent over AG-UI 1.0 with none of the
/// AgentCore rules.
///
/// Get one with [`AgentCoreServer::agui_route`]. The router has these routes:
///
/// - `POST` on the path that you choose: a `RunAgentInput` body in, an SSE stream of
///   AG-UI events out. The [`AuthLayer`] protects it. AgentCore's session header has no
///   effect here, and `threadId` and `runId` are necessary, as AG-UI 1.0 demands.
/// - `GET /healthz`: `200` with `{"status":"ok"}`. It is outside the authentication.
/// - `GET /.well-known/paigasus-helikon.json`, only after
///   [`marker_route(true)`](AgUiRoute::marker_route): the framework name and version
///   (see [`paigasus_helikon_core::markers`]). It is outside the authentication. A tool
///   can then see that this agent uses Helikon. The router does not have it by default,
///   because your app can have the path already, for example from a second `AgUiRoute`.
///
/// ```no_run
/// # use std::sync::Arc;
/// # use paigasus_helikon_runtime_agentcore::AgentCoreServer;
/// # use paigasus_helikon_runtime_axum::AuthLayer;
/// # async fn run(
/// #     agent: Arc<dyn paigasus_helikon_core::Agent<()>>,
/// #     auth: Arc<dyn AuthLayer>,
/// # ) -> Result<(), Box<dyn std::error::Error>> {
/// let server = AgentCoreServer::<()>::builder()
///     .agent(agent)
///     .with_default_context()
///     .build()?;
/// let app = server
///     .agui_route("/ag-ui")
///     .auth(auth)
///     .marker_route(true) // a tool can see that this agent uses Helikon
///     .router();
///
/// let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
/// axum::serve(listener, app).await?;
/// # Ok(())
/// # }
/// ```
#[must_use = "call `router` to get the axum router"]
pub struct AgUiRoute<Ctx> {
    state: AppState<Ctx>,
    path: String,
    auth: Option<Arc<dyn AuthLayer>>,
    health: bool,
    marker: bool,
}

impl<Ctx: Send + Sync + 'static> AgentCoreServer<Ctx> {
    /// Serve the agent over AG-UI 1.0 at `path`, outside AgentCore. See [`AgUiRoute`].
    pub fn agui_route(&self, path: impl Into<String>) -> AgUiRoute<Ctx> {
        AgUiRoute {
            state: self.state_for_agui(),
            path: path.into(),
            auth: None,
            health: true,
            marker: self.state_for_agui().marker_route.unwrap_or(false),
        }
    }
}

impl<Ctx: Send + Sync + 'static> AgUiRoute<Ctx> {
    /// Set the authentication layer of the AG-UI path. If unset, all requests are
    /// admitted without authentication.
    ///
    /// [`BearerAuth`](paigasus_helikon_runtime_axum::BearerAuth) is a ready layer for one
    /// shared bearer value. The layer runs before the server reads the body. An identity that it puts into
    /// `parts.extensions` reaches the
    /// [`ContextProvider`](paigasus_helikon_runtime_axum::ContextProvider).
    pub fn auth(mut self, auth: Arc<dyn AuthLayer>) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Leave out `GET /healthz`, for an app that already has this route. Two routes with
    /// this path in one app make axum panic.
    pub fn without_health_route(mut self) -> Self {
        self.health = false;
        self
    }

    /// Add or leave out the marker document. The default is off, or the value of
    /// [`AgentCoreServerBuilder::marker_route`](crate::AgentCoreServerBuilder::marker_route).
    pub fn marker_route(mut self, enabled: bool) -> Self {
        self.marker = enabled;
        self
    }

    /// Build the router. It spawns nothing, and you can merge it into a larger app.
    ///
    /// # Panics
    ///
    /// Panics if axum does not accept the path: it must start with `/`, and it must not
    /// be `/healthz` while the health route is on. With `marker_route(true)`, the path
    /// must not be `/.well-known/paigasus-helikon.json`, and a merge with a second
    /// router that has this path panics.
    pub fn router(self) -> Router {
        let mut run = post(run::<Ctx>);
        if let Some(auth) = self.auth {
            run = run.layer(from_fn_with_state(auth, authenticate));
        }
        let mut router = Router::new().route(&self.path, run);
        if self.health {
            router = with_health_route(router);
        }
        router = marker::mount(router, self.marker);
        router.with_state(self.state)
    }
}

/// `POST` on the chosen path.
async fn run<Ctx: Send + Sync + 'static>(
    State(state): State<AppState<Ctx>>,
    request: Request,
) -> Response {
    sse::run(state, request, Rules::Protocol, None).await
}

/// Ask the [`AuthLayer`], and put the parts that it changed back into the request.
async fn authenticate(
    State(auth): State<Arc<dyn AuthLayer>>,
    request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    match auth.authenticate(&mut parts).await {
        Ok(()) => next.run(Request::from_parts(parts, body)).await,
        Err(rejection) => {
            let mut response = ServerError::from(rejection).into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                if let Some(challenge) = auth.challenge() {
                    response
                        .headers_mut()
                        .insert(WWW_AUTHENTICATE, HeaderValue::from_static(challenge));
                }
            }
            response
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use axum::{body::Body, routing::get};
    use futures_util::stream::{self, BoxStream, StreamExt as _};
    use paigasus_helikon_core::{
        Agent, AgentError, AgentEvent, AgentInput, CancellationToken, RunContext, TokenUsage,
    };
    use paigasus_helikon_runtime_axum::BearerAuth;
    use serde_json::{json, Value};
    use tower::ServiceExt as _;

    use super::*;

    /// Completes at once, or never when it has a token to publish.
    struct TestAgent {
        hang: Option<tokio::sync::mpsc::UnboundedSender<CancellationToken>>,
    }

    #[async_trait]
    impl Agent<()> for TestAgent {
        fn name(&self) -> &str {
            "test"
        }
        fn description(&self) -> &str {
            "completes at once, or never"
        }
        async fn run(
            &self,
            ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            if let Some(tx) = &self.hang {
                tx.send(ctx.cancel().clone()).unwrap();
                return Ok(stream::pending().boxed());
            }
            Ok(stream::iter([AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            }])
            .boxed())
        }
    }

    fn server(
        hang: Option<tokio::sync::mpsc::UnboundedSender<CancellationToken>>,
    ) -> AgentCoreServer<()> {
        AgentCoreServer::builder()
            .agent(Arc::new(TestAgent { hang }))
            .with_default_context()
            .build()
            .unwrap()
    }

    /// An app of a developer: a route of its own, and AG-UI at `/agents/demo`.
    fn app() -> Router {
        Router::new().route("/", get(|| async { "home" })).merge(
            server(None)
                .agui_route("/agents/demo")
                .auth(Arc::new(BearerAuth::new("good").unwrap()))
                .router(),
        )
    }

    fn post_run(path: &str, bearer: Option<&str>, body: &Value) -> axum::http::Request<Body> {
        let mut request =
            axum::http::Request::post(path).header("content-type", "application/json");
        if let Some(bearer) = bearer {
            request = request.header("authorization", format!("Bearer {bearer}"));
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    fn valid_body() -> Value {
        json!({
            "threadId": "t1",
            "runId": "r1",
            "parentRunId": "r0",
            "messages": [{"id": "m1", "role": "user", "content": "hi"}],
        })
    }

    async fn send(app: Router, request: axum::http::Request<Body>) -> (StatusCode, String, String) {
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let content_type = response
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            content_type,
            String::from_utf8(bytes.to_vec()).unwrap(),
        )
    }

    #[tokio::test]
    async fn an_app_serves_ag_ui_on_its_own_path_with_a_bearer_value() {
        let (status, content_type, body) =
            send(app(), post_run("/agents/demo", Some("good"), &valid_body())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(content_type, "text/event-stream");
        let first: Value =
            serde_json::from_str(body.lines().next().unwrap().strip_prefix("data: ").unwrap())
                .unwrap();
        assert_eq!(
            first,
            json!({
                "type": "RUN_STARTED",
                "threadId": "t1",
                "runId": "r1",
                "parentRunId": "r0",
                "protocolVersion": "1.0",
            })
        );
        assert!(body.contains(r#""type":"RUN_FINISHED""#), "{body}");
    }

    #[tokio::test]
    async fn a_request_with_no_or_a_wrong_bearer_value_gets_401() {
        for bearer in [None, Some("bad")] {
            // Also with a broken body: the layer runs before the server reads it.
            let request = post_run("/agents/demo", bearer, &json!("broken"));
            let response = app().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(response.headers()["content-type"], "application/json");
            assert_eq!(
                response.headers().get(WWW_AUTHENTICATE),
                Some(&"Bearer".parse().unwrap())
            );
        }
    }

    #[tokio::test]
    async fn the_health_route_and_the_routes_of_the_app_need_no_credential() {
        for (path, expected) in [("/healthz", r#"{"status":"ok"}"#), ("/", "home")] {
            let request = axum::http::Request::get(path).body(Body::empty()).unwrap();
            let (status, _, body) = send(app(), request).await;
            assert_eq!((status, body.as_str()), (StatusCode::OK, expected));
        }
        let own_health = Router::new()
            .route("/healthz", get(|| async { "mine" }))
            .merge(
                server(None)
                    .agui_route("/ag-ui")
                    .without_health_route()
                    .router(),
            );
        let request = axum::http::Request::get("/healthz")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(own_health, request).await.2, "mine");
    }

    /// Neither a valid nor a malformed AgentCore session header has an effect.
    #[tokio::test]
    async fn the_agentcore_session_header_has_no_effect() {
        for value in [
            "short",
            "a-session-id-that-is-long-enough-to-pass-validation",
        ] {
            let mut request = post_run("/agents/demo", Some("good"), &valid_body());
            request.headers_mut().insert(
                "X-Amzn-Bedrock-AgentCore-Runtime-Session-Id",
                value.parse().unwrap(),
            );
            let (status, _, body) = send(app(), request).await;
            assert_eq!(status, StatusCode::OK);
            assert!(body.contains(r#""threadId":"t1""#), "{body}");
        }
    }

    #[tokio::test]
    async fn a_refused_body_is_an_http_error_with_no_event_stream() {
        let mut no_messages = valid_body();
        no_messages.as_object_mut().unwrap().remove("messages");
        let mut resume = valid_body();
        resume["resume"] = json!([{"interruptId": "i1", "status": "resolved"}]);
        for (body, expected, field) in [
            (no_messages, StatusCode::BAD_REQUEST, "`messages`"),
            (resume, StatusCode::UNPROCESSABLE_ENTITY, "`resume`"),
        ] {
            let (status, content_type, text) =
                send(app(), post_run("/agents/demo", Some("good"), &body)).await;
            assert_eq!(status, expected);
            assert_eq!(content_type, "application/json");
            let error: Value = serde_json::from_str(&text).unwrap();
            assert!(error["error"].as_str().unwrap().contains(field), "{text}");
        }
    }

    #[tokio::test]
    async fn a_closed_connection_cancels_the_run() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let app = server(Some(tx)).agui_route("/ag-ui").router();
        let response = app
            .oneshot(post_run("/ag-ui", None, &valid_body()))
            .await
            .unwrap();
        let mut body = response.into_body().into_data_stream();
        // The first frame proves that the stream is open.
        body.next().await.unwrap().unwrap();
        let cancel = rx.recv().await.unwrap();
        assert!(!cancel.is_cancelled());
        drop(body);
        tokio::time::timeout(Duration::from_secs(5), cancel.cancelled())
            .await
            .expect("the run must be cancelled");
    }
}
