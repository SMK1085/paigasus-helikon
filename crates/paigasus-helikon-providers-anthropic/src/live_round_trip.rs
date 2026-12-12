//! Live round trip of thinking blocks. Ignored by default.
//!
//! Run: `ANTHROPIC_API_KEY=... cargo test -p paigasus-helikon-providers-anthropic -- --ignored live_`
//! Optional: `ANTHROPIC_LIVE_MODEL_ID` (default `claude-sonnet-5-5`, used with
//! `ExtendedThinking::Adaptive`). Optional: `ANTHROPIC_LIVE_ENABLED_MODEL_ID`
//! (default `claude-haiku-4-5`, used with `ExtendedThinking::Enabled`).
//! Optional: `ANTHROPIC_LIVE_INTERLEAVED_MODEL_ID` (default `claude-haiku-4-5`,
//! used with `ExtendedThinking::Enabled` and the interleaved beta).
//!
//! Claude Sonnet 5.5 returns thinking blocks with empty text. No test here
//! needs a non-empty thinking text.
//!
//! `live_text_block_api_facts` checks the API facts of the SMA-854 design: a
//! text block before a thinking block drops it, and a whitespace-only or split
//! text block after it does not, also directly after the thinking block and as
//! the last block of the message.
//!
//! Run only the internally tagged enum test (SMA-848):
//! `ANTHROPIC_API_KEY=... cargo test -p paigasus-helikon-providers-anthropic --lib -- --ignored live_internally_tagged_enum_native`
//!
//! Run the closed-schema tests (SMA-848), each with its own filter:
//! `ANTHROPIC_API_KEY=... cargo test -p paigasus-helikon-providers-anthropic --lib -- --ignored --nocapture live_flattened_struct_and_enum_native`
//! `... live_adjacently_and_externally_tagged_native`
//! `... live_native_corpus`
//!
//! The tests live in `src/` so that they can call `build_body`. No assertion
//! message holds a signature or a redacted value. A message holds lengths and
//! counts only.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use paigasus_helikon_core::{
    Agent, AgentInput, CancellationToken, ContentPart, FinishReason, Item, LlmAgent, Model,
    ModelCapabilities, ModelError, ModelEvent, ModelRequest, ModelTurn, ModelTurnAccumulator,
    RunContext, RunResultStreaming, StopReason, Tool, ToolContext, ToolDef, ToolError, ToolOutput,
};

use crate::policy::OutputPath;
use crate::provider_data::{from_part, AnthropicData, ThinkingBlock};
use crate::translate::build_body;
use crate::{AnthropicModel, Effort, ExtendedThinking};

/// The prompt of the probe script.
const BASE_PROMPT: &str = "What is the weather in Paris? First look up the city code, then get \
the weather with that code. Think briefly before each step.";

/// The documented string that makes Anthropic return a redacted thinking block.
const REDACT_TRIGGER: &str = "ANTHROPIC_MAGIC_STRING_TRIGGER_REDACTED_THINKING_46C9A13E193C177646C7398A98432ECCCE4C1253D5E2D82641AC0E52CC2876CB";

const INTERLEAVED_BETA: &str = "interleaved-thinking-2025-05-14";

fn has_key() -> bool {
    if std::env::var("ANTHROPIC_API_KEY").is_err() {
        eprintln!("skipped: set ANTHROPIC_API_KEY");
        return false;
    }
    true
}

fn model_id() -> String {
    std::env::var("ANTHROPIC_LIVE_MODEL_ID").unwrap_or_else(|_| "claude-sonnet-5-5".into())
}

fn enabled_model_id() -> String {
    std::env::var("ANTHROPIC_LIVE_ENABLED_MODEL_ID").unwrap_or_else(|_| "claude-haiku-4-5".into())
}

fn interleaved_model_id() -> String {
    std::env::var("ANTHROPIC_LIVE_INTERLEAVED_MODEL_ID")
        .unwrap_or_else(|_| "claude-haiku-4-5".into())
}

/// The default model with adaptive thinking and the effort `max`. In a probe,
/// `claude-sonnet-5-5` skipped thinking on this short task at `medium` and at
/// `high`, and it thought at `max`.
fn make_model(beta: Option<&str>) -> AnthropicModel {
    let mut builder = AnthropicModel::messages(model_id())
        .extended_thinking(ExtendedThinking::Adaptive)
        .effort(Effort::Max);
    if let Some(beta) = beta {
        builder = builder.beta(beta);
    }
    builder.build().expect("the model builds from the env key")
}

/// A model from before 4.6 with enabled thinking. The redacted test runs here,
/// because on `claude-sonnet-5-5` the trigger string gives a normal thinking
/// block. The default model is Haiku 4.5. The interleaved test reads its own
/// model id, so a run can test interleaving on another model.
fn make_enabled_model(model_id: String, beta: Option<&str>) -> AnthropicModel {
    let mut builder =
        AnthropicModel::messages(model_id).extended_thinking(ExtendedThinking::Enabled {
            budget_tokens: 2048,
        });
    if let Some(beta) = beta {
        builder = builder.beta(beta);
    }
    builder.build().expect("the model builds from the env key")
}

fn tool_defs() -> Vec<ToolDef> {
    vec![
        ToolDef::new(
            "lookup_city_code",
            "Return the internal code for a city. You need the code before you can get the weather.",
            serde_json::json!({
                "type":"object","properties":{"city":{"type":"string"}},"required":["city"]
            }),
        ),
        ToolDef::new(
            "weather_by_code",
            "Get the weather for an internal city code.",
            serde_json::json!({
                "type":"object","properties":{"code":{"type":"string"}},"required":["code"]
            }),
        ),
    ]
}

fn tool_result_text(name: &str) -> &'static str {
    if name == "lookup_city_code" {
        "PAR-7351"
    } else {
        "18 C, light rain"
    }
}

fn first_request(prompt: &str) -> ModelRequest {
    let mut request = ModelRequest::new();
    request.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text {
            text: prompt.into(),
        }],
    }];
    request.tools = tool_defs();
    // Anthropic rejects a forced tool_choice with thinking on, so none is set.
    request.model_settings.max_output_tokens = Some(4096);
    request
}

/// Invoke the model and collect one turn. A stream error fails the test.
async fn run_turn(model: &dyn Model, request: ModelRequest, label: &str) -> ModelTurn {
    let mut stream = model
        .invoke(request, CancellationToken::new())
        .await
        .unwrap_or_else(|e| panic!("{label}: invoke failed: {e}"));
    let mut acc = ModelTurnAccumulator::new("root");
    while let Some(event) = stream.next().await {
        acc.observe(&event.unwrap_or_else(|e| panic!("{label}: stream error: {e}")));
    }
    acc.finish()
        .unwrap_or_else(|e| panic!("{label}: the turn does not assemble: {e}"))
}

/// The thinking blocks of the parts of the items, in order.
fn blocks_of_parts<'a>(parts: impl Iterator<Item = &'a ContentPart>) -> Vec<ThinkingBlock> {
    parts
        .filter_map(|part| match from_part(part) {
            Some((AnthropicData::Block { block, .. }, _)) => Some(block),
            _ => None,
        })
        .collect()
}

fn blocks_of_items(items: &[Item]) -> Vec<ThinkingBlock> {
    blocks_of_parts(items.iter().flat_map(|item| match item {
        Item::AssistantMessage { content, .. } => content.as_slice(),
        _ => &[],
    }))
}

fn signatures(blocks: &[ThinkingBlock]) -> Vec<String> {
    blocks
        .iter()
        .filter_map(|b| match b {
            ThinkingBlock::Thinking { signature, .. } => Some(signature.clone()),
            ThinkingBlock::RedactedThinking { .. } => None,
        })
        .collect()
}

fn redacted_data(blocks: &[ThinkingBlock]) -> Vec<String> {
    blocks
        .iter()
        .filter_map(|b| match b {
            ThinkingBlock::RedactedThinking { data } => Some(data.clone()),
            ThinkingBlock::Thinking { .. } => None,
        })
        .collect()
}

fn tool_calls(items: &[Item]) -> Vec<(String, String)> {
    items
        .iter()
        .filter_map(|item| match item {
            Item::ToolCall { call_id, name, .. } => Some((call_id.clone(), name.clone())),
            _ => None,
        })
        .collect()
}

/// The turn 2 request: the messages of turn 1, then one result per call.
fn second_request(first: &ModelRequest, items: &[Item]) -> ModelRequest {
    let mut request = first.clone();
    request.messages.extend(items.iter().cloned());
    for (call_id, name) in tool_calls(items) {
        request.messages.push(Item::ToolResult {
            call_id,
            content: vec![ContentPart::Text {
                text: tool_result_text(&name).into(),
            }],
        });
    }
    request
}

fn assert_turn_ok(turn: &ModelTurn, label: &str) {
    assert!(
        matches!(
            turn.finish_reason,
            FinishReason::Stop | FinishReason::ToolCalls
        ),
        "{label}: finish is not Stop or ToolCalls: {:?}",
        turn.finish_reason
    );
}

/// Turn 1, the check of the turn 2 body, and turn 2. Returns the turn 2 items.
async fn thinking_round_trip(model: &AnthropicModel) -> Vec<Item> {
    let first = first_request(BASE_PROMPT);
    let turn1 = run_turn(model, first.clone(), "turn 1").await;
    assert!(
        !tool_calls(&turn1.items).is_empty(),
        "turn 1 has no tool call ({} items); the model did not call a tool",
        turn1.items.len()
    );
    let sigs = signatures(&blocks_of_items(&turn1.items));
    assert!(
        !sigs.is_empty(),
        "turn 1 has no thinking Block part with a signature ({} items)",
        turn1.items.len()
    );

    let second = second_request(&first, &turn1.items);
    let body = build_body(&model.cfg, &second, OutputPath::ForcedTool)
        .expect("the turn 2 request translates")
        .body
        .to_string();
    for sig in &sigs {
        assert!(
            body.contains(sig.as_str()),
            "the turn 2 body does not hold a signature of turn 1 (length {})",
            sig.len()
        );
    }

    let turn2 = run_turn(model, second, "turn 2").await;
    assert_turn_ok(&turn2, "turn 2");
    turn2.items
}

#[tokio::test]
#[ignore]
async fn live_thinking_round_trip() {
    if !has_key() {
        return;
    }
    thinking_round_trip(&make_model(None)).await;
}

#[tokio::test]
#[ignore]
async fn live_thinking_round_trip_enabled() {
    if !has_key() {
        return;
    }
    thinking_round_trip(&make_enabled_model(enabled_model_id(), None)).await;
}

/// A hand-off changes `system` between the two requests. The prefix check
/// would reject the thinking block. With `drop_block` the API drops it and
/// the request succeeds.
#[tokio::test]
#[ignore]
async fn live_changed_system_drops_block_and_succeeds() {
    if !has_key() {
        return;
    }
    let model = make_model(None);
    let system = |text: &str| Item::System {
        content: vec![ContentPart::Text { text: text.into() }],
    };
    let mut first = first_request(BASE_PROMPT);
    first
        .messages
        .insert(0, system("You are the first agent. Answer briefly."));
    let turn1 = run_turn(&model, first.clone(), "turn 1").await;
    assert!(
        !tool_calls(&turn1.items).is_empty(),
        "turn 1 has no tool call ({} items); the model did not call a tool",
        turn1.items.len()
    );

    let sigs = signatures(&blocks_of_items(&turn1.items));
    assert!(
        !sigs.is_empty(),
        "turn 1 has no thinking Block part with a signature ({} items)",
        turn1.items.len()
    );

    let mut second = second_request(&first, &turn1.items);
    second.messages[0] = system("You are the second agent. Answer in one sentence.");
    let body = build_body(&model.cfg, &second, OutputPath::ForcedTool)
        .expect("the turn 2 request translates")
        .body
        .to_string();
    for sig in &sigs {
        assert!(
            body.contains(sig.as_str()),
            "the turn 2 body does not hold a signature of turn 1 (length {})",
            sig.len()
        );
    }
    let turn2 = run_turn(&model, second, "turn 2 with a changed system").await;
    assert_turn_ok(&turn2, "turn 2 with a changed system");
}

/// A model that records each request and delegates to Anthropic.
struct RecordingModel {
    inner: Arc<AnthropicModel>,
    seen: Arc<Mutex<Vec<ModelRequest>>>,
}

#[async_trait]
impl Model for RecordingModel {
    async fn invoke(
        &self,
        mut request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        request.model_settings.max_output_tokens = Some(4096);
        self.seen.lock().unwrap().push(request.clone());
        self.inner.invoke(request, cancel).await
    }

    fn capabilities(&self) -> ModelCapabilities {
        self.inner.capabilities()
    }

    fn provider(&self) -> &str {
        self.inner.provider()
    }

    fn model(&self) -> &str {
        self.inner.model()
    }
}

/// A tool with a fixed name and a fixed result.
struct FixedTool {
    name: &'static str,
    description: &'static str,
    schema: serde_json::Value,
}

#[async_trait]
impl Tool<()> for FixedTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        self.description
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new(serde_json::json!(tool_result_text(
            self.name
        ))))
    }
}

fn fixed_tools() -> Vec<FixedTool> {
    tool_defs()
        .into_iter()
        .map(|def| FixedTool {
            name: if def.name == "lookup_city_code" {
                "lookup_city_code"
            } else {
                "weather_by_code"
            },
            description: if def.name == "lookup_city_code" {
                "Return the internal code for a city. You need the code before you can get the weather."
            } else {
                "Get the weather for an internal city code."
            },
            schema: def.schema.clone(),
        })
        .collect()
}

#[tokio::test]
#[ignore]
async fn live_agent_loop_sends_signature() {
    if !has_key() {
        return;
    }
    let inner = Arc::new(make_model(None));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recording = RecordingModel {
        inner: Arc::clone(&inner),
        seen: Arc::clone(&seen),
    };
    let mut builder = LlmAgent::builder::<()>()
        .name("root")
        .instructions(BASE_PROMPT)
        .model(recording);
    for tool in fixed_tools() {
        builder = builder.tool(tool);
    }
    let agent = builder.build();
    let stream = agent
        .run(
            RunContext::ephemeral(()),
            AgentInput::from_user_text("Start."),
        )
        .await
        .expect("the agent starts");
    let result = RunResultStreaming::new(stream)
        .collect()
        .await
        .expect("the run collects");
    assert!(
        matches!(result.stop_reason, StopReason::Completed),
        "the run did not complete: {:?}",
        result.stop_reason
    );

    let requests = seen.lock().unwrap().clone();
    assert!(
        requests.len() >= 2,
        "the run made {} model request(s); a tool round needs at least 2",
        requests.len()
    );
    let second = &requests[1];
    let sigs = signatures(&blocks_of_parts(second.messages.iter().flat_map(
        |item| match item {
            Item::AssistantMessage { content, .. } => content.as_slice(),
            _ => &[],
        },
    )));
    assert!(
        !sigs.is_empty(),
        "the second request has no thinking Block part with a signature"
    );
    let body = build_body(&inner.cfg, second, OutputPath::ForcedTool)
        .expect("the second request translates")
        .body
        .to_string();
    for sig in &sigs {
        assert!(
            body.contains(sig.as_str()),
            "the second body does not hold a signature of its Block part (length {})",
            sig.len()
        );
    }
}

#[tokio::test]
#[ignore]
async fn live_redacted_round_trip() {
    if !has_key() {
        return;
    }
    let model = make_enabled_model(enabled_model_id(), None);
    let first = first_request(&format!("{REDACT_TRIGGER} {BASE_PROMPT}"));
    let turn1 = run_turn(&model, first.clone(), "turn 1").await;
    let redacted = redacted_data(&blocks_of_items(&turn1.items));
    assert!(
        !redacted.is_empty(),
        "turn 1 has no redacted thinking block ({} items)",
        turn1.items.len()
    );
    assert!(
        !tool_calls(&turn1.items).is_empty(),
        "turn 1 has no tool call ({} items); the model did not call a tool",
        turn1.items.len()
    );

    let second = second_request(&first, &turn1.items);
    let body = build_body(&model.cfg, &second, OutputPath::ForcedTool)
        .expect("the turn 2 request translates")
        .body
        .to_string();
    for data in &redacted {
        assert!(
            body.contains(data.as_str()),
            "the turn 2 body does not hold a redacted value of turn 1 (length {})",
            data.len()
        );
    }
    let turn2 = run_turn(&model, second, "turn 2").await;
    assert_turn_ok(&turn2, "turn 2");
}

#[tokio::test]
#[ignore]
async fn live_interleaved_beta_thinks_again() {
    if !has_key() {
        return;
    }
    let items = thinking_round_trip(&make_enabled_model(
        interleaved_model_id(),
        Some(INTERLEAVED_BETA),
    ))
    .await;
    assert!(
        !blocks_of_items(&items).is_empty(),
        "turn 2 has no thinking Block part. Run B saw one in turn 2 once, \
         and the model can skip thinking by chance, so run this test again"
    );
}

/// Send one non-streaming body. Returns the count of `thinking_dropped`
/// entries in `input_transformations`.
async fn count_dropped(model: &AnthropicModel, body: &serde_json::Value, name: &str) -> usize {
    let response = model
        .cfg
        .http
        .post(crate::http::messages_url(&model.cfg))
        .headers(crate::http::build_headers(&model.cfg))
        .json(body)
        .send()
        .await
        .unwrap_or_else(|e| panic!("{name}: the request failed to send: {e}"));
    let status = response.status();
    assert_eq!(status.as_u16(), 200, "{name}: the HTTP status is {status}");
    let value: serde_json::Value = response
        .json()
        .await
        .unwrap_or_else(|e| panic!("{name}: the response is not JSON: {e}"));
    value
        .get("input_transformations")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter(|t| t.get("type").and_then(|v| v.as_str()) == Some("thinking_dropped"))
                .count()
        })
        .unwrap_or(0)
}

/// The API facts of the SMA-854 design. A text block before a thinking block
/// drops the thinking block. A whitespace-only text block, or a split text
/// block, after it does not. A whitespace-only text block as the last block
/// of a non-last assistant message does not drop it either, and neither does a
/// whitespace-only text block directly after the thinking block.
#[tokio::test]
#[ignore]
async fn live_text_block_api_facts() {
    use serde_json::json;
    if !has_key() {
        return;
    }
    let model = make_model(None);
    let first = first_request(BASE_PROMPT);
    let turn1 = run_turn(&model, first.clone(), "turn 1").await;
    assert!(
        !tool_calls(&turn1.items).is_empty(),
        "turn 1 has no tool call ({} items)",
        turn1.items.len()
    );
    assert!(
        !signatures(&blocks_of_items(&turn1.items)).is_empty(),
        "turn 1 has no thinking signature ({} items)",
        turn1.items.len()
    );
    let has_text = turn1.items.iter().any(|item| match item {
        Item::AssistantMessage { content, .. } => content
            .iter()
            .any(|p| matches!(p, ContentPart::Text { text } if !text.is_empty())),
        _ => false,
    });
    assert!(
        has_text,
        "turn 1 has no non-empty text in an assistant message"
    );

    let mut body = build_body(
        &model.cfg,
        &second_request(&first, &turn1.items),
        OutputPath::ForcedTool,
    )
    .expect("the turn 2 request translates")
    .body;
    body["stream"] = json!(false);

    let msg_idx = body["messages"]
        .as_array()
        .expect("messages is an array")
        .iter()
        .position(|m| m["role"] == "assistant")
        .expect("the body has an assistant message");
    // A zero-drop form must change nothing before a thinking block. In an
    // interleaved response such as `[thinking, A, thinking, B, tool_use]`, an
    // edit at the first text block or at the first thinking block lands before
    // the second thinking block, and the API can drop that block. So each
    // zero-drop edit goes after the last thinking block.
    let last_thinking_idx = body["messages"][msg_idx]["content"]
        .as_array()
        .expect("content is an array")
        .iter()
        .rposition(|b| b["type"] == "thinking" || b["type"] == "redacted_thinking")
        .expect("the assistant message has a thinking block");
    let text_idx = body["messages"][msg_idx]["content"]
        .as_array()
        .expect("content is an array")
        .iter()
        .rposition(|b| b["type"] == "text")
        .filter(|&i| i > last_thinking_idx);
    if text_idx.is_none() {
        eprintln!(
            "skipped whitespace_text and split_text: no text block comes after the last thinking block"
        );
    }

    let with_content = |edit: &dyn Fn(&mut Vec<serde_json::Value>)| {
        let mut b = body.clone();
        let content = b["messages"][msg_idx]["content"]
            .as_array_mut()
            .expect("content is an array");
        edit(content);
        b
    };

    let exact = body.clone();
    let text_before_thinking = with_content(&|c| {
        c.insert(0, json!({"type":"text","text":"Noted."}));
    });
    let whitespace_text = text_idx.map(|text_idx| {
        with_content(&|c| {
            c.insert(text_idx + 1, json!({"type":"text","text":"\n\n"}));
        })
    });
    let split_text = text_idx.and_then(|text_idx| {
        let original_text = body["messages"][msg_idx]["content"][text_idx]["text"]
            .as_str()
            .expect("the text block has a string")
            .to_owned();
        if original_text.chars().count() < 2 {
            eprintln!("skipped split_text: the text has fewer than two chars");
            return None;
        }
        let mut cut = original_text.len() / 2;
        while !original_text.is_char_boundary(cut) {
            cut -= 1;
        }
        if cut == 0 {
            eprintln!("skipped split_text: the first char takes more than half the bytes");
            return None;
        }
        let (a, b) = original_text.split_at(cut);
        Some(with_content(&|c| {
            c[text_idx] = json!({"type":"text","text":a});
            c.insert(text_idx + 1, json!({"type":"text","text":b}));
        }))
    });
    let whitespace_text_last = with_content(&|c| {
        c.push(json!({"type":"text","text":"\n"}));
    });
    // The replay can send a whitespace-only piece directly after a thinking
    // block, for example for `[thinking, "\n\n", thinking, "B"]`.
    let whitespace_after_thinking = with_content(&|c| {
        c.insert(last_thinking_idx + 1, json!({"type":"text","text":"\n\n"}));
    });

    let n = count_dropped(&model, &text_before_thinking, "text_before_thinking").await;
    assert!(
        n >= 1,
        "the prefix check is not active; the other results mean nothing"
    );
    let n = count_dropped(&model, &exact, "exact").await;
    assert_eq!(n, 0, "exact: {n} thinking_dropped entries");
    if let Some(whitespace_text) = whitespace_text {
        let n = count_dropped(&model, &whitespace_text, "whitespace_text").await;
        assert_eq!(n, 0, "whitespace_text: {n} thinking_dropped entries");
    }
    let n = count_dropped(&model, &whitespace_text_last, "whitespace_text_last").await;
    assert_eq!(n, 0, "whitespace_text_last: {n} thinking_dropped entries");
    let n = count_dropped(
        &model,
        &whitespace_after_thinking,
        "whitespace_after_thinking",
    )
    .await;
    assert_eq!(
        n, 0,
        "whitespace_after_thinking: {n} thinking_dropped entries"
    );
    if let Some(split_text) = split_text {
        let n = count_dropped(&model, &split_text, "split_text").await;
        assert_eq!(n, 0, "split_text: {n} thinking_dropped entries");
    }
}

// ---------------------------------------------------------------------------
// SMA-848: native structured output and the forced-choice policy.
// ---------------------------------------------------------------------------

/// A model with the given thinking mode. `Adaptive` also sets the effort `max`.
fn structured_model(model_id: &str, thinking: ExtendedThinking) -> AnthropicModel {
    let mut builder = AnthropicModel::messages(model_id).extended_thinking(thinking);
    if matches!(thinking, ExtendedThinking::Adaptive) {
        builder = builder.effort(Effort::Max);
    }
    builder.build().expect("the model builds from the env key")
}

/// The two configurations of a structured-output test, with a label each.
fn thinking_configs() -> [(&'static str, ExtendedThinking); 2] {
    [
        ("adaptive+max", ExtendedThinking::Adaptive),
        ("disabled", ExtendedThinking::Disabled),
    ]
}

/// The result type of the simple structured-output tests.
#[derive(Debug, serde::Deserialize)]
struct CityWeather {
    city: String,
    temperature_c: i64,
}

fn city_weather_format() -> paigasus_helikon_core::ResponseFormat {
    paigasus_helikon_core::ResponseFormat::JsonSchema {
        name: "city_weather".into(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "city": { "type": "string" },
                "temperature_c": { "type": "integer" }
            },
            "required": ["city", "temperature_c"],
            "additionalProperties": false
        }),
        strict: true,
    }
}

/// A request with a response format. `Adaptive` thinking gets 8192
/// output tokens, so that a long thinking run does not truncate the JSON.
fn structured_request(
    prompt: &str,
    format: paigasus_helikon_core::ResponseFormat,
    thinking: ExtendedThinking,
) -> ModelRequest {
    let mut request = ModelRequest::new();
    request.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text {
            text: prompt.into(),
        }],
    }];
    request.model_settings.response_format = Some(format);
    request.model_settings.max_output_tokens =
        Some(if matches!(thinking, ExtendedThinking::Adaptive) {
            8192
        } else {
            4096
        });
    request
}

/// Invoke the model and join the `TokenDelta` texts. A stream error fails the test.
async fn collect_text(model: &dyn Model, request: ModelRequest, label: &str) -> String {
    let mut stream = model
        .invoke(request, CancellationToken::new())
        .await
        .unwrap_or_else(|e| panic!("{label}: invoke failed: {e}"));
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        if let ModelEvent::TokenDelta { text: delta } =
            event.unwrap_or_else(|e| panic!("{label}: stream error: {e}"))
        {
            text.push_str(&delta);
        }
    }
    text
}

/// Parse the joined text into `T`. The message holds the length, not the text.
fn parse_output<T: serde::de::DeserializeOwned>(text: &str, label: &str) -> T {
    serde_json::from_str(text).unwrap_or_else(|e| {
        panic!(
            "{label}: the joined TokenDelta text ({} bytes) does not parse: {e}",
            text.len()
        )
    })
}

/// Run the simple structured-output request on one model, in both configurations.
async fn assert_city_weather(model_id: &str, expected_path: OutputPath) {
    for (config, thinking) in thinking_configs() {
        let label = format!("{model_id} [{config}]");
        let model = structured_model(model_id, thinking);
        assert_eq!(
            model.policy.path(),
            expected_path,
            "{label}: the output path before the request"
        );
        let request = structured_request(
            "Give the city Paris and a plausible temperature in degrees Celsius.",
            city_weather_format(),
            thinking,
        );
        let text = collect_text(&model, request, &label).await;
        let parsed: CityWeather = parse_output(&text, &label);
        assert!(!parsed.city.is_empty(), "{label}: the city is empty");
        let _ = parsed.temperature_c;
        assert_eq!(
            model.policy.path(),
            expected_path,
            "{label}: the output path after the request"
        );
    }
}

/// Send one raw forced-choice request. Returns the status, the error type and
/// the error message.
async fn forced_choice_status(
    model: &AnthropicModel,
    model_id: &str,
    thinking: Option<serde_json::Value>,
) -> (u16, String, String) {
    let mut body = serde_json::json!({
        "model": model_id,
        "max_tokens": 4096,
        "messages": [{ "role": "user", "content": "Give the weather in Paris." }],
        "tools": [{
            "name": "answer",
            "description": "Give the answer.",
            "input_schema": {
                "type": "object",
                "properties": { "city": { "type": "string" } },
                "required": ["city"]
            }
        }],
        "tool_choice": { "type": "any" }
    });
    if let Some(thinking) = thinking {
        body["thinking"] = thinking;
    }
    let response = model
        .cfg
        .http
        .post(crate::http::messages_url(&model.cfg))
        .headers(crate::http::build_headers(&model.cfg))
        .json(&body)
        .send()
        .await
        .unwrap_or_else(|e| panic!("{model_id}: the request failed to send: {e}"));
    let status = response.status().as_u16();
    let value: serde_json::Value = response
        .json()
        .await
        .unwrap_or_else(|e| panic!("{model_id}: the response is not JSON: {e}"));
    let field = |name: &str| value["error"][name].as_str().unwrap_or_default().to_owned();
    (status, field("type"), field("message"))
}

/// The canary of the static rule. A forced `any` gets the rejection on
/// `claude-sonnet-5-5`, and `claude-haiku-4-5` rejects it with manual thinking.
/// If this test fails, the API changed and the policy needs a new look.
#[tokio::test]
#[ignore]
async fn live_forced_choice_canary() {
    if !has_key() {
        return;
    }
    let model = make_model(None);

    let (status, error_type, message) =
        forced_choice_status(&model, "claude-sonnet-5-5", None).await;
    assert!(
        crate::error::is_forced_choice_rejection(status, &error_type, &message),
        "claude-sonnet-5-5: forced `any` is not rejected as expected: status {status}, \
         type {error_type}, message {message}"
    );

    let (status, _error_type, message) = forced_choice_status(
        &model,
        "claude-haiku-4-5",
        Some(serde_json::json!({ "type": "enabled", "budget_tokens": 1024 })),
    )
    .await;
    assert_eq!(status, 400, "claude-haiku-4-5: the HTTP status is {status}");
    assert!(
        message.contains("Thinking may not be enabled when tool_choice forces tool use."),
        "claude-haiku-4-5: unexpected message: {message}"
    );
}

#[tokio::test]
#[ignore]
async fn live_structured_output_native_models() {
    if !has_key() {
        return;
    }
    for model_id in ["claude-sonnet-5-5", "claude-opus-5-5", "claude-fable-5-2"] {
        assert_city_weather(model_id, OutputPath::Native).await;
    }
}

/// `claude-haiku-4-5` with manual thinking takes the native path. One
/// configuration only. The budget is below `max_output_tokens`.
#[tokio::test]
#[ignore]
async fn live_structured_output_manual_thinking() {
    if !has_key() {
        return;
    }
    let label = "claude-haiku-4-5 [enabled 1024]";
    let thinking = ExtendedThinking::Enabled {
        budget_tokens: 1024,
    };
    let model = structured_model("claude-haiku-4-5", thinking);
    assert_eq!(
        model.policy.path(),
        OutputPath::Native,
        "{label}: the output path before the request"
    );
    let request = structured_request(
        "Give the city Paris and a plausible temperature in degrees Celsius.",
        city_weather_format(),
        thinking,
    );
    let text = collect_text(&model, request, label).await;
    let parsed: CityWeather = parse_output(&text, label);
    assert!(!parsed.city.is_empty(), "{label}: the city is empty");
}

#[tokio::test]
#[ignore]
async fn live_structured_output_forced_path() {
    if !has_key() {
        return;
    }
    assert_city_weather("claude-sonnet-5", OutputPath::ForcedTool).await;
}

/// The finalizing turn has a tool call and a tool result in the history, and
/// no tools in the request.
#[tokio::test]
#[ignore]
async fn live_finalizing_turn_native() {
    if !has_key() {
        return;
    }
    for (config, thinking) in thinking_configs() {
        let label = format!("finalizing turn [{config}]");
        let model = structured_model("claude-sonnet-5-5", thinking);
        let mut request = structured_request(
            "What is the weather in Paris? Use the tool, then give the answer.",
            city_weather_format(),
            thinking,
        );
        request.messages.push(Item::ToolCall {
            call_id: "toolu_live_1".into(),
            name: "weather_by_city".into(),
            args: serde_json::json!({ "city": "Paris" }),
        });
        request.messages.push(Item::ToolResult {
            call_id: "toolu_live_1".into(),
            content: vec![ContentPart::Text {
                text: "Paris: 18 C, light rain".into(),
            }],
        });
        assert!(request.tools.is_empty(), "{label}: the request has tools");
        let text = collect_text(&model, request, &label).await;
        let parsed: CityWeather = parse_output(&text, &label);
        assert_eq!(parsed.city, "Paris", "{label}: unexpected city");
        assert_eq!(parsed.temperature_c, 18, "{label}: unexpected temperature");
    }
}

#[derive(Debug, serde::Deserialize)]
enum Mood {
    Calm,
    Stormy,
}

#[derive(Debug, serde::Deserialize)]
struct Place {
    name: String,
    country: String,
}

#[derive(Debug, serde::Deserialize)]
struct Wind {
    speed_kmh: f64,
}

#[derive(Debug, serde::Deserialize)]
struct Forecast {
    days: u32,
    rain_percent: u8,
    place: Place,
    mood: Option<Mood>,
    wind: Option<Wind>,
    average_c: f64,
    #[serde(default)]
    note: String,
}

/// The schema of `Forecast`. `schemars` is not a dependency of this crate, so
/// this schema is written by hand in the shape that `schemars` 1.x emits for
/// this struct: `format` and `minimum`/`maximum` on the integers, `anyOf` with
/// `null` for the options, `$defs` with `$ref`, and `default`.
fn forecast_schema() -> serde_json::Value {
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Forecast",
        "type": "object",
        "properties": {
            "days": { "type": "integer", "format": "uint32", "minimum": 0 },
            "rain_percent": {
                "type": "integer", "format": "uint8", "minimum": 0, "maximum": 255
            },
            "place": { "$ref": "#/$defs/Place" },
            "mood": { "anyOf": [{ "$ref": "#/$defs/Mood" }, { "type": "null" }] },
            "wind": { "anyOf": [{ "$ref": "#/$defs/Wind" }, { "type": "null" }] },
            "average_c": { "type": "number", "format": "double" },
            "note": { "type": "string", "default": "" }
        },
        "required": ["days", "rain_percent", "place", "average_c"],
        "$defs": {
            "Place": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "country": { "type": "string" }
                },
                "required": ["name", "country"]
            },
            "Mood": { "type": "string", "enum": ["Calm", "Stormy"] },
            "Wind": {
                "type": "object",
                "properties": { "speed_kmh": { "type": "number", "format": "double" } },
                "required": ["speed_kmh"]
            }
        }
    })
}

/// A schema of the shape that `schemars` emits must reach the native path and
/// come back as valid JSON.
#[tokio::test]
#[ignore]
async fn live_schemars_type_native() {
    if !has_key() {
        return;
    }
    for (config, thinking) in thinking_configs() {
        let label = format!("schemars-shaped schema [{config}]");
        let model = structured_model("claude-sonnet-5-5", thinking);
        let request = structured_request(
            "Give a 3 day forecast for Paris, France. Use a calm mood and no wind.",
            paigasus_helikon_core::ResponseFormat::JsonSchema {
                name: "forecast".into(),
                schema: forecast_schema(),
                strict: true,
            },
            thinking,
        );
        let text = collect_text(&model, request, &label).await;
        let parsed: Forecast = parse_output(&text, &label);
        assert!(!parsed.place.name.is_empty(), "{label}: the place is empty");
        assert!(
            !parsed.place.country.is_empty(),
            "{label}: the country is empty"
        );
        let _ = (
            parsed.days,
            parsed.rain_percent,
            parsed.average_c,
            parsed.mood,
            parsed.wind.map(|w| w.speed_kmh),
            parsed.note,
        );
    }
}

/// With no static rule, the handle learns the native path from the rejection.
#[tokio::test]
#[ignore]
async fn live_rule_b_learns() {
    if !has_key() {
        return;
    }
    for (config, thinking) in thinking_configs() {
        let label = format!("rule B [{config}]");
        let mut builder = AnthropicModel::messages("claude-sonnet-5-5").extended_thinking(thinking);
        if matches!(thinking, ExtendedThinking::Adaptive) {
            builder = builder.effort(Effort::Max);
        }
        let cfg = builder
            .build_config()
            .expect("the config builds from the env key");
        let model = AnthropicModel::from_config_without_static_rule(cfg);
        let request = structured_request(
            "Give the city Paris and a plausible temperature in degrees Celsius.",
            city_weather_format(),
            thinking,
        );
        let text = collect_text(&model, request, &label).await;
        let parsed: CityWeather = parse_output(&text, &label);
        assert!(!parsed.city.is_empty(), "{label}: the city is empty");
        assert_eq!(
            model.policy.path(),
            OutputPath::Native,
            "{label}: the handle did not learn the native path"
        );
    }
}

/// A struct inside a newtype variant of `LedgerEntry`.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct Money {
    amount: f64,
    currency: String,
}

/// An internally tagged enum. `schemars` emits a `oneOf` whose branches have
/// a `$ref` beside `properties`, the ref composition of the schema rewrite.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "type")]
enum LedgerEntry {
    Deposit(Money),
    Transfer {
        from: String,
        to: String,
        amount: f64,
    },
}

/// The `schemars` schema of an internally tagged enum must reach the native
/// path and come back as a value of the enum.
#[tokio::test]
#[ignore]
async fn live_internally_tagged_enum_native() {
    if !has_key() {
        return;
    }
    let schema =
        serde_json::to_value(schemars::schema_for!(LedgerEntry)).expect("the schema serializes");
    for (config, thinking) in thinking_configs() {
        let label = format!("internally tagged enum [{config}]");
        let model = structured_model("claude-sonnet-5-5", thinking);
        let request = structured_request(
            "Record a deposit of 100 USD as a ledger entry.",
            paigasus_helikon_core::ResponseFormat::JsonSchema {
                name: "ledger_entry".into(),
                schema: schema.clone(),
                strict: true,
            },
            thinking,
        );
        let text = collect_text(&model, request, &label).await;
        let parsed: LedgerEntry = parse_output(&text, &label);
        match parsed {
            LedgerEntry::Deposit(money) => {
                assert!(!money.currency.is_empty(), "{label}: the currency is empty");
                let _ = money.amount;
            }
            LedgerEntry::Transfer { from, to, amount } => panic!(
                "{label}: expected a deposit, got a transfer (from {} bytes, to {} bytes, amount {amount})",
                from.len(),
                to.len()
            ),
        }
    }
}

/// A struct with a flattened struct and a flattened internally tagged enum.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct FlatEntry {
    id: String,
    #[serde(flatten)]
    detail: FlatDetail,
    #[serde(flatten)]
    entry: FlatKind,
}

/// The flattened struct of `FlatEntry`.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct FlatDetail {
    note: String,
    count: Option<u32>,
}

/// The flattened internally tagged enum of `FlatEntry`.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind")]
enum FlatKind {
    Deposit { amount: f64 },
    Withdrawal { amount: f64, reason: String },
}

/// A flattened struct and a flattened internally tagged enum must reach the
/// native path as a closed schema and come back as a value of the struct.
#[tokio::test]
#[ignore]
async fn live_flattened_struct_and_enum_native() {
    if !has_key() {
        return;
    }
    let schema =
        serde_json::to_value(schemars::schema_for!(FlatEntry)).expect("the schema serializes");
    for (config, thinking) in thinking_configs() {
        let label = format!("flattened struct and enum [{config}]");
        let model = structured_model("claude-sonnet-5-5", thinking);
        let mut request = structured_request(
            "Record entry e1 with the note \"rent\" as a deposit of 100.",
            paigasus_helikon_core::ResponseFormat::JsonSchema {
                name: "flat_entry".into(),
                schema: schema.clone(),
                strict: true,
            },
            thinking,
        );
        request.model_settings.max_output_tokens = Some(2000);
        let text = collect_text(&model, request, &label).await;
        let parsed: FlatEntry = parse_output(&text, &label);
        assert!(!parsed.id.is_empty(), "{label}: the id is empty");
        assert!(!parsed.detail.note.is_empty(), "{label}: the note is empty");
        let _ = parsed.detail.count;
        match parsed.entry {
            FlatKind::Deposit { amount } => {
                let _ = amount;
            }
            FlatKind::Withdrawal { amount, reason } => panic!(
                "{label}: expected a deposit, got a withdrawal (amount {amount}, reason {} bytes)",
                reason.len()
            ),
        }
    }
}

/// An adjacently tagged enum. A variant that the test does not expect has
/// fields that no code reads.
#[allow(dead_code)]
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "t", content = "c")]
enum Adjacent {
    Number(u32),
    Text { value: String },
}

/// An externally tagged enum.
#[allow(dead_code)]
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
enum External {
    Credit,
    Debit { amount: f64 },
}

/// The result type of the externally and adjacently tagged test.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct TaggedPair {
    adjacent: Adjacent,
    external: External,
}

/// An adjacently and an externally tagged enum must come back as values.
#[tokio::test]
#[ignore]
async fn live_adjacently_and_externally_tagged_native() {
    if !has_key() {
        return;
    }
    let schema =
        serde_json::to_value(schemars::schema_for!(TaggedPair)).expect("the schema serializes");
    for (config, thinking) in thinking_configs() {
        let label = format!("adjacently and externally tagged [{config}]");
        let model = structured_model("claude-sonnet-5-5", thinking);
        let mut request = structured_request(
            "Give the adjacent value as the number 7 and the external value as a debit of 12.5.",
            paigasus_helikon_core::ResponseFormat::JsonSchema {
                name: "tagged_pair".into(),
                schema: schema.clone(),
                strict: true,
            },
            thinking,
        );
        request.model_settings.max_output_tokens = Some(2000);
        let text = collect_text(&model, request, &label).await;
        let parsed: TaggedPair = parse_output(&text, &label);
        assert!(
            matches!(parsed.adjacent, Adjacent::Number(7)),
            "{label}: expected the adjacent number 7"
        );
        assert!(
            matches!(parsed.external, External::Debit { amount } if (amount - 12.5).abs() < 1e-9),
            "{label}: expected the external debit of 12.5"
        );
    }
}

/// Every case of the `schemars` corpus must pass the real API as a closed
/// schema. The value must be accepted by S' and by `relax(S)`, and must
/// deserialize into the Rust type. The check uses `relax(S)`, not S: the model
/// can break a limit that the transform removed (difference 1), and the API
/// does not enforce the removed limit.
#[tokio::test]
#[ignore]
async fn live_native_corpus() {
    use crate::translate::native_schema::corpus::corpus;
    use crate::translate::native_schema::equiv::relax;
    use crate::translate::native_schema::native_output_schema;

    if !has_key() {
        return;
    }
    let model = structured_model("claude-sonnet-5-5", ExtendedThinking::Disabled);
    let mut failures: Vec<String> = Vec::new();
    for case in corpus() {
        let label = format!("corpus case {}", case.name);
        let native = native_output_schema(&case.schema)
            .unwrap_or_else(|e| panic!("{label}: the transform fails: {e}"));
        let mut request = ModelRequest::new();
        request.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text {
                text: "Give one example value of the schema. Use short, plain values.".into(),
            }],
        }];
        request.model_settings.response_format =
            Some(paigasus_helikon_core::ResponseFormat::JsonSchema {
                name: "corpus_case".into(),
                schema: case.schema.clone(),
                strict: true,
            });
        request.model_settings.max_output_tokens = Some(2000);
        let mut stream = match model.invoke(request, CancellationToken::new()).await {
            Ok(stream) => stream,
            Err(e) => {
                failures.push(format!("{label}: invoke failed: {e}"));
                continue;
            }
        };
        let mut text = String::new();
        let mut finish = None;
        let mut error = None;
        while let Some(event) = stream.next().await {
            match event {
                Ok(ModelEvent::TokenDelta { text: delta }) => text.push_str(&delta),
                Ok(ModelEvent::Finish { reason }) => finish = Some(reason),
                Ok(_) => {}
                Err(e) => {
                    error = Some(e.to_string());
                    break;
                }
            }
        }
        if let Some(e) = error {
            failures.push(format!("{label}: stream error: {e}\nS': {}", native.schema));
            continue;
        }
        match finish {
            None => {
                failures.push(format!("{label}: the stream has no Finish event"));
                continue;
            }
            Some(FinishReason::Length) => {
                failures.push(format!("{label}: the finish reason is Length"));
                continue;
            }
            Some(_) => {}
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            failures.push(format!(
                "{label}: the text ({} bytes) is not JSON",
                text.len()
            ));
            continue;
        };
        let accepts = |schema: &serde_json::Value| {
            jsonschema::validator_for(schema)
                .map(|v| v.is_valid(&value))
                .unwrap_or(false)
        };
        if !accepts(&native.schema) {
            failures.push(format!("{label}: S' rejects the value {value}"));
        } else if !accepts(&relax(&case.schema)) {
            failures.push(format!("{label}: relax(S) rejects the value {value}"));
        } else if !(case.deserializes)(&value) {
            failures.push(format!("{label}: the value {value} does not deserialize"));
        } else if case.own_type {
            eprintln!("[live] {label}: ok ({} bytes)", text.len());
        } else {
            // The Rust check reads a twin type or a hand-written shape, not the type that gave
            // the schema: this is a check of the wire schema only.
            eprintln!(
                "[live] {label}: ok, wire schema only, no own-type round trip ({} bytes)",
                text.len()
            );
        }
    }
    assert!(
        failures.is_empty(),
        "{} corpus case(s) failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
