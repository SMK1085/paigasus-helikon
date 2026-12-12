//! Cancellation: the stream must terminate without emitting Finish when the
//! CancellationToken fires mid-flight.

mod common;

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_anthropic::AnthropicModel;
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

/// SMA-531: cancellation must end the stream without a terminal `Finish`, as
/// `paigasus_helikon_core::Model::invoke` mandates.
///
/// The complementary case (cancel firing AFTER `message_delta` buffered a stop
/// reason but BEFORE EOF) is deliberately not tested here: wiremock's
/// `set_delay` delays the whole response, so that interleaving is unreachable
/// and any test of it would assert whatever the scheduler happened to do. It is
/// guaranteed structurally instead — the `tokio::select!` cancel arm in
/// `model.rs` `return`s without calling `translator.finish()`.
#[tokio::test]
async fn cancellation_before_first_chunk_emits_no_finish() {
    let server = MockServer::start().await;

    // Delay the response so cancellation fires first.
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(5))
                .insert_header("content-type", "text/event-stream")
                .set_body_raw(include_str!("fixtures/text_only.txt"), "text/event-stream"),
        )
        .mount(&server)
        .await;

    common::install_crypto_provider();
    let model = AnthropicModel::messages("claude-sonnet-4-6")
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

    // Start the timer before invoke() so a hang inside invoke() is also caught.
    let start = std::time::Instant::now();
    let stream_result = model.invoke(req, cancel).await;

    // Either invoke() returns an error, or the stream ends quickly with no
    // Finish. Both satisfy the Model trait's cancellation contract.
    match stream_result {
        Ok(mut s) => {
            let mut emitted = Vec::new();
            while let Some(item) = s.next().await {
                if let Ok(ev) = item {
                    emitted.push(ev);
                }
            }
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

/// The control for the test above. Without it, that assertion would pass
/// against a build that emits no events at all — the exact vacuity this
/// ticket's acceptance criteria call out.
#[tokio::test]
async fn uncancelled_stream_emits_exactly_one_finish() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_raw(include_str!("fixtures/text_only.txt"), "text/event-stream"),
        )
        .mount(&server)
        .await;

    common::install_crypto_provider();
    let model = AnthropicModel::messages("claude-sonnet-4-6")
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

/// SMA-863: the clean-EOF drain yields several events (a safety-net
/// `ToolCallDelta`, then `Finish`). A consumer that cancels after the first
/// one must not receive the `Finish`.
///
/// The body is an inline, hand-authored stream: a tool block that is never
/// stopped and gets no input delta, a `message_delta` with `tool_use`, then
/// EOF with no `message_stop`. `finish()` then returns both events at once.
#[tokio::test]
async fn cancel_between_buffered_events_yields_no_finish() {
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4-6\",\"stop_reason\":null,\"usage\":{\"input_tokens\":12,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_01\",\"name\":\"lookup\",\"input\":{}}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":5}}\n\n",
    );
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_raw(body, "text/event-stream"),
        )
        .mount(&server)
        .await;

    common::install_crypto_provider();
    let model = AnthropicModel::messages("claude-sonnet-4-6")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let cancel = CancellationToken::new();
    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];
    let mut s = model.invoke(req, cancel.clone()).await.expect("invoke");

    let mut emitted = Vec::new();
    let mut cancelled = false;
    while let Some(item) = s.next().await {
        let ev = item.expect("no error expected");
        if !cancelled && matches!(ev, ModelEvent::ToolCallDelta { .. }) {
            // The next event of this drain is `Finish`. Cancel before it.
            cancel.cancel();
            cancelled = true;
        }
        emitted.push(ev);
    }

    assert!(
        cancelled,
        "control: the safety-net ToolCallDelta must arrive, got {emitted:#?}"
    );
    assert!(
        !emitted
            .iter()
            .any(|e| matches!(e, ModelEvent::Finish { .. })),
        "Finish after cancellation: {emitted:#?}"
    );
}

/// SMA-848: the first send is rejected at once and the native send is slow.
/// The rejection body below has a CAPTURED `message`, recorded by the SMA-848
/// probe (`docs/superpowers/probes/2026-12-10-sma-848-anthropic-native-output-probe.py`,
/// request id `req_011ChtJCwBsZF8pVoyUaMeNc`, spec section 2.2). The JSON
/// envelope is the documented Anthropic error shape and is HAND-AUTHORED.
/// Cancellation during the native send must end the stream with no item. The
/// test cancels only after the native send has reached the server.
#[tokio::test]
async fn cancel_after_rejection_before_native_send_emits_nothing() {
    let server = std::sync::Arc::new(MockServer::start().await);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(400).set_body_raw(
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"tool_choice: type \"tool\" and \"any\" are not supported for this model."}}"#,
            "application/json",
        ))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(5))
                .insert_header("content-type", "text/event-stream")
                .set_body_raw(include_str!("fixtures/text_only.txt"), "text/event-stream"),
        )
        .mount(&server)
        .await;

    common::install_crypto_provider();
    let model = AnthropicModel::messages("claude-sonnet-4-6")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap();

    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    let server_clone = std::sync::Arc::clone(&server);
    tokio::spawn(async move {
        // Cancel only after both POSTs arrived (the rejection, then the native
        // send). The wait is bounded: on timeout, cancel anyway so the control
        // assertion reports the failure and the test never hangs.
        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let seen = server_clone
                    .received_requests()
                    .await
                    .map_or(0, |r| r.len());
                if seen >= 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        cancel_clone.cancel();
    });

    let mut req = ModelRequest::new();
    req.messages = vec![user("hi")];
    req.model_settings.response_format = Some(paigasus_helikon_core::ResponseFormat::JsonSchema {
        name: "Person".to_owned(),
        schema: serde_json::json!({"type": "object", "properties": {}}),
        strict: true,
    });

    let start = std::time::Instant::now();
    let mut s = model.invoke(req, cancel).await.expect("invoke");
    let mut emitted = Vec::new();
    while let Some(item) = s.next().await {
        emitted.push(item);
    }
    assert!(emitted.is_empty(), "expected no item, got {emitted:#?}");
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "cancellation took too long"
    );
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        2,
        "control: the rejection must have happened and the native send must have started"
    );
}
