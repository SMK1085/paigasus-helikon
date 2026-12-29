//! The one switch removes each framework marker (SMA-1055).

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
async fn the_switch_removes_each_marker() {
    paigasus_helikon::core::markers::disable();
    markers_support::check_all_markers(false).await;
}
