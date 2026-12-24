//! SSE streaming edge cases for the Chat Completions backend.
//!
//! Wiremock serves the entire fixture as one buffer — these tests prove
//! byte-level correctness of the translator's state machine, not pacing.

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelError, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_openai::OpenAiModel;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PARALLEL_FIXTURE: &str = include_str!("fixtures/chat_parallel_tool_calls.txt");
const FILTER_FIXTURE: &str = include_str!("fixtures/chat_content_filter.txt");
const TRAILING_USAGE_FIXTURE: &str = include_str!("fixtures/chat_text_usage_trailing.txt");
const TRAILING_USAGE_EMPTY_CHOICES_FIXTURE: &str =
    include_str!("fixtures/chat_text_usage_trailing_empty_choices.txt");

fn user(text: &str) -> Item {
    Item::UserMessage {
        content: vec![ContentPart::Text {
            text: text.to_owned(),
        }],
    }
}

async fn run(fixture: &str) -> Vec<ModelEvent> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture.as_bytes(), "text/event-stream"),
        )
        .mount(&server)
        .await;

    let model = OpenAiModel::chat("gpt-4o")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];

    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();

    stream
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .map(|r| r.unwrap())
        .collect()
}

#[tokio::test]
async fn parallel_tool_calls_interleave_by_index() {
    let events = run(PARALLEL_FIXTURE).await;

    let tcs: Vec<&ModelEvent> = events
        .iter()
        .filter(|e| matches!(e, ModelEvent::ToolCallDelta { .. }))
        .collect();
    assert!(
        tcs.len() >= 4,
        "expected at least 4 ToolCallDelta events, got {}",
        tcs.len()
    );

    let mut seen_c1_name = false;
    let mut seen_c2_name = false;
    let mut c1_args = String::new();
    let mut c2_args = String::new();
    for e in &events {
        if let ModelEvent::ToolCallDelta {
            call_id,
            name,
            args_delta,
        } = e
        {
            match call_id.as_str() {
                "c1" => {
                    if name.as_deref() == Some("a") {
                        seen_c1_name = true;
                    }
                    c1_args.push_str(args_delta);
                }
                "c2" => {
                    if name.as_deref() == Some("b") {
                        seen_c2_name = true;
                    }
                    c2_args.push_str(args_delta);
                }
                _ => panic!("unexpected call_id {call_id}"),
            }
        }
    }
    assert!(
        seen_c1_name,
        "name 'a' should be emitted exactly once for c1"
    );
    assert!(
        seen_c2_name,
        "name 'b' should be emitted exactly once for c2"
    );
    assert_eq!(c1_args, "{\"x\":1}");
    assert_eq!(c2_args, "{\"y\":2}");

    assert!(
        matches!(
            events.last().unwrap(),
            ModelEvent::Finish {
                reason: FinishReason::ToolCalls
            }
        ),
        "expected Finish(ToolCalls) as last event, got {:?}",
        events.last()
    );
}

#[tokio::test]
async fn content_filter_finish_reason_maps_correctly() {
    let events = run(FILTER_FIXTURE).await;
    assert!(
        matches!(
            events.last().unwrap(),
            ModelEvent::Finish {
                reason: FinishReason::ContentFilter
            }
        ),
        "expected Finish(ContentFilter) as last event, got {:?}",
        events.last()
    );
}

/// SMA-522: `usage` arrives on a chunk AFTER the one carrying `finish_reason`.
/// `Finish` must still be the terminal event, with `Usage` before it.
#[tokio::test]
async fn trailing_usage_chunk_still_finishes_last() {
    let events = run(TRAILING_USAGE_FIXTURE).await;

    let finish_count = events
        .iter()
        .filter(|e| matches!(e, ModelEvent::Finish { .. }))
        .count();
    assert_eq!(
        finish_count, 1,
        "expected exactly one Finish, got {events:#?}"
    );

    assert!(
        matches!(
            events.last().unwrap(),
            ModelEvent::Finish {
                reason: FinishReason::Stop
            }
        ),
        "Finish(Stop) must be the last event, got {events:#?}"
    );

    let usage_pos = events
        .iter()
        .position(|e| matches!(e, ModelEvent::Usage { .. }))
        .expect("a Usage event must be present");
    let finish_pos = events
        .iter()
        .position(|e| matches!(e, ModelEvent::Finish { .. }))
        .expect("a Finish event must be present");
    assert!(
        usage_pos < finish_pos,
        "Usage must precede Finish; usage at {usage_pos}, finish at {finish_pos}"
    );

    // Assert the real captured counts. Without this a translator emitting a
    // zeroed Usage would satisfy the ordering assertions above.
    assert!(
        events.iter().any(|e| matches!(
            e,
            ModelEvent::Usage {
                input_tokens: 8,
                output_tokens: 6,
                ..
            }
        )),
        "expected Usage {{ input_tokens: 8, output_tokens: 6 }}, got {events:#?}"
    );
}

/// The same envelope with `"choices":[]` on the usage chunk — the shape
/// api.openai.com emits — must translate identically.
#[tokio::test]
async fn trailing_usage_with_empty_choices_finishes_last() {
    let events = run(TRAILING_USAGE_EMPTY_CHOICES_FIXTURE).await;

    assert!(
        matches!(
            events.last().unwrap(),
            ModelEvent::Finish {
                reason: FinishReason::Stop
            }
        ),
        "Finish(Stop) must be the last event, got {events:#?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            ModelEvent::Usage {
                input_tokens: 8,
                output_tokens: 6,
                ..
            }
        )),
        "expected Usage {{ input_tokens: 8, output_tokens: 6 }}, got {events:#?}"
    );
}

/// SMA-522: when the stream errors AFTER the finish chunk, the buffered
/// Finish is discarded. Yielding `Finish` and then `Err` would place an item
/// after the terminal event — the exact thing this fix exists to prevent.
#[tokio::test]
async fn parse_error_after_finish_chunk_yields_err_and_no_finish() {
    let server = MockServer::start().await;
    // Provenance: HAND-AUTHORED, not captured (SMA-522, PR #197). The chunk
    // order follows fixtures/chat_text_usage_trailing.txt. The envelope values
    // are not from a capture. The last chunk lacks `object` on purpose, so the
    // stream fails to parse; no recorded capture sends that.
    let body = concat!(
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
        "\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
        "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        // Trailing usage chunk missing the required `object` field.
        "data: {\"id\":\"x\",\"created\":1,\"model\":\"gpt-4o\",",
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

    let items: Vec<_> = model
        .invoke(req, CancellationToken::new())
        .await
        .unwrap()
        .collect()
        .await;

    assert!(
        items.iter().any(|r| r.is_err()),
        "expected a transport/parse error, got {items:#?}"
    );
    assert!(
        !items
            .iter()
            .filter_map(|r| r.as_ref().ok())
            .any(|e| matches!(e, ModelEvent::Finish { .. })),
        "buffered Finish must be discarded when the stream errors, got {items:#?}"
    );
}

// ---- SMA-902: in-band error objects ---------------------------------------

const INBAND_RATE_LIMIT_FIXTURE: &str =
    include_str!("fixtures/chat_litellm_inband_error_rate_limit.txt");

/// Like `run`, but keep the `Err` items.
async fn run_results(body: &str) -> Vec<Result<ModelEvent, ModelError>> {
    let server = MockServer::start().await;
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
    model
        .invoke(req, CancellationToken::new())
        .await
        .unwrap()
        .collect()
        .await
}

// HAND-AUTHORED chunks, shaped like the CAPTURED fixture lines.
const CONTENT_CHUNK: &str = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n";
const FINISH_CHUNK: &str = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";

fn error_frame(json: &str) -> String {
    format!("{CONTENT_CHUNK}data: {json}\n\ndata: [DONE]\n\n")
}

fn last_text(items: &[Result<ModelEvent, ModelError>]) -> String {
    match items.last() {
        Some(Err(e)) => e.to_string(),
        other => panic!("expected a final Err, got {other:?}"),
    }
}

#[tokio::test]
async fn inband_rate_limit_from_litellm_capture() {
    let items = run_results(INBAND_RATE_LIMIT_FIXTURE).await;
    assert_eq!(items.len(), 3, "{items:?}");
    assert!(matches!(&items[0], Ok(ModelEvent::TokenDelta { text }) if text == "Hel"));
    assert!(matches!(&items[1], Ok(ModelEvent::TokenDelta { text }) if text == "lo"));
    assert!(matches!(
        &items[2],
        Err(ModelError::RateLimited {
            retry_after_ms: None
        })
    ));
}

#[tokio::test]
async fn inband_unknown_error_is_other_without_type_or_code() {
    // HAND-AUTHORED: an error object with an unknown type and code.
    let items = run_results(&error_frame(
        r#"{"error":{"message":"m","type":"sma902_unknown_type","code":"sma902_unknown_code"}}"#,
    ))
    .await;
    assert!(
        matches!(items.last(), Some(Err(ModelError::Other(_)))),
        "{items:?}"
    );
    let text = last_text(&items);
    assert!(text.starts_with("openai stream error:"), "{text}");
    for bad in [
        "malformed openai stream event",
        "sma902_unknown_type",
        "sma902_unknown_code",
    ] {
        assert!(!text.contains(bad), "{text}");
    }
}

#[tokio::test]
async fn inband_server_error_is_unavailable() {
    // HAND-AUTHORED: the OpenAI `server_error` type.
    let items = run_results(&error_frame(
        r#"{"error":{"message":"m","type":"server_error","param":null,"code":null}}"#,
    ))
    .await;
    assert!(
        matches!(items.last(), Some(Err(ModelError::Unavailable))),
        "{items:?}"
    );
}

#[tokio::test]
async fn inband_integer_code_400_is_other_with_status() {
    // HAND-AUTHORED after the vLLM shape (integer `code`), for example
    // {"object":"error","message":...,"type":"BadRequestError","code":400}.
    let items = run_results(&error_frame(
        r#"{"error":{"message":"m","type":"BadRequestError","code":400}}"#,
    ))
    .await;
    assert!(
        matches!(items.last(), Some(Err(ModelError::Other(_)))),
        "{items:?}"
    );
    let text = last_text(&items);
    assert!(text.contains("[400 Bad Request]"), "{text}");
}

#[tokio::test]
async fn inband_integer_code_429_is_rate_limited() {
    // HAND-AUTHORED after the vLLM shape (integer `code`).
    let items = run_results(&error_frame(
        r#"{"error":{"message":"m","type":"x","code":429}}"#,
    ))
    .await;
    assert!(
        matches!(items.last(), Some(Err(ModelError::RateLimited { .. }))),
        "{items:?}"
    );
}

#[tokio::test]
async fn inband_401_is_refused() {
    // HAND-AUTHORED after the key set of `chat_litellm_inband_error_rate_limit.txt`
    // (`code` is a string of digits).
    let items = run_results(&error_frame(
        r#"{"error":{"message":"m","type":"x","code":"401"}}"#,
    ))
    .await;
    match items.last() {
        Some(Err(ModelError::Refused { reason })) => assert_eq!(reason, "m"),
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[tokio::test]
async fn inband_insufficient_quota_is_quota_exceeded() {
    // HAND-AUTHORED after the key set of `chat_litellm_inband_error_rate_limit.txt`,
    // with the OpenAI account-limit code (SMA-914).
    let items = run_results(&error_frame(
        r#"{"error":{"message":"You exceeded your current quota","type":"insufficient_quota","code":"insufficient_quota"}}"#,
    ))
    .await;
    match items.last() {
        Some(Err(ModelError::QuotaExceeded { message })) => {
            assert_eq!(message, "You exceeded your current quota");
        }
        other => panic!("expected QuotaExceeded, got {other:?}"),
    }
}

#[tokio::test]
async fn inband_context_length_exceeded() {
    // HAND-AUTHORED: the OpenAI error code for a too long prompt.
    let items = run_results(&error_frame(
        r#"{"error":{"message":"too long","type":"invalid_request_error","code":"context_length_exceeded"}}"#,
    ))
    .await;
    assert!(
        matches!(items.last(), Some(Err(ModelError::ContextLengthExceeded))),
        "{items:?}"
    );
}

fn content_with_error_key(value: &str) -> String {
    format!(
        "data: {{\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"hi\"}}}}],\"error\":{value}}}\n\n{FINISH_CHUNK}data: [DONE]\n\n"
    )
}

#[tokio::test]
async fn null_error_key_on_healthy_chunk_finishes() {
    // HAND-AUTHORED after the `ApiError` type of async-openai 0.43: `"error":null`
    // is not an error.
    let items = run_results(&content_with_error_key("null")).await;
    assert!(items.iter().all(|i| i.is_ok()), "{items:?}");
    assert!(
        matches!(items.last(), Some(Ok(ModelEvent::Finish { .. }))),
        "{items:?}"
    );
}

#[tokio::test]
async fn non_object_error_key_on_healthy_chunk_finishes() {
    // HAND-AUTHORED after the `ApiError` type of async-openai 0.43: only an error
    // object counts as an error.
    for value in ["\"x\"", "false", "1", "[]"] {
        let items = run_results(&content_with_error_key(value)).await;
        assert!(items.iter().all(|i| i.is_ok()), "{value}: {items:?}");
        assert!(
            matches!(items.last(), Some(Ok(ModelEvent::Finish { .. }))),
            "{value}: {items:?}"
        );
    }
}

#[tokio::test]
async fn error_object_wins_over_choices() {
    // HAND-AUTHORED after the key set of `chat_litellm_inband_error_rate_limit.txt`:
    // a chunk with content AND an error object.
    let body = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}],\"error\":{\"message\":\"m\",\"code\":\"500\"}}\n\ndata: [DONE]\n\n";
    let items = run_results(body).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(
        matches!(&items[0], Err(ModelError::Unavailable)),
        "{items:?}"
    );
}

#[tokio::test]
async fn inband_error_after_finish_chunk_has_no_finish() {
    // HAND-AUTHORED after the key set of `chat_litellm_inband_error_rate_limit.txt`:
    // an error frame after the finish chunk.
    let body = format!(
        "{CONTENT_CHUNK}{FINISH_CHUNK}data: {{\"error\":{{\"message\":\"m\",\"code\":\"500\"}}}}\n\ndata: [DONE]\n\n"
    );
    let items = run_results(&body).await;
    assert!(
        matches!(items.last(), Some(Err(ModelError::Unavailable))),
        "{items:?}"
    );
    assert!(
        !items
            .iter()
            .any(|i| matches!(i, Ok(ModelEvent::Finish { .. }))),
        "{items:?}"
    );
}

/// The terminal error frame of the Paigasus gateway after some content.
///
/// Provenance: HAND-AUTHORED. It copies `TERMINAL_SSE_ERROR` of the gateway.
#[tokio::test]
async fn the_gateway_upstream_error_frame_is_unavailable() {
    let body = concat!(
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":0,"model":"gpt-4o","choices":[{"index":0,"delta":{"content":"hel"},"finish_reason":null}]}"#,
        "\n\n",
        r#"data: {"error":{"message":"upstream stream error","type":"api_error","param":null,"code":"upstream-error"}}"#,
        "\n\n",
    );
    let server = MockServer::start().await;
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
    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    let items: Vec<_> = stream.collect().await;

    assert!(
        matches!(items.first(), Some(Ok(ModelEvent::TokenDelta { .. }))),
        "{items:?}"
    );
    assert!(
        matches!(items.last(), Some(Err(ModelError::Unavailable))),
        "{items:?}"
    );
}
