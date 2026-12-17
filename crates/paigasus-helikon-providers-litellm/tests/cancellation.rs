//! Cancellation tests for the LiteLLM stream.
//!
//! The first test cancels before the response arrives. A timer cannot cut a
//! batch, because wiremock serves the whole body at once. The SMA-899 tests
//! cancel from the consumer side when a given item arrives. They cut a batch
//! with no timing dependence.

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_litellm::LiteLlmModel;
use std::time::Duration;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn cancel_before_response_yields_an_empty_stream() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_delay(Duration::from_secs(30))
                // HAND-AUTHORED under SMA-451 (PR #199), not captured. The
                // body is only the `[DONE]` line that ends the captured P1
                // trace in the SMA-451 design (Appendix B). The test never
                // reads it, because it cancels during the 30 s delay.
                .set_body_raw("data: [DONE]\n\n", "text/event-stream"),
        )
        .mount(&server)
        .await;

    let model = LiteLlmModel::chat("prod-fast")
        .base_url(server.uri())
        .build()
        .unwrap();

    let mut req = ModelRequest::new();
    req.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text { text: "hi".into() }],
    }];

    let cancel = CancellationToken::new();
    let mut s = model.invoke(req, cancel.clone()).await.unwrap();
    cancel.cancel();

    // Per core's contract, a cancelled stream ends WITHOUT emitting Finish.
    let next = tokio::time::timeout(Duration::from_secs(5), s.next())
        .await
        .expect("cancellation must not hang");
    assert!(next.is_none(), "cancelled stream must end immediately");
}

/// Serve `body` as an SSE stream, and return the server.
async fn serve(body: &'static str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;
    server
}

fn request() -> ModelRequest {
    let mut req = ModelRequest::new();
    req.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text { text: "hi".into() }],
    }];
    req
}

fn model(server: &MockServer) -> LiteLlmModel {
    LiteLlmModel::chat("prod-fast")
        .base_url(server.uri())
        .build()
        .unwrap()
}

/// One chunk that carries `content` and `usage` together, then `[DONE]`.
///
/// Provenance: HAND-AUTHORED, not captured (SMA-899). `choices` and `usage` in
/// one chunk is a shape that the OpenAI Chat stream type permits:
/// `CreateChatCompletionStreamResponse` (async-openai 0.43). LiteLLM passes
/// the chunks of an OpenAI-compatible server through without change (SMA-547).
/// The `data:` framing and the `[DONE]` terminator follow the capture
/// `tests/provider-stream-conformance/fixtures/litellm/zero_arg_tool_call.raw`
/// and the fixture `tests/fixtures/text_then_trailing_usage.txt` of this crate.
/// No LiteLLM capture sends content and usage in one chunk. In that capture
/// the usage chunk carries `"choices":[{"index":0,"delta":{}}]`. The shape
/// here comes from an OpenAI-compatible server. The envelope values (`id`
/// "x", `created` 1, model "prod-fast") are not from a capture.
const CONTENT_AND_USAGE_BODY: &str = concat!(
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"prod-fast\",",
    "\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}],",
    "\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
    "data: [DONE]\n\n",
);

/// A tool call that has a name and no `arguments` key, so the translator keeps
/// the name until `finish()`. Chunks (a), (b) and (c) of both name-only bodies.
///
/// Provenance: HAND-AUTHORED, not captured (SMA-899). A tool-call delta with
/// no `arguments` key is a shape that the OpenAI Chat stream type permits:
/// `FunctionCallStream.arguments` is `Option<String>` (async-openai 0.43).
/// LiteLLM passes the fragments of an OpenAI-compatible server through
/// without change (SMA-547). The `data:` framing and the chunk order (tool
/// call, finish chunk, usage chunk) follow the capture
/// `tests/provider-stream-conformance/fixtures/litellm/zero_arg_tool_call.raw`.
/// In that capture the usage chunk carries `"choices":[{"index":0,"delta":{}}]`,
/// and the bodies copy this. That capture sends `"arguments":""` and then a
/// delta with `"arguments":"{}"`, which releases the name from `consume`. So
/// no LiteLLM capture sends a name-only call with no later delta. The
/// envelope values (`id` "x", `created` 1, model "prod-fast") are not from a
/// capture.
macro_rules! name_only_chunks {
    () => {
        concat!(
            "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"prod-fast\",",
            "\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",",
            "\"type\":\"function\",\"function\":{\"name\":\"get_current_time\"}}]}}]}\n\n",
            "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"prod-fast\",",
            "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"prod-fast\",",
            "\"choices\":[{\"index\":0,\"delta\":{}}],\"usage\":{\"prompt_tokens\":1,",
            "\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
        )
    };
}

/// The name-only chunks, then `[DONE]`. The `[DONE]` arm of the loop flushes
/// the name. Provenance: see `name_only_chunks!`.
const NAME_ONLY_DONE_BODY: &str = concat!(name_only_chunks!(), "data: [DONE]\n\n");

/// The name-only chunks, then the end of the body with no `[DONE]`. The `None`
/// arm of the loop flushes the name. Provenance: see `name_only_chunks!`.
const NAME_ONLY_EOF_BODY: &str = name_only_chunks!();

/// SMA-899: one chunk can give several items. [`CONTENT_AND_USAGE_BODY`] gives
/// `[TokenDelta, Usage]` from one `consume` call. A consumer that cancels on
/// the `TokenDelta` must not get the `Usage`.
#[tokio::test]
async fn cancel_inside_one_chunk_yields_nothing_more() {
    let server = serve(CONTENT_AND_USAGE_BODY).await;
    let cancel = CancellationToken::new();
    let mut s = model(&server)
        .invoke(request(), cancel.clone())
        .await
        .expect("invoke should succeed");

    let first = s.next().await;
    assert!(
        matches!(&first, Some(Ok(ModelEvent::TokenDelta { text })) if text == "hi"),
        "control: the first item must be the TokenDelta, got {first:?}"
    );
    cancel.cancel();

    let after = s.next().await;
    assert!(
        after.is_none(),
        "no item may follow a cancel, got {after:?}"
    );
}

/// Cancel on the flushed tool name of `body`, and check that no `Finish`
/// follows. `finish()` gives `[Usage, ToolCallDelta(name), Finish]`.
async fn cancel_on_flushed_name(body: &'static str) {
    let server = serve(body).await;
    let cancel = CancellationToken::new();
    let mut s = model(&server)
        .invoke(request(), cancel.clone())
        .await
        .expect("invoke should succeed");

    let mut saw_usage = false;
    let mut saw_name = false;
    while let Some(item) = s.next().await {
        match item.expect("no error expected before the cancel") {
            ModelEvent::Usage { .. } => saw_usage = true,
            ModelEvent::ToolCallDelta { name: Some(_), .. } => {
                // The name must come from `finish()`, after `Usage`. If it
                // came earlier, this test would pass for the wrong reason.
                assert!(
                    saw_usage,
                    "the name must be flushed by finish(), after Usage"
                );
                saw_name = true;
                cancel.cancel();
                break;
            }
            ModelEvent::Finish { .. } => panic!("Finish arrived before the flushed name"),
            _ => {}
        }
    }
    assert!(
        saw_name,
        "control: the stream must give the flushed tool name"
    );

    let after = s.next().await;
    assert!(
        after.is_none(),
        "no item may follow a cancel, got {after:?}"
    );
}

/// SMA-899: the `[DONE]` arm flushes the name through `finish()`.
#[tokio::test]
async fn cancel_on_name_flushed_at_done_yields_no_finish() {
    cancel_on_flushed_name(NAME_ONLY_DONE_BODY).await;
}

/// SMA-899: the `None` arm (end of body, no `[DONE]`) flushes the name.
#[tokio::test]
async fn cancel_on_name_flushed_at_end_of_body_yields_no_finish() {
    cancel_on_flushed_name(NAME_ONLY_EOF_BODY).await;
}

/// Collect every item of `body`, with no cancel.
async fn collect_uncancelled(body: &'static str) -> Vec<ModelEvent> {
    let server = serve(body).await;
    let s = model(&server)
        .invoke(request(), CancellationToken::new())
        .await
        .expect("invoke should succeed");
    s.map(|item| item.expect("no error expected"))
        .collect()
        .await
}

/// SMA-899 control: with no cancel, each body that the cancel tests use gives
/// the item that the cancel must cut. Without this test, a body that stops
/// giving that item would let its cancel test pass with no fix in place.
#[tokio::test]
async fn uncancelled_bodies_give_the_items_that_the_cancel_tests_cut() {
    let content_and_usage = collect_uncancelled(CONTENT_AND_USAGE_BODY).await;
    assert!(
        matches!(
            content_and_usage.as_slice(),
            [ModelEvent::TokenDelta { .. }, ModelEvent::Usage { .. }]
        ),
        "the content-and-usage body must give [TokenDelta, Usage], got {content_and_usage:#?}"
    );

    for (name, body) in [("done", NAME_ONLY_DONE_BODY), ("eof", NAME_ONLY_EOF_BODY)] {
        let items = collect_uncancelled(body).await;
        assert!(
            matches!(
                items.as_slice(),
                [
                    ModelEvent::Usage { .. },
                    ModelEvent::ToolCallDelta { name: Some(_), .. },
                    ModelEvent::Finish {
                        reason: FinishReason::ToolCalls,
                        ..
                    },
                ]
            ),
            "the name-only {name} body must give [Usage, ToolCallDelta(name), Finish], got {items:#?}"
        );
    }
}
