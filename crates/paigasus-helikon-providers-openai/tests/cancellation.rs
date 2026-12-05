//! Cancellation: the stream must terminate without emitting Finish when
//! the CancellationToken fires mid-flight.

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_openai::OpenAiModel;
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn user(text: &str) -> Item {
    Item::UserMessage {
        content: vec![ContentPart::Text {
            text: text.to_owned(),
        }],
    }
}

#[tokio::test]
async fn cancellation_before_first_chunk_yields_no_events() {
    let server = MockServer::start().await;

    // Delay the response so cancellation fires first. The body is only the
    // `[DONE]` line, HAND-AUTHORED; the test never reads it, because the
    // cancellation fires first. It is not a captured stream.
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(5))
                .set_body_raw(b"data: [DONE]\n\n" as &[u8], "text/event-stream"),
        )
        .mount(&server)
        .await;

    let model = OpenAiModel::chat("gpt-4o")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel_clone.cancel();
    });

    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];

    // Start the timer before invoke() so a hang inside invoke() is also detected.
    let start = std::time::Instant::now();
    let stream_result = model.invoke(req, cancel).await;

    // Either: invoke() returns an error (transport-style cancellation), OR the stream
    // ends quickly with no Finish. Both are acceptable per the Model trait's
    // cancellation contract. The point is: we don't hang for 5 seconds.
    match stream_result {
        Ok(mut s) => {
            let mut emitted = Vec::new();
            while let Some(item) = s.next().await {
                if let Ok(ev) = item {
                    emitted.push(ev);
                }
            }
            // No Finish should have been emitted before cancellation.
            assert!(
                !emitted
                    .iter()
                    .any(|e| matches!(e, ModelEvent::Finish { .. })),
                "stream emitted Finish after cancellation: {emitted:#?}"
            );
        }
        Err(_) => { /* acceptable */ }
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(4),
        "cancellation took too long: {elapsed:?}"
    );
}

/// SMA-522: the finish reason is buffered until end-of-stream, so a stream
/// that completes normally must still emit exactly one Finish — the buffer
/// is neither dropped nor double-flushed.
///
/// The complementary case (cancel firing AFTER the finish chunk but BEFORE
/// EOF) has no test of its own. `set_delay` delays the whole response, so a
/// timer-based cancel cannot reach that interleaving. A cancel from the
/// consumer side when it receives `Usage` reaches it deterministically (the
/// SMA-894 tests below use that technique). In that case the
/// `tokio::select!` cancel arm in `backend/chat.rs` returns without calling
/// `translator.finish()`, so no `Finish` follows. That test would pass on the
/// code before SMA-894 too, so it would add no proof of a fix. The SMA-894
/// tests below cover the cases that did fail: a cancel inside one batch.
#[tokio::test]
async fn uncancelled_stream_emits_exactly_one_finish() {
    let server = MockServer::start().await;
    // Provenance: HAND-AUTHORED, not captured (SMA-522, PR #197). The chunk
    // order follows fixtures/chat_text_usage_trailing.txt. The envelope values
    // (`id` "x", `created` 1, model "gpt-4o") are not from a capture.
    let body = concat!(
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
        "\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
        "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
        "\"choices\":[{\"index\":0,\"delta\":{}}],\"usage\":{\"prompt_tokens\":1,",
        "\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
        "data: [DONE]\n\n",
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "text/event-stream"))
        .mount(&server)
        .await;

    let model = OpenAiModel::chat("gpt-4o")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];

    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");

    let mut emitted = Vec::new();
    while let Some(item) = s.next().await {
        emitted.push(item.expect("no error expected"));
    }

    let finishes = emitted
        .iter()
        .filter(|e| matches!(e, ModelEvent::Finish { .. }))
        .count();
    assert_eq!(finishes, 1, "expected exactly one Finish, got {emitted:#?}");
    assert!(
        matches!(emitted.last().unwrap(), ModelEvent::Finish { .. }),
        "Finish must be last, got {emitted:#?}"
    );
}

/// Serve `body` as an SSE stream on `route`, and return the server.
async fn serve(route: &str, body: &'static str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "text/event-stream"))
        .mount(&server)
        .await;
    server
}

fn request() -> ModelRequest {
    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];
    req
}

/// SMA-894: `response.completed` gives `[Usage, Finish]` in one batch. A
/// consumer that cancels when it receives `Usage` must get nothing more.
/// Before the fix, the loop yielded `Finish` on the next poll, because it
/// checked the token only before it read the next SSE event.
///
/// The cancel comes from the consumer side between two polls, so the result
/// does not depend on timing.
#[tokio::test]
async fn responses_cancel_on_usage_yields_no_finish() {
    let server = serve(
        "/responses",
        include_str!("fixtures/responses_tool_call.txt"),
    )
    .await;
    let model = OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let cancel = CancellationToken::new();
    let mut s = model
        .invoke(request(), cancel.clone())
        .await
        .expect("invoke should succeed");

    let mut saw_usage = false;
    while let Some(item) = s.next().await {
        let ev = item.expect("no error expected before the cancel");
        assert!(
            !matches!(ev, ModelEvent::Finish { .. }),
            "Finish arrived before Usage: the fixture must carry usage"
        );
        if matches!(ev, ModelEvent::Usage { .. }) {
            saw_usage = true;
            cancel.cancel();
            break;
        }
    }
    assert!(saw_usage, "control: the fixture must give a Usage item");

    let after = s.next().await;
    assert!(
        after.is_none(),
        "no item may follow a cancel, got {after:?}"
    );
}

/// A Chat stream with one tool call that never gets a non-empty `arguments`
/// fragment, so `ChatTranslator` keeps the name in a buffer until `finish()`.
///
/// Provenance: HAND-AUTHORED, not captured. The tool-call delta with no
/// `arguments` key is a shape the vendored type permits:
/// `FunctionCallStream.arguments` is `Option<String>` (async-openai 0.43,
/// `src/types/chat/chat_.rs`). The translator reads an absent key and
/// `"arguments":""` the same way. The `data:` framing and the chunk order
/// (tool call, finish chunk, usage chunk with `"choices":[]`, `[DONE]`)
/// follow the capture
/// `tests/provider-stream-conformance/fixtures/openai_chat/zero_arg_tool_call.raw`.
/// In that capture api.openai.com sends `"arguments":""` and then a second
/// delta with `"arguments":"{}"`, which releases the name from `consume`.
/// So this path needs a server that sends no non-empty `arguments` fragment
/// and no later delta for the call, for example an OpenAI-compatible server.
/// The envelope values (`id` "x", `created` 1, model "gpt-4o") are not from a
/// capture.
const NAME_ONLY_TOOL_CALL_BODY: &str = concat!(
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
    "\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",",
    "\"type\":\"function\",\"function\":{\"name\":\"get_current_time\"}}]},",
    "\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
    "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
    "\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
    "data: [DONE]\n\n",
);

/// One Chat chunk that carries `content` and `usage` together, then `[DONE]`.
///
/// Provenance: HAND-AUTHORED, not captured. `choices` and `usage` in one
/// chunk is a shape the vendored type `CreateChatCompletionStreamResponse`
/// permits (async-openai 0.43). The `data:` framing and the `[DONE]`
/// terminator follow the capture
/// `tests/provider-stream-conformance/fixtures/openai_chat/zero_arg_tool_call.raw`.
/// In that capture api.openai.com sends `usage` on a separate last chunk with
/// `"choices":[]`, so it does not send this combined shape. An
/// OpenAI-compatible server can. The envelope values are not from a capture.
const CONTENT_AND_USAGE_BODY: &str = concat!(
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
    "\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}],",
    "\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
    "data: [DONE]\n\n",
);

/// SMA-894: a Chat tool call whose name stays in a buffer gives
/// `[ToolCallDelta(name), Finish]` from `finish()`. A consumer that cancels on
/// the flushed name must not get `Finish`. The body is
/// [`NAME_ONLY_TOOL_CALL_BODY`].
#[tokio::test]
async fn chat_cancel_on_flushed_tool_name_yields_no_finish() {
    let server = serve("/chat/completions", NAME_ONLY_TOOL_CALL_BODY).await;
    let model = OpenAiModel::chat("gpt-4o")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let cancel = CancellationToken::new();
    let mut s = model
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

/// SMA-894: one Chat chunk can give several items. [`CONTENT_AND_USAGE_BODY`]
/// gives `[TokenDelta, Usage]` from one `consume` call. A consumer that
/// cancels on the `TokenDelta` must not get the `Usage`.
#[tokio::test]
async fn chat_cancel_inside_one_chunk_yields_nothing_more() {
    let server = serve("/chat/completions", CONTENT_AND_USAGE_BODY).await;
    let model = OpenAiModel::chat("gpt-4o")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let cancel = CancellationToken::new();
    let mut s = model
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

/// Collect every item of `body` served on `route`, with no cancel.
async fn collect_uncancelled(route: &str, body: &'static str) -> Vec<ModelEvent> {
    let server = serve(route, body).await;
    let model = if route == "/responses" {
        OpenAiModel::responses("gpt-5")
    } else {
        OpenAiModel::chat("gpt-4o")
    }
    .api_key("sk-test")
    .base_url(server.uri())
    .build()
    .unwrap();
    let s = model
        .invoke(request(), CancellationToken::new())
        .await
        .expect("invoke should succeed");
    s.map(|item| item.expect("no error expected"))
        .collect()
        .await
}

/// SMA-894 control: with no cancel, each body that the cancel tests use
/// gives the item that the cancel must cut. Without this test, a body that
/// stops giving that item would let its cancel test pass with no fix in
/// place.
#[tokio::test]
async fn uncancelled_bodies_give_the_items_that_the_cancel_tests_cut() {
    let responses = collect_uncancelled(
        "/responses",
        include_str!("fixtures/responses_tool_call.txt"),
    )
    .await;
    assert!(
        matches!(
            responses.as_slice(),
            [.., ModelEvent::Usage { .. }, ModelEvent::Finish { .. }]
        ),
        "the Responses fixture must end with [Usage, Finish], got {responses:#?}"
    );

    let name_only = collect_uncancelled("/chat/completions", NAME_ONLY_TOOL_CALL_BODY).await;
    assert!(
        matches!(
            name_only.as_slice(),
            [
                ModelEvent::Usage { .. },
                ModelEvent::ToolCallDelta { name: Some(_), .. },
                ModelEvent::Finish { .. },
            ]
        ),
        "the name-only body must give [Usage, ToolCallDelta(name), Finish], got {name_only:#?}"
    );

    let content_and_usage = collect_uncancelled("/chat/completions", CONTENT_AND_USAGE_BODY).await;
    assert!(
        matches!(
            content_and_usage.as_slice(),
            [ModelEvent::TokenDelta { .. }, ModelEvent::Usage { .. }]
        ),
        "the content-and-usage body must give [TokenDelta, Usage], got {content_and_usage:#?}"
    );
}
