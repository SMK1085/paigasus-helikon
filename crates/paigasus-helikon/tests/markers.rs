//! Each framework marker is present by default (SMA-1055).

#![cfg(all(
    feature = "openai",
    feature = "anthropic",
    feature = "gemini",
    feature = "litellm",
    feature = "runtime-axum",
    feature = "runtime-actix",
    feature = "runtime-agentcore",
    feature = "otel"
))]

mod markers_support;

#[actix_web::test]
async fn each_marker_is_present_by_default() {
    markers_support::check_all_markers(true).await;
}
