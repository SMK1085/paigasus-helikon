//! `GET /.well-known/paigasus-helikon.json`: the marker document of the AG-UI server.
//!
//! A tool can read it with no run. It is a hint, not proof (see
//! [`paigasus_helikon_core::markers`]). It names no agent and no model.

use axum::{routing::get, Json, Router};
use paigasus_helikon_core::markers;

/// Add the marker route to `router` if `wanted`, unless the markers are off.
pub(crate) fn mount<S: Clone + Send + Sync + 'static>(
    router: Router<S>,
    wanted: bool,
) -> Router<S> {
    if wanted && markers::enabled() {
        router.route(markers::DOCUMENT_PATH, get(document))
    } else {
        router
    }
}

async fn document() -> Json<serde_json::Value> {
    Json(serde_json::json!({"framework": "helikon", "version": markers::VERSION}))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use axum::{body::Body, http::Request, routing::get, Router};
    use futures_util::stream::{self, BoxStream, StreamExt as _};
    use paigasus_helikon_core::{markers, Agent, AgentError, AgentEvent, AgentInput, RunContext};
    use tower::ServiceExt as _;

    use crate::{AgentCoreServer, AgentCoreServerBuilder};

    struct Idle;

    #[async_trait]
    impl Agent<()> for Idle {
        fn name(&self) -> &str {
            "idle"
        }
        fn description(&self) -> &str {
            "does nothing"
        }
        async fn run(
            &self,
            _ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            Ok(stream::empty().boxed())
        }
    }

    fn builder() -> AgentCoreServerBuilder<()> {
        AgentCoreServer::builder()
            .agent(Arc::new(Idle))
            .with_default_context()
    }

    async fn status(router: Router) -> u16 {
        let request = Request::get(markers::DOCUMENT_PATH)
            .body(Body::empty())
            .unwrap();
        router.oneshot(request).await.unwrap().status().as_u16()
    }

    /// `serve_agui` serves the marker. A router that an app merges has it only on request.
    #[tokio::test]
    async fn the_marker_is_on_by_default_only_for_a_server_that_helikon_starts() {
        let server = builder().build().unwrap();
        assert_eq!(status(server.served_agui_router()).await, 200);
        assert_eq!(status(server.agui_router()).await, 404);
        assert_eq!(status(server.agui_route("/x").router()).await, 404);
        assert_eq!(
            status(server.agui_route("/x").marker_route(true).router()).await,
            200
        );

        let server = builder().marker_route(true).build().unwrap();
        assert_eq!(status(server.agui_router()).await, 200);
        assert_eq!(status(server.agui_route("/x").router()).await, 200);

        let server = builder().marker_route(false).build().unwrap();
        assert_eq!(status(server.served_agui_router()).await, 404);
    }

    /// axum panics on two routes with one path. The defaults must not give two.
    #[tokio::test]
    async fn an_app_can_merge_the_default_routers() {
        let server = builder().build().unwrap();
        let _ = server
            .agui_router()
            .merge(server.agui_route("/x").without_health_route().router());
        let _ = server
            .agui_route("/a")
            .router()
            .merge(server.agui_route("/b").without_health_route().router());
        let own = Router::new().route(markers::DOCUMENT_PATH, get(|| async { "own" }));
        assert_eq!(status(own.merge(server.agui_router())).await, 200);
    }
}
