//! Live round trip of reasoning blocks on Bedrock. Ignored by default.
//!
//! Run: `AWS_PROFILE=... AWS_DEFAULT_REGION=... BEDROCK_LIVE_SONNET_MODEL_ID=... \
//! BEDROCK_LIVE_HAIKU_MODEL_ID=... cargo test -p paigasus-helikon-providers-bedrock \
//! live_round_trip -- --ignored --nocapture`
//!
//! `BEDROCK_LIVE_SONNET_MODEL_ID` example: `us.anthropic.claude-sonnet-5-5`
//! (used with `ExtendedThinking::Adaptive`). `BEDROCK_LIVE_HAIKU_MODEL_ID`
//! example: `us.anthropic.claude-haiku-4-5-20251001-v1:0` (used with
//! `ExtendedThinking::Enabled`). AWS credentials come from the default chain.
//! A test whose variable is not set prints `skipped: set <VAR>` and returns.
//!
//! The tests live in `src/` so that they can call `build_request`. No
//! assertion message holds a signature, a redacted value, a request or a
//! block. A message holds lengths, counts and booleans only.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use aws_sdk_bedrockruntime::types::{ContentBlock, ReasoningContentBlock};
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use paigasus_helikon_core::{
    Agent, AgentInput, CancellationToken, ContentPart, FinishReason, Item, LlmAgent, Model,
    ModelCapabilities, ModelError, ModelEvent, ModelRequest, ModelTurn, ModelTurnAccumulator,
    ResponseFormat, RunContext, RunResultStreaming, StopReason, Tool, ToolContext, ToolDef,
    ToolError, ToolOutput,
};

use crate::provider_data::{from_part, BedrockData, ReasoningBlock};
use crate::translate::{build_request, PreparedConverse};
use crate::{BedrockModel, Effort, ExtendedThinking};

const SONNET_VAR: &str = "BEDROCK_LIVE_SONNET_MODEL_ID";
const HAIKU_VAR: &str = "BEDROCK_LIVE_HAIKU_MODEL_ID";

/// A two-step task: the second call needs the result of the first.
const BASE_PROMPT: &str = "Find the status of order 4711. First look up the order to get the \
customer id, then look up the customer with that id. Think briefly before each step.";

/// The documented string that makes Claude return a redacted reasoning block.
const REDACT_TRIGGER: &str = "ANTHROPIC_MAGIC_STRING_TRIGGER_REDACTED_THINKING_46C9A13E193C177646C7398A98432ECCCE4C1253D5E2D82641AC0E52CC2876CB";

const INTERLEAVED_BETA: &str = "interleaved-thinking-2025-05-14";

/// The model id from `var`, or `None` after a skip message.
fn model_id(var: &str) -> Option<String> {
    match std::env::var(var) {
        Ok(v) if !v.is_empty() => Some(v),
        _ => {
            eprintln!("skipped: set {var}");
            None
        }
    }
}

/// A model with the given thinking settings. `max_output_tokens_default` is
/// above the 2048 budget; this is the value of the probe.
async fn make_model(
    id: &str,
    thinking: ExtendedThinking,
    effort: Option<Effort>,
    beta: Option<&str>,
) -> BedrockModel {
    let sdk = aws_config::defaults(aws_config::BehaviorVersion::v2026_11_17())
        .load()
        .await;
    let mut builder = BedrockModel::converse(id)
        .sdk_config(&sdk)
        .extended_thinking(thinking)
        .max_output_tokens_default(8000);
    if let Some(effort) = effort {
        builder = builder.effort(effort);
    }
    if let Some(beta) = beta {
        builder = builder.anthropic_beta(beta);
    }
    builder.build().expect("the model builds")
}

fn tool_defs() -> Vec<ToolDef> {
    vec![
        ToolDef::new(
            "lookup_order",
            "Look up an order by its number. Returns the customer id of the order.",
            serde_json::json!({
                "type":"object","properties":{"order_id":{"type":"string"}},"required":["order_id"]
            }),
        ),
        ToolDef::new(
            "lookup_customer",
            "Look up a customer by customer id. Returns the status of the customer's order.",
            serde_json::json!({
                "type":"object","properties":{"customer_id":{"type":"string"}},"required":["customer_id"]
            }),
        ),
    ]
}

fn tool_result_text(name: &str) -> &'static str {
    if name == "lookup_order" {
        "customer id: C-2093"
    } else {
        "order 4711 shipped on 2026-11-02"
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
    assert!(
        acc.finish_seen(),
        "{label}: the stream ended with no Finish event"
    );
    acc.finish()
        .unwrap_or_else(|e| panic!("{label}: the turn does not assemble: {e}"))
}

/// The reasoning blocks of the assistant messages of the items, in order.
fn blocks_of_items(items: &[Item]) -> Vec<ReasoningBlock> {
    items
        .iter()
        .flat_map(|item| match item {
            Item::AssistantMessage { content, .. } => content.as_slice(),
            _ => &[],
        })
        .filter_map(|part| match from_part(part) {
            Some((BedrockData::Block { block, .. }, _)) => Some(block),
            _ => None,
        })
        .collect()
}

fn signatures(blocks: &[ReasoningBlock]) -> Vec<String> {
    blocks
        .iter()
        .filter_map(|b| match b {
            ReasoningBlock::ReasoningText { signature, .. } => Some(signature.clone()),
            ReasoningBlock::Redacted { .. } => None,
        })
        .collect()
}

fn redacted_count(blocks: &[ReasoningBlock]) -> usize {
    blocks
        .iter()
        .filter(|b| matches!(b, ReasoningBlock::Redacted { .. }))
        .count()
}

/// The signatures of the reasoning text blocks in a prepared request.
fn signatures_in_request(p: &PreparedConverse) -> Vec<String> {
    p.messages
        .iter()
        .flat_map(|m| m.content())
        .filter_map(|block| match block {
            ContentBlock::ReasoningContent(ReasoningContentBlock::ReasoningText(t)) => {
                t.signature().map(str::to_owned)
            }
            _ => None,
        })
        .collect()
}

/// The count of redacted reasoning blocks in a prepared request.
fn redacted_in_request(p: &PreparedConverse) -> usize {
    p.messages
        .iter()
        .flat_map(|m| m.content())
        .filter(|block| {
            matches!(
                block,
                ContentBlock::ReasoningContent(ReasoningContentBlock::RedactedContent(_))
            )
        })
        .count()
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

/// Run turn 1 up to 3 times, until the turn has a tool call and the blocks
/// satisfy `ready`. The model can skip thinking by choice.
async fn first_turn(
    model: &dyn Model,
    request: &ModelRequest,
    label: &str,
    ready: fn(&[ReasoningBlock]) -> bool,
) -> ModelTurn {
    for _ in 0..3 {
        let turn = run_turn(model, request.clone(), "turn 1").await;
        if !tool_calls(&turn.items).is_empty() && ready(&blocks_of_items(&turn.items)) {
            return turn;
        }
    }
    panic!("turn 1 had no tool call and the needed reasoning blocks after 3 tries ({label})");
}

/// At least one signed reasoning text block.
fn has_signed_text(blocks: &[ReasoningBlock]) -> bool {
    !signatures(blocks).is_empty()
}

/// At least one redacted block.
fn has_redacted(blocks: &[ReasoningBlock]) -> bool {
    redacted_count(blocks) > 0
}

/// At least one block of any kind.
fn has_any_block(blocks: &[ReasoningBlock]) -> bool {
    !blocks.is_empty()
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

#[tokio::test]
#[ignore]
async fn live_sonnet_adaptive_round_trip() {
    let Some(id) = model_id(SONNET_VAR) else {
        return;
    };
    let model = make_model(&id, ExtendedThinking::Adaptive, Some(Effort::Max), None).await;
    let first = first_request(BASE_PROMPT);
    let turn1 = first_turn(&model, &first, "sonnet adaptive", has_signed_text).await;
    let sigs = signatures(&blocks_of_items(&turn1.items));
    assert!(
        !sigs.is_empty(),
        "turn 1 has no reasoning text block with a signature ({} items)",
        turn1.items.len()
    );

    let second = second_request(&first, &turn1.items);
    let prepared = build_request(&model.config, &second, model.policy.path())
        .expect("the turn 2 request translates");
    let sent = signatures_in_request(&prepared);
    for sig in &sigs {
        assert!(
            sent.contains(sig),
            "the turn 2 request does not hold a signature of turn 1 (length {})",
            sig.len()
        );
    }

    let turn2 = run_turn(&model, second, "turn 2").await;
    assert_turn_ok(&turn2, "turn 2");
}

#[tokio::test]
#[ignore]
async fn live_haiku_interleaved_thinks_after_tool_result() {
    let Some(id) = model_id(HAIKU_VAR) else {
        return;
    };
    let model = make_model(
        &id,
        ExtendedThinking::Enabled {
            budget_tokens: 2048,
        },
        None,
        Some(INTERLEAVED_BETA),
    )
    .await;
    let first = first_request(BASE_PROMPT);
    let turn1 = first_turn(&model, &first, "haiku interleaved", has_any_block).await;
    let second = second_request(&first, &turn1.items);
    let turn2 = run_turn(&model, second, "turn 2").await;
    assert_turn_ok(&turn2, "turn 2");
    assert!(
        !blocks_of_items(&turn2.items).is_empty(),
        "turn 2 has no reasoning block; this can be the model's choice (3 of 3 in the probe); \
         a failure of this test alone does not block a merge"
    );
}

#[tokio::test]
#[ignore]
async fn live_haiku_redacted_round_trip() {
    let Some(id) = model_id(HAIKU_VAR) else {
        return;
    };
    let model = make_model(
        &id,
        ExtendedThinking::Enabled {
            budget_tokens: 2048,
        },
        None,
        None,
    )
    .await;
    let first = first_request(&format!("{REDACT_TRIGGER} {BASE_PROMPT}"));
    let turn1 = first_turn(&model, &first, "haiku redacted", has_redacted).await;
    let sent1 = redacted_count(&blocks_of_items(&turn1.items));
    assert!(
        sent1 >= 1,
        "turn 1 has no redacted reasoning block ({} items)",
        turn1.items.len()
    );

    let second = second_request(&first, &turn1.items);
    let prepared = build_request(&model.config, &second, model.policy.path())
        .expect("the turn 2 request translates");
    assert_eq!(
        redacted_in_request(&prepared),
        sent1,
        "the redacted count of the turn 2 request differs from turn 1"
    );
    let turn2 = run_turn(&model, second, "turn 2").await;
    assert_turn_ok(&turn2, "turn 2");
}

/// A model that records each request and delegates to Bedrock.
struct RecordingModel {
    inner: Arc<BedrockModel>,
    seen: Arc<Mutex<Vec<ModelRequest>>>,
}

#[async_trait]
impl Model for RecordingModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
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
        .map(|def| {
            let is_order = def.name == "lookup_order";
            FixedTool {
                name: if is_order {
                    "lookup_order"
                } else {
                    "lookup_customer"
                },
                description: if is_order {
                    "Look up an order by its number. Returns the customer id of the order."
                } else {
                    "Look up a customer by customer id. Returns the status of the customer's order."
                },
                schema: def.schema.clone(),
            }
        })
        .collect()
}

#[tokio::test]
#[ignore]
async fn live_agent_loop_sends_signature() {
    let Some(id) = model_id(SONNET_VAR) else {
        return;
    };
    let inner =
        Arc::new(make_model(&id, ExtendedThinking::Adaptive, Some(Effort::Max), None).await);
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
    let prepared = build_request(&inner.config, &requests[1], inner.policy.path())
        .expect("the second request translates");
    assert!(
        !signatures_in_request(&prepared).is_empty(),
        "the second request holds no reasoning signature"
    );
}

#[tokio::test]
#[ignore]
async fn live_haiku_thinking_with_json_schema() {
    let Some(id) = model_id(HAIKU_VAR) else {
        return;
    };
    let model = make_model(
        &id,
        ExtendedThinking::Enabled {
            budget_tokens: 2048,
        },
        None,
        None,
    )
    .await;
    let mut request = ModelRequest::new();
    request.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text {
            text: "Give a transaction: deposit of 100 USD.".into(),
        }],
    }];
    request.model_settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "Transaction".into(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "operation": { "type": "string" },
                "amount": { "type": "number" }
            },
            "required": ["operation", "amount"],
            "additionalProperties": false
        }),
        strict: false,
    });

    let prepared = build_request(&model.config, &request, model.policy.path())
        .expect("the request translates");
    assert!(
        prepared.output_config.is_some(),
        "the request has no native outputConfig"
    );
    assert!(
        prepared.tool_config.is_none(),
        "the request has a toolConfig; it must use no forced tool"
    );

    let turn = run_turn(&model, request, "json schema turn").await;
    assert_turn_ok(&turn, "json schema turn");
    let text: String = turn
        .items
        .iter()
        .flat_map(|item| match item {
            Item::AssistantMessage { content, .. } => content.as_slice(),
            _ => &[],
        })
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        serde_json::from_str::<serde_json::Value>(text.trim()).is_ok(),
        "the answer text (length {}) is not JSON",
        text.len()
    );
}

/// Every case of the `schemars` corpus must pass the real API as a closed
/// schema. The value must be accepted by S' and by `relax(S)`, and must
/// deserialize into the Rust type. The check uses `relax(S)`, not S: the model
/// can break a limit that the transform removed (difference 1), and the API
/// does not enforce the removed limit.
///
/// Run: `BEDROCK_MODEL_ID=global.anthropic.claude-sonnet-5-5 cargo test -p
/// paigasus-helikon-providers-bedrock --lib live_native_corpus -- --ignored
/// --nocapture`. The model keeps its default policy and must take the native
/// path by the static rule. The learned path is the subject of
/// `live_rule_b_learns_native_output_after_rejection`. Keep this loop in step
/// with `live_native_corpus` of the Anthropic crate.
#[tokio::test]
#[ignore]
async fn live_native_corpus() {
    use crate::policy::OutputPath;
    use crate::translate::native_schema::corpus::corpus;
    use crate::translate::native_schema::equiv::relax;
    use crate::translate::native_schema::native_output_schema;

    let id = match std::env::var("BEDROCK_MODEL_ID") {
        Ok(v) if !v.is_empty() => v,
        _ => {
            eprintln!("skipped: set BEDROCK_MODEL_ID");
            return;
        }
    };
    let family = crate::ModelFamily::from_model_id(&id);
    if family != crate::ModelFamily::Anthropic {
        eprintln!("skipped: {id} is not an Anthropic model");
        return;
    }
    let model = BedrockModel::from_env(&id).await.expect("from_env");
    assert_eq!(
        model.policy.path(),
        OutputPath::Native,
        "the default policy of {id} must take the native path by the static rule"
    );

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
        request.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "corpus_case".into(),
            schema: case.schema.clone(),
            strict: false,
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
