//! Live smoke tests against a real LiteLLM proxy. Ignored by default; run
//! with `-- --ignored`, matching the sibling live suites (e.g.
//! `paigasus-helikon-providers-gemini/tests/live.rs`).
//!
//! Env-gated: set `LITELLM_API_BASE` to run, and `LITELLM_API_KEY` when the
//! proxy enforces a key. Loud-skips otherwise so `cargo test -- --ignored`
//! stays green without a proxy. Set `HELIKON_REQUIRE_LITELLM=1` to turn that
//! skip into a hard failure — the `litellm-it` job in
//! `.github/workflows/integration.yml` sets it, since a skipped test *passes*
//! and `cargo test` captures a passing test's output, so without the flag a
//! job that never reached a proxy is indistinguishable from a green one
//! (mirrors `HELIKON_REQUIRE_TEMPORAL` in
//! `paigasus-helikon-runtime-temporal/tests/temporal_live.rs`).
//!
//! No provider key is needed — LiteLLM `mock_response` deployments serve real
//! streaming SSE with a fake upstream key. The suite is written for the proxy
//! config in `tests/fixtures/litellm-it-config.yaml`, which sets a
//! `master_key`: `LITELLM_API_KEY` must equal it. Only
//! `live_streaming_turn_ends_with_finish_after_usage` honours
//! `LITELLM_TEST_MODEL`; the other tests need the fixture's deployments.

mod common;

use std::time::Duration;

use futures_util::StreamExt;
use paigasus_helikon_core::{CancellationToken, Model, ModelError, ModelEvent};
use paigasus_helikon_providers_litellm::{LiteLlmModel, LiteLlmModelBuilder};

/// Returns the configured proxy base URL, or prints a loud skip message and
/// returns `None`.
///
/// Set `HELIKON_REQUIRE_LITELLM=1` to turn that skip into a hard failure. See
/// the module doc for why this is load-bearing, not belt-and-braces — mirrors
/// `gate()` in `paigasus-helikon-runtime-temporal/tests/temporal_live.rs`.
fn gate() -> Option<String> {
    match std::env::var("LITELLM_API_BASE") {
        Ok(v) if !v.trim().is_empty() => Some(v),
        _ => {
            if std::env::var("HELIKON_REQUIRE_LITELLM").as_deref() == Ok("1") {
                panic!(
                    "HELIKON_REQUIRE_LITELLM=1 but LITELLM_API_BASE is unset or empty — \
                     the live LiteLLM suite would have skipped silently"
                );
            }
            eprintln!(
                "SKIP: LITELLM_API_BASE not set — skipping live LiteLLM test. \
                 See tests/fixtures/litellm-it-config.yaml and the \"Live suite\" section of the \
                 crate README."
            );
            None
        }
    }
}

fn model_id() -> String {
    std::env::var("LITELLM_TEST_MODEL").unwrap_or_else(|_| "mock-fast".to_owned())
}

/// A builder for one deployment of the proxy at `base`. The key comes from the
/// environment unless a test sets `.api_key(...)`.
fn builder(base: &str, deployment: &str) -> LiteLlmModelBuilder {
    LiteLlmModel::chat(deployment).base_url(base)
}

/// The slowest mock, the rate limit, answers in about 5 s.
const TURN_TIMEOUT: Duration = Duration::from_secs(30);

/// Sends one user message and collects the events. Returns the first error,
/// whether it comes from `invoke()` or from a stream item.
///
/// Panics after [`TURN_TIMEOUT`]: the provider's client has no overall request
/// timeout, so a proxy that accepts the connection and never answers would
/// otherwise hang the test.
async fn run_turn(model: &LiteLlmModel) -> Result<Vec<ModelEvent>, ModelError> {
    let turn = async {
        let mut s = model
            .invoke(common::request(), CancellationToken::new())
            .await?;
        let mut evs = Vec::new();
        while let Some(ev) = s.next().await {
            evs.push(ev?);
        }
        Ok(evs)
    };
    tokio::time::timeout(TURN_TIMEOUT, turn)
        .await
        .expect("the proxy did not finish the turn within TURN_TIMEOUT")
}

/// Concatenates the text of every `TokenDelta`.
fn joined_text(events: &[ModelEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            ModelEvent::TokenDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
#[ignore]
async fn live_streaming_turn_ends_with_finish_after_usage() {
    let Some(base) = gate() else { return };

    // No `.api_key(...)` call here is intentional, not an oversight: when
    // `.api_key()`/`.bearer()` is never called, `LiteLlmModelBuilder::build`
    // (src/builder.rs) falls back to `LITELLM_API_KEY`, then
    // `LITELLM_PROXY_API_KEY`, from the ambient environment on its own —
    // independently of whether `base_url` came from an explicit call (as
    // here) or from its own env fallback. So an authenticated proxy is
    // still exercised correctly as long as `LITELLM_API_KEY` is set
    // alongside `LITELLM_API_BASE`; see the module doc above.
    let model = builder(&base, &model_id())
        .build()
        .expect("build against live proxy");

    let evs = run_turn(&model).await.expect("live turn must not error");

    assert!(
        matches!(evs.last(), Some(ModelEvent::Finish { .. })),
        "Finish must be the terminal event against a real proxy, got {evs:?}"
    );
    assert!(
        evs.iter().any(|e| matches!(e, ModelEvent::Usage { .. })),
        "include_usage should produce a Usage event, got {evs:?}"
    );
}

#[tokio::test]
#[ignore]
async fn live_context_window_error_is_classified() {
    let Some(base) = gate() else { return };

    let model = builder(&base, "mock-ctxwindow")
        .build()
        .expect("build against live proxy");

    let err = run_turn(&model).await.expect_err("the turn must fail");

    assert!(
        matches!(err, ModelError::ContextLengthExceeded),
        "expected ContextLengthExceeded, got {err:?}"
    );
}

#[tokio::test]
#[ignore]
async fn live_rate_limit_error_is_classified() {
    let Some(base) = gate() else { return };

    let model = builder(&base, "mock-ratelimit")
        .build()
        .expect("build against live proxy");

    let err = run_turn(&model).await.expect_err("the turn must fail");

    assert!(
        matches!(err, ModelError::RateLimited { .. }),
        "expected RateLimited, got {err:?}"
    );
}

#[tokio::test]
#[ignore]
async fn live_server_error_is_classified() {
    let Some(base) = gate() else { return };

    let model = builder(&base, "mock-broken")
        .build()
        .expect("build against live proxy");

    let err = run_turn(&model).await.expect_err("the turn must fail");

    assert!(
        matches!(err, ModelError::Unavailable),
        "expected Unavailable, got {err:?}"
    );
}

#[tokio::test]
#[ignore]
async fn live_wrong_key_is_refused() {
    let Some(base) = gate() else { return };

    let model = builder(&base, "mock-fast")
        .api_key("sk-wrong-key")
        .build()
        .expect("build against live proxy");

    let err = run_turn(&model).await.expect_err("the turn must fail");

    assert!(
        matches!(err, ModelError::Refused { .. }),
        "expected Refused, got {err:?}"
    );
}

#[tokio::test]
#[ignore]
async fn live_fallback_reaches_the_backup_deployment() {
    let Some(base) = gate() else { return };

    let model = builder(&base, "mock-broken")
        .fallbacks(["mock-backup"])
        .build()
        .expect("build against live proxy");

    let evs = run_turn(&model)
        .await
        .expect("the fallback must answer the turn");

    let text = joined_text(&evs);
    assert_eq!(text, "BACKUP-DEPLOYMENT", "wrong deployment answered");
    assert!(
        matches!(evs.last(), Some(ModelEvent::Finish { .. })),
        "Finish must be the terminal event, got {evs:?}"
    );
}

#[tokio::test]
#[ignore]
async fn live_tags_select_the_tagged_deployment() {
    let Some(base) = gate() else { return };

    // Five turns each way: with two deployments in the group, one correct
    // answer is a coin toss if the proxy does not filter on tags.
    for (tag, expected) in [
        ("free", "FREE-TIER-DEPLOYMENT"),
        ("paid", "PAID-TIER-DEPLOYMENT"),
    ] {
        let model = builder(&base, "mock-tagged")
            .tags([tag])
            .build()
            .expect("build against live proxy");

        for turn in 1..=5 {
            let evs = run_turn(&model).await.expect("tagged turn must not error");
            let text = joined_text(&evs);
            assert_eq!(text, expected, "tag {tag:?}, turn {turn}");
        }
    }
}

/// Bypasses the provider: it does not expose response headers, and the type of
/// `error.code` is a fact about the wire that the classification relies on.
#[tokio::test]
#[ignore]
async fn live_error_envelope_and_call_id_header() {
    let Some(base) = gate() else { return };

    let mut req = reqwest::Client::new()
        .post(format!("{}/chat/completions", base.trim_end_matches('/')))
        .timeout(TURN_TIMEOUT)
        .json(&serde_json::json!({
            "model": "mock-ctxwindow",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}],
        }));
    if let Ok(key) = std::env::var("LITELLM_API_KEY") {
        req = req.bearer_auth(key);
    }

    let resp = req.send().await.expect("request to live proxy");
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.text().await.expect("read error body");

    assert_eq!(status.as_u16(), 400, "body: {body}");
    let content_type = headers.get("content-type").and_then(|v| v.to_str().ok());
    assert!(
        content_type.is_some_and(|v| v.starts_with("application/json")),
        "content-type was {content_type:?}, body: {body}"
    );
    let json: serde_json::Value = serde_json::from_str(&body).expect("error body is JSON");
    assert_eq!(
        json["error"]["code"],
        serde_json::json!("400"),
        "error.code must be a JSON string, body: {body}"
    );
    let call_id = headers.get("x-litellm-call-id");
    assert!(
        call_id.is_some_and(|v| !v.is_empty()),
        "x-litellm-call-id was {call_id:?}"
    );
}
