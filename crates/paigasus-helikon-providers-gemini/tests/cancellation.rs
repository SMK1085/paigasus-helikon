//! Cancellation tests for the Gemini stream (SMA-899).
//!
//! One chunk can give several items. A consumer that cancels on one item must
//! get no item after it, also when the rest of the batch is already built. The
//! tests cancel from the consumer side when a given item arrives. A timer
//! cannot cut a batch, because wiremock serves the whole body at once.
//!
//! The body is `fixtures/parallel_signed.sse`, a CAPTURED fixture (SMA-827).
//! The header of that file records its provenance.

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelError, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_gemini::GeminiModel;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Serve the captured parallel-call body, and return the server.
async fn serve() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_raw(
                    include_str!("fixtures/parallel_signed.sse"),
                    "text/event-stream",
                ),
        )
        .mount(&server)
        .await;
    server
}

async fn open(
    server: &MockServer,
    cancel: CancellationToken,
) -> impl futures_util::Stream<Item = Result<ModelEvent, ModelError>> {
    let model = GeminiModel::developer("gemini-3.8-flash")
        .api_key("k")
        .base_url(server.uri())
        .build()
        .unwrap();
    let mut r = ModelRequest::new();
    r.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text { text: "hi".into() }],
    }];
    model
        .invoke(r, cancel)
        .await
        .expect("invoke should succeed")
}

/// Chunk 0 gives `[ToolCallDelta, ProviderData, Usage]` from one `consume`
/// call. A consumer that cancels on the `ToolCallDelta` must get nothing more.
#[tokio::test]
async fn cancel_inside_one_chunk_yields_nothing_more() {
    let server = serve().await;
    let cancel = CancellationToken::new();
    let mut s = Box::pin(open(&server, cancel.clone()).await);

    let first = s.next().await;
    assert!(
        matches!(
            &first,
            Some(Ok(ModelEvent::ToolCallDelta { name: Some(n), .. })) if n == "search"
        ),
        "control: the first item must be the ToolCallDelta for \"search\", got {first:?}"
    );
    cancel.cancel();

    let after = s.next().await;
    assert!(
        after.is_none(),
        "no item may follow a cancel, got {after:?}"
    );
}

/// Control: with no cancel, the first three items are the batch that the
/// test above cuts.
#[tokio::test]
async fn uncancelled_capture_gives_the_items_that_the_cancel_test_cuts() {
    let server = serve().await;
    let mut s = Box::pin(open(&server, CancellationToken::new()).await);

    let mut first_three = Vec::new();
    for _ in 0..3 {
        first_three.push(s.next().await.expect("item").expect("no error"));
    }
    assert!(
        matches!(
            first_three.as_slice(),
            [
                ModelEvent::ToolCallDelta { .. },
                ModelEvent::ProviderData { .. },
                ModelEvent::Usage { .. }
            ]
        ),
        "unexpected first three items: {first_three:?}"
    );
}
