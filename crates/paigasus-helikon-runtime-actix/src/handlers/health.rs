//! The health route.
//!
//! `GET /healthz` tells a probe that the process answers. It is outside the
//! [`AuthLayer`](crate::AuthLayer), so its body is a constant: it names no agent
//! and no version.

use actix_web::{
    http::header::ContentType,
    web::{self, ServiceConfig},
    HttpResponse,
};

/// The path of the health route.
const HEALTH_PATH: &str = "/healthz";

/// The body of the health route.
const HEALTH_BODY: &str = r#"{"status":"ok"}"#;

async fn healthz() -> HttpResponse {
    HttpResponse::Ok()
        .content_type(ContentType::json())
        .body(HEALTH_BODY)
}

/// Mount only the health route: `GET /healthz` gives `200` and
/// `{"status":"ok"}`.
///
/// [`AgentServer::configure`](crate::AgentServer::configure) mounts this route
/// already. Use this function for a different actix app. Call it outside the
/// scope that has the authentication, and before a scope that matches each path:
///
/// ```
/// use actix_web::App;
/// use paigasus_helikon_runtime_actix::configure_health;
///
/// let app = App::new().configure(configure_health);
/// # let _ = app;
/// ```
pub fn configure_health(cfg: &mut ServiceConfig) {
    cfg.service(
        web::resource(HEALTH_PATH)
            .route(web::get().to(healthz))
            // axum answers HEAD on each GET route. actix does not.
            .route(web::head().to(healthz)),
    );
}
