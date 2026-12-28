//! The health route.
//!
//! `GET /healthz` tells a probe that the process answers. It is outside the
//! [`AuthLayer`](crate::AuthLayer), so its body is a constant: it names no agent
//! and no version.

use axum::{http::header::CONTENT_TYPE, response::IntoResponse, routing::get, Router};

/// The path of the health route.
const HEALTH_PATH: &str = "/healthz";

/// The body of the health route.
const HEALTH_BODY: &str = r#"{"status":"ok"}"#;

async fn healthz() -> impl IntoResponse {
    ([(CONTENT_TYPE, "application/json")], HEALTH_BODY)
}

/// Add the health route to `router`: `GET /healthz` gives `200` and
/// `{"status":"ok"}`.
///
/// A server that [`AgentServer::serve`](crate::AgentServer::serve) starts has this
/// route already. Use this function for a different axum app. Call it after the authentication
/// layer of that app, because [`Router::layer`] does not cover a route that is
/// added later. So a probe needs no credential:
///
/// ```
/// use axum::{routing::get, Router};
/// use paigasus_helikon_runtime_axum::with_health_route;
///
/// let app: Router = Router::new().route("/private", get(|| async { "private" }));
/// // let app = app.layer(<your authentication>);
/// let app = with_health_route(app);
/// ```
///
/// # Panics
///
/// Panics if `router` has a `GET /healthz` route already.
pub fn with_health_route<S>(router: Router<S>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    // Not `Router::merge`: the fallback of the merged router replaces the one of
    // `router`, and an unknown path is then outside the authentication.
    router.route(HEALTH_PATH, get(healthz))
}
