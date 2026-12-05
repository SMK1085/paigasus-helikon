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
/// capture buffer in `test_tracing` is thread-local, so every task that logs
/// must run on the test thread. On the old code async-openai parsed the
/// stream in a spawned task. On a multi-thread runtime that task could log on
/// another thread, and the test would miss the line.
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
/// A sentinel check passes vacuously if the capture misses a line from a
/// spawned task. This canary fails the test first in that case.
pub(crate) async fn assert_canary() {
    tokio::spawn(async {
        tracing::warn!(target: "sma893_canary", "canary");
    })
    .await
    .expect("canary task");
    assert!(
        test_tracing::captured()
            .iter()
            .any(|(target, _)| target == "sma893_canary"),
        "the capture did not see a warn from a spawned task"
    );
}

/// Assert that `sentinel` is in no captured log line and in no `Err` text.
pub(crate) fn assert_no_sentinel(items: &[Result<ModelEvent, ModelError>], sentinel: &str) {
    for (target, fields) in test_tracing::captured() {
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
