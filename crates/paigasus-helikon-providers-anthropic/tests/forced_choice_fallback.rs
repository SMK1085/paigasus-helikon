//! End-to-end tests of the forced-tool-choice fallback (SMA-848).

mod common;

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelError, ModelEvent,
    ModelRequest, ResponseFormat, ToolDef,
};
use paigasus_helikon_providers_anthropic::AnthropicModel;
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// CAPTURED message, HAND-AUTHORED envelope. The `message` text was recorded
/// by the SMA-848 probe (`docs/superpowers/probes/2026-12-10-sma-848-anthropic-native-output-probe.py`,
/// request id `req_011ChtJCwBsZF8pVoyUaMeNc`, spec section 2.2). The JSON
/// envelope `{"type":"error","error":{...}}` is the documented Anthropic error
/// shape. It is written by hand and is not a raw capture.
const REJECTION_BODY: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"tool_choice: type \"tool\" and \"any\" are not supported for this model."}}"#;

/// HAND-AUTHORED, not captured. Derived from `fixtures/text_only.txt`
/// (HAND-AUTHORED under SMA-317): the same events, with one `text_delta`
/// whose text is `{"name":"Ada"}` and with `stop_reason` `end_turn`.
const NATIVE_TEXT_SSE: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4-6\",\"stop_reason\":null,\"usage\":{\"input_tokens\":12,\"output_tokens\":0}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"{\\\"name\\\":\\\"Ada\\\"}\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":5}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

/// HAND-AUTHORED, not captured. Derived from the tool block in
/// `fixtures/parallel_tool_use.txt` (HAND-AUTHORED under SMA-317): one tool
/// block for the user tool `search`, one whole `input_json_delta`, and
/// `stop_reason` `tool_use`.
const USER_TOOL_SSE: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4-6\",\"stop_reason\":null,\"usage\":{\"input_tokens\":12,\"output_tokens\":0}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_01\",\"name\":\"search\",\"input\":{}}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"q\\\":\\\"ada\\\"}\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":8}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

/// HAND-AUTHORED, not captured. Derived from `USER_TOOL_SSE` above: the same
/// events, with the synthesized output tool in place of `search`, so the
/// forced path answers with one `input_json_delta` of `{"totals":{}}`.
const FORCED_TOOL_SSE: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4-6\",\"stop_reason\":null,\"usage\":{\"input_tokens\":12,\"output_tokens\":0}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_01\",\"name\":\"__paigasus_structured_output__\",\"input\":{}}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"totals\\\":{}}\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":8}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

/// The model id that rule B tests use: a model with no static rule.
const RULE_B_MODEL_ID: &str = "claude-sonnet-4-6";

/// The fixed start of the early schema error.
const PREFIX: &str = "the output schema has no form that native structured output accepts:";

#[derive(schemars::JsonSchema)]
#[allow(dead_code)] // Only the schema reads this type.
struct Totals {
    totals: std::collections::HashMap<String, u32>,
}

/// A response format whose schema has a map, which native output cannot express.
fn map_format() -> ResponseFormat {
    ResponseFormat::JsonSchema {
        name: "totals".into(),
        schema: serde_json::to_value(schemars::schema_for!(Totals)).unwrap(),
        strict: true,
    }
}

fn user(s: &str) -> Item {
    Item::UserMessage {
        content: vec![ContentPart::Text { text: s.to_owned() }],
    }
}

fn request(tools: Vec<ToolDef>) -> ModelRequest {
    let mut r = ModelRequest::new();
    r.messages = vec![user("Give me a Person.")];
    r.tools = tools;
    r.model_settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "Person".to_owned(),
        schema: serde_json::json!({"type": "object", "properties": {"name": {"type": "string"}}}),
        strict: true,
    });
    r
}

fn model(server: &MockServer, id: &str) -> AnthropicModel {
    common::install_crypto_provider();
    AnthropicModel::messages(id)
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap()
}

async fn mount_rejection_once(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(400).set_body_raw(REJECTION_BODY, "application/json"))
        .up_to_n_times(1)
        .mount(server)
        .await;
}

async fn mount_sse(server: &MockServer, body: &'static str) {
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_raw(body, "text/event-stream"),
        )
        .mount(server)
        .await;
}

async fn collect(m: &AnthropicModel, req: ModelRequest) -> Vec<Result<ModelEvent, ModelError>> {
    let mut s = m.invoke(req, CancellationToken::new()).await.unwrap();
    let mut out = Vec::new();
    while let Some(ev) = s.next().await {
        out.push(ev);
    }
    out
}

fn text_of(events: &[Result<ModelEvent, ModelError>]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            Ok(ModelEvent::TokenDelta { text }) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

async fn bodies(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

fn is_forced(body: &Value) -> bool {
    matches!(
        body.get("tool_choice")
            .and_then(|t| t.get("type"))
            .and_then(|t| t.as_str()),
        Some("any" | "tool")
    )
}

#[tokio::test]
async fn rule_b_falls_back_to_native_once() {
    let server = MockServer::start().await;
    mount_rejection_once(&server).await;
    mount_sse(&server, NATIVE_TEXT_SSE).await;
    let m = model(&server, "claude-sonnet-4-6");

    let events = collect(&m, request(vec![])).await;
    assert!(events.iter().all(|e| e.is_ok()), "{events:#?}");
    assert_eq!(text_of(&events), "{\"name\":\"Ada\"}");
    assert!(matches!(
        events.last().unwrap(),
        Ok(ModelEvent::Finish {
            reason: FinishReason::Stop
        })
    ));

    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 2);
    let b = bodies(&server).await;
    assert!(is_forced(&b[0]), "first body must carry a forced choice");
    assert!(b[1].pointer("/output_config/format").is_some());
    assert!(!is_forced(&b[1]));
    for h in ["x-api-key", "anthropic-version"] {
        assert_eq!(
            received[0].headers.get(h),
            received[1].headers.get(h),
            "header {h} must match"
        );
        assert!(received[0].headers.get(h).is_some());
    }
}

#[tokio::test]
async fn rule_b_second_invoke_goes_native_at_once() {
    let server = MockServer::start().await;
    mount_rejection_once(&server).await;
    mount_sse(&server, NATIVE_TEXT_SSE).await;
    let m = model(&server, "claude-sonnet-4-6");

    let first = collect(&m, request(vec![])).await;
    assert!(first.iter().all(|e| e.is_ok()));
    let second = collect(&m, request(vec![])).await;
    assert!(second.iter().all(|e| e.is_ok()), "{second:#?}");
    assert_eq!(text_of(&second), "{\"name\":\"Ada\"}");

    let b = bodies(&server).await;
    assert_eq!(
        b.len(),
        3,
        "the second invoke must send exactly one request"
    );
    assert!(b[2].pointer("/output_config/format").is_some());
    assert!(!is_forced(&b[2]));
}

#[tokio::test]
async fn native_answer_with_user_tool_gives_tool_call() {
    let server = MockServer::start().await;
    mount_rejection_once(&server).await;
    mount_sse(&server, USER_TOOL_SSE).await;
    let m = model(&server, "claude-sonnet-4-6");

    let tools = vec![ToolDef::new("search", "", serde_json::json!({}))];
    let events = collect(&m, request(tools)).await;
    assert!(events.iter().all(|e| e.is_ok()), "{events:#?}");
    assert!(
        events.iter().any(|e| matches!(
            e,
            Ok(ModelEvent::ToolCallDelta { name: Some(n), .. }) if n == "search"
        )),
        "{events:#?}"
    );
    assert!(matches!(
        events.last().unwrap(),
        Ok(ModelEvent::Finish {
            reason: FinishReason::ToolCalls
        })
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn other_400_does_not_fall_back() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(400).set_body_raw(
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: too large"}}"#,
            "application/json",
        ))
        .mount(&server)
        .await;
    let m = model(&server, "claude-sonnet-4-6");

    let events = collect(&m, request(vec![])).await;
    assert_eq!(events.len(), 1, "{events:#?}");
    assert!(matches!(
        events[0],
        Err(ModelError::Rejected { status: 400, .. })
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn manual_thinking_on_haiku_4_5_goes_native_at_once() {
    use paigasus_helikon_providers_anthropic::ExtendedThinking;
    let server = MockServer::start().await;
    mount_sse(&server, NATIVE_TEXT_SSE).await;
    common::install_crypto_provider();
    let m = AnthropicModel::messages("claude-haiku-4-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .extended_thinking(ExtendedThinking::Enabled {
            budget_tokens: 1024,
        })
        .build()
        .unwrap();
    let _ = collect(&m, request(vec![])).await;
    let sent = bodies(&server).await;
    assert_eq!(sent.len(), 1, "exactly one request");
    assert!(sent[0]["output_config"]["format"].is_object());
    assert!(!is_forced(&sent[0]));
}

#[tokio::test]
async fn sonnet_5_5_never_sends_forced_choice() {
    let server = MockServer::start().await;
    mount_sse(&server, NATIVE_TEXT_SSE).await;
    let m = model(&server, "claude-sonnet-5-5");

    let events = collect(&m, request(vec![])).await;
    assert!(events.iter().all(|e| e.is_ok()), "{events:#?}");
    let b = bodies(&server).await;
    assert_eq!(b.len(), 1);
    assert!(b[0].pointer("/output_config/format").is_some());
    assert!(!is_forced(&b[0]));
}

#[tokio::test]
async fn native_handle_with_map_schema_fails_before_any_request() {
    let server = MockServer::start().await;
    let m = model(&server, "claude-sonnet-5-5");
    let mut req = request(vec![]);
    req.model_settings.response_format = Some(map_format());
    let err = m
        .invoke(req, CancellationToken::new())
        .await
        .err()
        .expect("invoke must fail");
    let text = err.to_string();
    assert!(text.starts_with(PREFIX), "{text}");
    assert!(
        text.contains("`additionalProperties` at /properties/totals"),
        "{text}"
    );
    assert!(matches!(err, ModelError::Other(_)), "{err:?}");
    assert_eq!(bodies(&server).await.len(), 0);
}

#[tokio::test]
async fn rule_b_handle_with_map_schema_yields_the_schema_error_after_one_request() {
    let server = MockServer::start().await;
    mount_rejection_once(&server).await;
    let m = model(&server, RULE_B_MODEL_ID);
    let mut req = request(vec![]);
    req.model_settings.response_format = Some(map_format());
    let events = collect(&m, req).await;
    let errs: Vec<String> = events
        .iter()
        .filter_map(|e| e.as_ref().err().map(|e| e.to_string()))
        .collect();
    assert_eq!(errs.len(), 1, "{events:#?}");
    assert!(errs[0].starts_with(PREFIX), "{}", errs[0]);
    let sent = bodies(&server).await;
    assert_eq!(sent.len(), 1);
    assert!(is_forced(&sent[0]));
    // The handle learned rule B: the next invoke fails before any request.
    let mut again = request(vec![]);
    again.model_settings.response_format = Some(map_format());
    let err = m
        .invoke(again, CancellationToken::new())
        .await
        .err()
        .expect("the second invoke must fail early");
    assert!(err.to_string().starts_with(PREFIX), "{err}");
    assert_eq!(bodies(&server).await.len(), 1);
}

#[tokio::test]
async fn forced_handle_with_map_schema_sends_the_forced_request() {
    let server = MockServer::start().await;
    mount_sse(&server, FORCED_TOOL_SSE).await;
    let m = model(&server, RULE_B_MODEL_ID);
    let mut req = request(vec![]);
    req.model_settings.response_format = Some(map_format());
    let events = collect(&m, req).await;
    assert!(events.iter().all(|e| e.is_ok()), "{events:#?}");
    assert_eq!(text_of(&events), "{\"totals\":{}}");
    let sent = bodies(&server).await;
    assert_eq!(sent.len(), 1);
    assert!(is_forced(&sent[0]));
}
