//! Wire-format integration tests for the Responses API backend.
//!
//! These tests stand up a wiremock server, point an `OpenAiModel` at
//! `base_url(server.uri())`, and assert on the SSE bytes the provider sees.
//!
//! The Responses API SSE event JSON must include all required fields
//! (no optional-only shapes). See `ResponseStreamEvent` in async-openai 0.40
//! for the exact schema.

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_openai::{OpenAiModel, OutputLimitField};
use serde_json::json;
use wiremock::matchers::{body_partial_json, body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn user(text: &str) -> Item {
    Item::UserMessage {
        content: vec![ContentPart::Text {
            text: text.to_owned(),
        }],
    }
}

/// Minimal JSON for a `response.output_text.delta` event (all required fields).
///
/// HAND-AUTHORED, not captured. Its shape copies the
/// `response.output_text.delta` line of `fixtures/responses_reasoning_then_text.txt`,
/// which is HAND-AUTHORED (SMA-316). The ids `msg_01` and `output_index` 0 are
/// not from a capture.
fn text_delta_event(seq: u64, delta: &str) -> String {
    format!(
        r#"{{"type":"response.output_text.delta","sequence_number":{seq},"item_id":"msg_01","output_index":0,"content_index":0,"delta":"{delta}"}}"#
    )
}

/// Minimal JSON for a `response.completed` event (all required fields).
///
/// `ResponseCompletedEvent` → `response: Response`.
/// `Response` requires: `created_at`, `id`, `model`, `object`, `output[]`, `status`.
/// `ResponseUsage` requires: `input_tokens`, `input_tokens_details.cached_tokens`,
/// `output_tokens`, `output_tokens_details.reasoning_tokens`, `total_tokens`.
///
/// HAND-AUTHORED, not captured. Its shape copies the `response.completed`
/// line of `fixtures/responses_reasoning_then_text.txt`, which is
/// HAND-AUTHORED (SMA-316). The captured `response.completed` in
/// `fixtures/responses_tool_call.txt` (CAPTURED) has more keys.
fn completed_event(seq: u64, input_tokens: u32, output_tokens: u32) -> String {
    let total = input_tokens + output_tokens;
    format!(
        r#"{{"type":"response.completed","sequence_number":{seq},"response":{{"id":"resp_01","object":"response","created_at":1,"model":"gpt-5","output":[],"status":"completed","usage":{{"input_tokens":{input_tokens},"input_tokens_details":{{"cached_tokens":0}},"output_tokens":{output_tokens},"output_tokens_details":{{"reasoning_tokens":0}},"total_tokens":{total}}}}}}}"#
    )
}

/// SSE wire representation of the given data events; no `[DONE]` sentinel,
/// because the Responses API ends the stream on the terminal event (SMA-585).
///
/// HAND-AUTHORED framing: a `data: ` line and a blank line for each event.
/// It follows the framing of the HAND-AUTHORED `fixtures/responses_*.txt`
/// files. The CAPTURED `fixtures/responses_tool_call.txt` also has `event:`
/// lines; this helper sends none.
fn sse(events: &[String]) -> String {
    let mut out = String::new();
    for event in events {
        out.push_str("data: ");
        out.push_str(event);
        out.push_str("\n\n");
    }
    out
}

/// Serve `body` as the SSE response of a fresh mock server and collect the
/// whole event stream, errors included.
async fn collect_served(body: &str) -> Vec<Result<ModelEvent, paigasus_helikon_core::ModelError>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "text/event-stream"))
        .mount(&server)
        .await;

    let model = OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];

    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    stream.collect::<Vec<_>>().await
}

#[tokio::test]
async fn happy_path_text_completion() {
    let server = MockServer::start().await;

    let body = sse(&[text_delta_event(1, "hi"), completed_event(2, 5, 1)]);

    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "text/event-stream"))
        .mount(&server)
        .await;

    let model = OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];

    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();

    let events: Vec<ModelEvent> = stream
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .map(|r| r.expect("event was Err"))
        .collect();

    // First event must be the text token delta.
    assert!(
        matches!(events[0], ModelEvent::TokenDelta { ref text } if text == "hi"),
        "expected TokenDelta(\"hi\") at events[0], got {:?}",
        events[0]
    );

    // A Usage event must be present.
    assert!(
        events.iter().any(|e| matches!(
            e,
            ModelEvent::Usage {
                input_tokens: 5,
                output_tokens: 1,
                ..
            }
        )),
        "expected a Usage {{ input_tokens: 5, output_tokens: 1 }} event, events = {events:?}"
    );

    // Finish(Stop) must be the last event (status=completed → Stop).
    assert!(
        matches!(
            events.last().unwrap(),
            ModelEvent::Finish {
                reason: FinishReason::Stop
            }
        ),
        "expected Finish(Stop) as last event, got {:?}",
        events.last()
    );
}

#[tokio::test]
async fn previous_response_id_passes_through_to_request_body() {
    let server = MockServer::start().await;

    let body = sse(&[completed_event(1, 1, 1)]);

    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(body_string_contains(r#""previous_response_id":"resp_abc""#))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "text/event-stream"))
        .expect(1)
        .mount(&server)
        .await;

    let model = OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let mut req = ModelRequest::new();
    req.messages = vec![user("continue")];
    req.model_settings.previous_response_id = Some("resp_abc".to_owned());

    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();

    // Drain the stream to ensure the request is sent and wiremock's `.expect(1)`
    // assertion fires on drop.
    let _: Vec<_> = stream.collect().await;
}

/// Compatibility check for OpenAI-compatible servers reached through
/// `base_url` that append a `data: [DONE]` sentinel after the terminal event.
///
/// This is NOT a claim that OpenAI sends `[DONE]` on the Responses API. It
/// does not (SMA-585). The test pins that a trailing sentinel is tolerated and
/// does not change the event stream.
#[tokio::test]
async fn trailing_done_sentinel_is_tolerated() {
    let plain = sse(&[text_delta_event(1, "hi"), completed_event(2, 5, 1)]);
    let with_done = format!("{plain}data: [DONE]\n\n");

    let plain_events = collect_served(&plain).await;
    let with_done_events = collect_served(&with_done).await;

    assert!(
        with_done_events.iter().all(Result::is_ok),
        "{with_done_events:?}"
    );
    assert_eq!(format!("{plain_events:?}"), format!("{with_done_events:?}"));
}

/// The request body carries `stream: true`. The own SSE transport does not set
/// it, so `build_request` must (SMA-893).
#[tokio::test]
async fn request_sets_stream_true() {
    let server = MockServer::start().await;
    let body = sse(&[completed_event(1, 1, 1)]);

    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "text/event-stream"))
        .expect(1)
        .mount(&server)
        .await;

    let model = OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];

    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    let _: Vec<_> = stream.collect().await;
}

/// SMA-968: an assistant text in the history reaches the wire as a string.
///
/// `async-openai` rejects `output_text` parts in a message without `id` and
/// `status`.
/// The request must send the text as a plain string and the stream must work.
#[tokio::test]
async fn assistant_text_in_history_reaches_the_wire() {
    let server = MockServer::start().await;
    let body = sse(&[text_delta_event(1, "ok"), completed_event(2, 5, 1)]);

    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "text/event-stream"))
        .mount(&server)
        .await;

    let model = OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let mut req = ModelRequest::new();
    req.messages = vec![
        user("What is my balance?"),
        Item::AssistantMessage {
            content: vec![ContentPart::Text {
                text: "Your balance is 1234.56 USD.".to_owned(),
            }],
            agent: None,
        },
        user("And in EUR?"),
    ];

    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    let events: Vec<_> = stream.collect().await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let sent: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(sent["input"].as_array().map(Vec::len), Some(3));
    assert_eq!(
        sent["input"][1],
        json!({"type": "message", "role": "assistant", "content": "Your balance is 1234.56 USD."})
    );
}

/// `output_limit_field` is a Chat Completions option. The Responses backend
/// always sends the limit as `max_output_tokens` (SMA-1028).
#[tokio::test]
async fn output_limit_field_does_not_change_the_responses_body() {
    let server = MockServer::start().await;
    let body = sse(&[completed_event(1, 1, 1)]);
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "text/event-stream"))
        .mount(&server)
        .await;

    let model = OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .output_limit_field(OutputLimitField::MaxCompletionTokens)
        .build()
        .unwrap();
    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];
    req.model_settings.max_output_tokens = Some(64);

    let stream = model.invoke(req, CancellationToken::new()).await.unwrap();
    for item in stream.collect::<Vec<_>>().await {
        item.expect("event was Err");
    }

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let sent: serde_json::Value = requests[0].body_json().unwrap();
    assert_eq!(sent["max_output_tokens"], 64, "{sent}");
    assert!(sent.get("max_completion_tokens").is_none(), "{sent}");
    assert!(sent.get("max_tokens").is_none(), "{sent}");
}
