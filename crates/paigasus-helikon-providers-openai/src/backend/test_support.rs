//! Shared helpers for the log tests of the Chat and Responses backends.

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelError, ModelEvent, ModelRequest,
};
use wiremock::matchers::{method, path as path_matcher};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::model::OpenAiModel;
use crate::test_tracing;

/// Serve `body` as SSE at `path`, run `model` against it, and collect every item.
///
/// The log tests use the default current-thread `#[tokio::test]` runtime. The
/// capture buffer in `test_tracing` is thread-local, so a line logged on
/// another runtime thread would not be seen. Every task that logs must run on
/// the test thread.
pub(crate) async fn run_sse(
    model: OpenAiModel,
    server: &MockServer,
    path: &str,
    body: &str,
) -> Vec<Result<ModelEvent, ModelError>> {
    Mock::given(method("POST"))
        .and(path_matcher(path))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/event-stream"),
        )
        .mount(server)
        .await;

    let mut req = ModelRequest::new();
    req.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text {
            text: "hi".to_owned(),
        }],
    }];
    let stream = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("the request starts");
    stream.collect().await
}

/// Prove that the capture sees a log line from a spawned task.
///
/// The capture buffer is thread-local, so a line logged on another runtime
/// thread would not be seen. A sentinel check then passes with no meaning.
/// This canary fails the test first if the capture misses a line from a
/// spawned task. The parse diagnostics log at DEBUG, so the canary also
/// proves that the capture sees a DEBUG line.
pub(crate) async fn assert_canary() {
    tokio::spawn(async {
        tracing::warn!(target: "paigasus::openai::test_canary", "warn canary");
        tracing::debug!(target: "paigasus::openai::test_canary", "debug canary");
    })
    .await
    .expect("canary task");
    let lines = test_tracing::captured_with_debug();
    for level in ["warn canary", "debug canary"] {
        assert!(
            lines
                .iter()
                .any(|(target, fields)| target == "paigasus::openai::test_canary"
                    && fields.contains(level)),
            "the capture did not see the {level} from a spawned task"
        );
    }
}

/// Assert that `sentinel` is in no captured log line (DEBUG and above).
///
/// This checks the logs only. It does not check the error text.
pub(crate) fn assert_no_sentinel_in_logs(sentinel: &str) {
    for (target, fields) in test_tracing::captured_with_debug() {
        assert!(
            !target.contains(sentinel) && !fields.contains(sentinel),
            "sentinel in log line: target={target} fields={fields}"
        );
    }
}

/// Assert that `needle` is in no captured log line whose target starts with
/// `paigasus::`.
pub(crate) fn assert_not_in_paigasus_logs(needle: &str) {
    for (target, fields) in test_tracing::captured_with_debug() {
        if target.starts_with("paigasus::") {
            assert!(
                !fields.contains(needle),
                "`{needle}` in log line: target={target} fields={fields}"
            );
        }
    }
}

/// Assert that `sentinel` is in no captured log line (DEBUG and above) and
/// in no `Err` text.
pub(crate) fn assert_no_sentinel(items: &[Result<ModelEvent, ModelError>], sentinel: &str) {
    for (target, fields) in test_tracing::captured_with_debug() {
        assert!(
            !target.contains(sentinel) && !fields.contains(sentinel),
            "sentinel in log line: target={target} fields={fields}"
        );
    }
    for item in items {
        if let Err(e) = item {
            assert!(
                !e.to_string().contains(sentinel),
                "sentinel in error text: {e}"
            );
        }
    }
}
