//! Live integration tests against the real Amazon Bedrock Converse API.
//!
//! All tests are `#[ignore]` so they don't run in CI.
//! Activate locally with:
//! ```sh
//! BEDROCK_MODEL_ID=global.anthropic.claude-sonnet-5-5 \
//! AWS_DEFAULT_REGION=us-east-1 \
//! cargo test -p paigasus-helikon-providers-bedrock -- --ignored
//! ```
//!
//! ## Native structured-output tests (SMA-839)
//!
//! The `native_output_*` tests and `live_typed_memory_native_structured_after_round`
//! need `BEDROCK_MODEL_ID` to be Claude Sonnet 5.5 or Claude Opus 5.5. Other
//! models use the forced-tool path, so these tests skip with a message.
//!
//! Run only these against Claude Sonnet 5.5 with the dev profile:
//! ```sh
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=us-east-1 \
//! BEDROCK_MODEL_ID=global.anthropic.claude-sonnet-5-5 \
//! cargo test -p paigasus-helikon-providers-bedrock native_output_schemars_style_schema \
//!   -- --ignored --nocapture
//! # also: structured_output_finalizing_turn_after_tool_round
//! # and, in the lib target: live_rule_b_learns_native_output_after_rejection
//! ```
//!
//! Run only the internally tagged enum test (SMA-848):
//! ```sh
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=us-east-1 \
//! BEDROCK_MODEL_ID=global.anthropic.claude-sonnet-5-5 \
//! cargo test -p paigasus-helikon-providers-bedrock --test live native_output_internally_tagged_enum \
//!   -- --ignored --nocapture
//! ```
//!
//! Run the closed-schema tests (SMA-848):
//! ```sh
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=us-east-1 \
//! BEDROCK_MODEL_ID=global.anthropic.claude-sonnet-5-5 \
//! cargo test -p paigasus-helikon-providers-bedrock --test live native_output_ \
//!   -- --ignored --nocapture
//! # and, in the lib target: live_native_corpus
//! ```
//!
//! ## Native memory tool (SMA-844)
//!
//! Run only these. Use Sonnet 4.6 (forced-choice path) and Sonnet 5.5 (native path):
//! ```sh
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=us-east-1 \
//! BEDROCK_MODEL_ID=us.anthropic.claude-sonnet-4-6 \
//! cargo test -p paigasus-helikon-providers-bedrock --test live live_typed_memory \
//!   -- --ignored --nocapture
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=us-east-1 \
//! BEDROCK_MODEL_ID=us.anthropic.claude-sonnet-5-5 \
//! cargo test -p paigasus-helikon-providers-bedrock --test live live_typed_memory \
//!   -- --ignored --nocapture
//! ```
//!
//! Three tests (`live_typed_memory_native_structured_after_round`,
//! `live_typed_memory_two_turns` and `nova_1_underscore_tool_round_trip`) run a
//! loop of at most 3 rounds after a tool result. They print one `[live] SMA-946`
//! line with the round count.
//!
//! ## Forced tool call under end_turn (SMA-878)
//!
//! ```sh
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=eu-central-1 \
//! BEDROCK_MODEL_ID=mistral.devstral-2-123b \
//! cargo test -p paigasus-helikon-providers-bedrock --test live forced_tool_call_reports_tool_calls \
//!   -- --ignored --nocapture
//! ```
//!
//! The debug line from `paigasus::bedrock::stream` shows the raw stop value.
//!
//! ## Anchor with tool_choice none (SMA-847)
//!
//! On the native path, the anchor request sends `tool_choice: none`. A model
//! that calls a tool anyway ends as `MalformedOutput`. These tests report that
//! as a failure. Set `BEDROCK_THINKING` to `enabled` or `adaptive` to run them
//! with extended thinking. An empty value counts as unset.
//!
//! ```sh
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=eu-central-1 \
//! BEDROCK_MODEL_ID=eu.anthropic.claude-sonnet-5-5 BEDROCK_THINKING=adaptive \
//! cargo test -p paigasus-helikon-providers-bedrock --test live \
//!   -- --ignored --nocapture \
//!   structured_output_finalizing_turn_after_tool_round \
//!   structured_output_repair_turn_after_tool_round
//! ```
//!
//! ## Full agent run with an output type (SMA-956)
//!
//! An agent that answers in text gets one more, constrained model call. These
//! tests run the whole agent loop. Run them on a model that rejects a prefill:
//!
//! ```sh
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=eu-central-1 \
//! BEDROCK_MODEL_ID=eu.anthropic.claude-sonnet-5-5 \
//! cargo test -p paigasus-helikon-providers-bedrock --test live agent_with_output_type_ \
//!   -- --ignored --nocapture
//! ```
//!
//! ## Resume after an assistant answer (SMA-967)
//!
//! These tests seed a `MemorySession` with a question and an answer. Then they
//! call `TokioRunner::resume` with no new input. The first request ends with
//! the user message "Continue.". Run them on a model that rejects a prefill:
//!
//! ```sh
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=eu-central-1 \
//! BEDROCK_MODEL_ID=eu.anthropic.claude-sonnet-5-5 \
//! cargo test -p paigasus-helikon-providers-bedrock --test live resume_after_assistant_answer_ \
//!   -- --ignored --nocapture
//! ```
//!
//! ## Open tool round with text (SMA-836)
//!
//! A text or mixed assistant message can sit inside an open tool round. These
//! tests send that history. Run them on an Anthropic model and on a Nova model:
//!
//! ```sh
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=us-east-1 \
//! BEDROCK_MODEL_ID=us.anthropic.claude-sonnet-4-6 \
//! cargo test -p paigasus-helikon-providers-bedrock --test live inside_open_round \
//!   -- --ignored --nocapture
//! AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=us-east-1 \
//! BEDROCK_MODEL_ID=us.amazon.nova-lite-v1:0 \
//! cargo test -p paigasus-helikon-providers-bedrock --test live inside_open_round \
//!   -- --ignored --nocapture
//! ```
//!
//! ## Required environment variables
//!
//! | Variable | Description |
//! |---|---|
//! | `BEDROCK_MODEL_ID` | Bedrock model id to test against |
//! | `BEDROCK_THINKING` | Optional. `enabled` or `adaptive`. Unset or empty means off |
//! | `AWS_DEFAULT_REGION` | (or `AWS_REGION`) — AWS region |
//! | AWS credentials | Any standard AWS credential chain value |
//!
//! When any required variable is unset the test prints a loud skip message and
//! returns early (the test passes so CI stays green).

use futures_util::StreamExt;
use paigasus_helikon_core::{
    Agent, AgentEvent, AgentInput, CancellationToken, ContentPart, FinishReason, Item, LlmAgent,
    MemorySession, Model, ModelEvent, ModelRequest, ModelSettings, ModelTurn, ModelTurnAccumulator,
    ProviderToolType, ResponseFormat, RunConfig, RunContext, Runner, Session, SessionEvent,
    TokenUsage, Tool, ToolChoice, ToolContext, ToolDef, ToolError, ToolOutput,
};
use paigasus_helikon_providers_bedrock::{BedrockModel, ExtendedThinking};
use paigasus_helikon_runtime_tokio::TokioRunner;

// ── helpers ───────────────────────────────────────────────────────────────────

fn skip_if_missing_env() -> Option<String> {
    let model_id = match std::env::var("BEDROCK_MODEL_ID") {
        Ok(v) if !v.is_empty() => v,
        _ => {
            eprintln!(
                "[live] BEDROCK_MODEL_ID not set — skipping live Bedrock test. \
                 Set BEDROCK_MODEL_ID, AWS_DEFAULT_REGION, and AWS credentials to run."
            );
            return None;
        }
    };
    Some(model_id)
}

fn user(s: &str) -> Item {
    Item::UserMessage {
        content: vec![ContentPart::Text { text: s.to_owned() }],
    }
}

fn assistant(s: &str) -> Item {
    Item::AssistantMessage {
        content: vec![ContentPart::Text { text: s.to_owned() }],
        agent: None,
    }
}

fn tool_call(call_id: &str, name: &str) -> Item {
    Item::ToolCall {
        call_id: call_id.to_owned(),
        name: name.to_owned(),
        args: serde_json::json!({}),
    }
}

fn tool_result(call_id: &str, text: &str) -> Item {
    Item::ToolResult {
        call_id: call_id.to_owned(),
        content: vec![ContentPart::Text {
            text: text.to_owned(),
        }],
    }
}

fn ping_tool() -> ToolDef {
    ToolDef::new(
        "ping",
        "Ping a host",
        serde_json::json!({"type": "object", "properties": {}}),
    )
}

/// Send `messages` (with optional `tools`) and assert the stream ends with no
/// `Err` event and carries at least one `TokenDelta` or `Finish` event.
async fn send_and_assert_ok(model_id: &str, messages: Vec<Item>, tools: Vec<ToolDef>) {
    let model = BedrockModel::from_env(model_id)
        .await
        .expect("from_env should succeed");

    let mut req = ModelRequest::new();
    req.messages = messages;
    req.tools = tools;
    req.model_settings.max_output_tokens = Some(64);

    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");

    let mut had_error = false;
    let mut saw_output = false;
    while let Some(ev) = s.next().await {
        match ev {
            Ok(ModelEvent::TokenDelta { .. } | ModelEvent::Finish { .. }) => saw_output = true,
            Ok(_) => {}
            Err(e) => {
                eprintln!("[live] stream error: {e:?}");
                had_error = true;
            }
        }
    }
    assert!(!had_error, "stream must complete without error");
    assert!(saw_output, "stream must carry a TokenDelta or Finish event");
}

// ── tests ─────────────────────────────────────────────────────────────────────

/// Smoke test: send a one-turn text request and check the stream completes.
#[tokio::test]
#[ignore]
async fn smoke_text_turn() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    let model = BedrockModel::from_env(&model_id)
        .await
        .expect("from_env should succeed");

    let mut req = ModelRequest::new();
    req.messages = vec![user("Reply with exactly: hello")];
    req.model_settings.max_output_tokens = Some(64);

    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");

    let mut text = String::new();
    while let Some(ev) = s.next().await {
        match ev {
            Ok(ModelEvent::TokenDelta { text: t }) => text.push_str(&t),
            Ok(_) => {}
            Err(e) => panic!("stream error: {e:?}"),
        }
    }
    assert!(
        text.to_lowercase().contains("hello"),
        "expected 'hello' in response, got: {text:?}"
    );
}

/// Exercises the JSON schema rewriter end-to-end with a tagged enum + nested
/// generic schema.  This validates the §4.2 acceptance criterion.
#[tokio::test]
#[ignore]
async fn tool_with_tagged_enum_and_nested_generic() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };

    // Only run this test against Anthropic/Nova models that support tools.
    let family = paigasus_helikon_providers_bedrock::ModelFamily::from_model_id(&model_id);
    let supports_tools = matches!(
        family,
        paigasus_helikon_providers_bedrock::ModelFamily::Anthropic
            | paigasus_helikon_providers_bedrock::ModelFamily::AmazonNova
    );
    if !supports_tools {
        eprintln!("[live] {model_id} does not support tools — skipping tool test");
        return;
    }

    let model = BedrockModel::from_env(&model_id)
        .await
        .expect("from_env should succeed");

    // Schema with a tagged enum (`type` field) and a nested generic container
    // (`data: { type: array, items: { type: string } }`).
    let tool_schema = serde_json::json!({
        "type": "object",
        "properties": {
            "operation": {
                "type": "string",
                "enum": ["deposit", "withdraw", "transfer"],
                "description": "The type of transaction"
            },
            "amount": {
                "type": "number",
                "description": "Transaction amount in USD"
            },
            "tags": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Optional metadata tags"
            }
        },
        "required": ["operation", "amount"]
    });

    let mut req = ModelRequest::new();
    req.messages = vec![user(
        "Record a deposit of $500 with tags [\"savings\", \"monthly\"].",
    )];
    req.tools = vec![ToolDef::new(
        "record_transaction",
        "Record a financial transaction",
        tool_schema,
    )];
    req.model_settings.max_output_tokens = Some(512);

    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");

    let mut had_error = false;
    while let Some(ev) = s.next().await {
        match ev {
            Ok(_) => {}
            Err(e) => {
                eprintln!("[live] stream error: {e:?}");
                had_error = true;
            }
        }
    }
    assert!(!had_error, "stream must complete without a transport error");
}

/// Nova 1 removes leading underscores from top-level argument names. The
/// provider must restore `_id` in structured output on every model.
#[tokio::test]
#[ignore]
async fn nova_1_underscore_structured_output() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };

    let model = BedrockModel::from_env(&model_id)
        .await
        .expect("from_env should succeed");

    let mut req = ModelRequest::new();
    req.messages = vec![user("Record id abc-1 and name Bob.")];
    req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "Record".to_owned(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "_id": { "type": "string" },
                "name": { "type": "string" }
            },
            "required": ["_id", "name"]
        }),
        strict: false,
    });
    req.model_settings.max_output_tokens = Some(256);

    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");

    let mut text = String::new();
    let mut finish = None;
    while let Some(ev) = s.next().await {
        match ev.expect("stream must complete without error") {
            ModelEvent::TokenDelta { text: t } => text.push_str(&t),
            ModelEvent::Finish { reason } => finish = Some(reason),
            _ => {}
        }
    }
    eprintln!("[live] structured output: text={text:?} finish={finish:?}");
    let parsed: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("structured output must be JSON ({e}); got: {text}"));
    assert_eq!(
        parsed.get("_id").and_then(|v| v.as_str()),
        Some("abc-1"),
        "structured output must keep `_id`: {text}"
    );
    assert!(
        parsed.get("id").is_none(),
        "structured output must not contain `id`: {text}"
    );
    assert_eq!(finish, Some(FinishReason::Stop));
}

/// Structured-output synthesis test: send a JSON schema request and verify the
/// stream completes without errors and emits valid JSON tokens.
#[tokio::test]
#[ignore]
async fn structured_output_synthesis() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };

    // Only run against Anthropic/Nova models that support structured-output synthesis.
    let family = paigasus_helikon_providers_bedrock::ModelFamily::from_model_id(&model_id);
    let supports_so = matches!(
        family,
        paigasus_helikon_providers_bedrock::ModelFamily::Anthropic
            | paigasus_helikon_providers_bedrock::ModelFamily::AmazonNova
            | paigasus_helikon_providers_bedrock::ModelFamily::Mistral
    );
    if !supports_so {
        eprintln!("[live] {model_id} does not support structured output — skipping");
        return;
    }

    let model = BedrockModel::from_env(&model_id)
        .await
        .expect("from_env should succeed");

    let mut req = ModelRequest::new();
    req.messages = vec![user("Give a transaction: deposit of 100 USD.")];
    req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "Transaction".to_owned(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "operation": { "type": "string" },
                "amount": { "type": "number" }
            },
            "required": ["operation", "amount"]
        }),
        strict: false,
    });
    req.model_settings.max_output_tokens = Some(256);

    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");

    let mut text = String::new();
    let mut had_error = false;
    while let Some(ev) = s.next().await {
        match ev {
            Ok(ModelEvent::TokenDelta { text: t }) => text.push_str(&t),
            Ok(_) => {}
            Err(e) => {
                eprintln!("[live] stream error: {e:?}");
                had_error = true;
            }
        }
    }
    assert!(!had_error, "stream must complete without error");
    // The synthesized output should be parseable JSON.
    let parsed: serde_json::Value =
        serde_json::from_str(&text).expect("structured output must be valid JSON");
    assert!(
        parsed["operation"].is_string(),
        "expected 'operation' string in response"
    );
}

/// Send `req`, collect the text deltas, assert no stream error, parse as JSON.
async fn collect_json(model_id: &str, req: ModelRequest) -> serde_json::Value {
    collect_json_max(model_id, req, 256).await
}

/// Like `collect_json`, with the output token limit `max_tokens`.
async fn collect_json_max(
    model_id: &str,
    mut req: ModelRequest,
    max_tokens: u32,
) -> serde_json::Value {
    req.model_settings.max_output_tokens = Some(max_tokens);
    let model = BedrockModel::from_env(model_id)
        .await
        .expect("from_env should succeed");
    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");
    let mut text = String::new();
    let mut had_error = false;
    while let Some(ev) = s.next().await {
        match ev {
            Ok(ModelEvent::TokenDelta { text: t }) => text.push_str(&t),
            Ok(_) => {}
            Err(e) => {
                eprintln!("[live] stream error: {e:?}");
                had_error = true;
            }
        }
    }
    assert!(!had_error, "stream must complete without error");
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("output must be valid JSON ({e}); got: {text}"))
}

fn is_anthropic(model_id: &str) -> bool {
    matches!(
        paigasus_helikon_providers_bedrock::ModelFamily::from_model_id(model_id),
        paigasus_helikon_providers_bedrock::ModelFamily::Anthropic
    )
}

/// Returns `true` when the model uses the native output path with thinking off.
///
/// This mirrors `rejects_forced_tool_choice` in `src/family.rs`. Keep the two in
/// step. That function is `pub(crate)`, so this test file cannot call it. The
/// model must be in the Anthropic family. The resource part of the ID must
/// contain `claude-sonnet-5-5` or `claude-opus-5-5`. An ARN uses the part after
/// the last `/`. The match ignores case.
fn uses_native_path_without_thinking(model_id: &str) -> bool {
    if paigasus_helikon_providers_bedrock::ModelFamily::from_model_id(model_id)
        != paigasus_helikon_providers_bedrock::ModelFamily::Anthropic
    {
        return false;
    }
    let lowered = model_id.to_ascii_lowercase();
    let resource = if lowered.starts_with("arn:") {
        match lowered.rsplit_once('/') {
            Some((_, resource)) => resource,
            None => return false,
        }
    } else {
        lowered.as_str()
    };
    resource.contains("claude-sonnet-5-5") || resource.contains("claude-opus-5-5")
}

/// The gate helper must give the same answers as `rejects_forced_tool_choice`.
#[test]
fn native_gate_matches_static_list() {
    for id in [
        "global.anthropic.claude-sonnet-5-5",
        "us.anthropic.claude-opus-5-5",
        "arn:aws:bedrock:us-east-1:123456789012:inference-profile/global.anthropic.claude-sonnet-5-5",
    ] {
        assert!(uses_native_path_without_thinking(id), "id={id}");
    }
    for id in [
        "anthropic.claude-haiku-4-5-20251001-v1:0",
        "us.anthropic.claude-sonnet-4-6",
        "mistral.devstral-2-123b",
    ] {
        assert!(!uses_native_path_without_thinking(id), "id={id}");
    }
}

/// A schemars-style schema (`format`, `minimum`, `$defs`, `anyOf`, `oneOf`
/// with `const`) must work on the native output path.
#[tokio::test]
#[ignore]
async fn native_output_schemars_style_schema() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !uses_native_path_without_thinking(&model_id) {
        eprintln!(
            "[live] {model_id} uses the forced-tool path, so this test would not exercise the native path. Only Claude Sonnet 5.5 and Claude Opus 5.5 run it. Skipping."
        );
        return;
    }
    let mut req = ModelRequest::new();
    req.messages = vec![user("Give a transaction: deposit of 100 USD.")];
    req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "Transaction".to_owned(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "count": {"type": "integer", "format": "uint32", "minimum": 0},
                "money": {
                    "type": "object",
                    "properties": {
                        "amount": {"type": "number"},
                        "currency": {"type": "string"}
                    },
                    "required": ["amount", "currency"]
                },
                "kind": {"anyOf": [{"$ref": "#/$defs/Kind"}, {"type": "null"}]}
            },
            "required": ["count", "money", "kind"],
            "$defs": {
                "Kind": {"oneOf": [
                    {"type": "string", "const": "deposit"},
                    {"type": "string", "const": "withdrawal"}
                ]}
            }
        }),
        strict: false,
    });
    let v = collect_json(&model_id, req).await;
    assert!(v["money"]["amount"].is_number(), "money.amount: {v}");
    assert!(
        v["count"].is_u64(),
        "count must be a non-negative integer: {v}"
    );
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

/// The `schemars` schema of an internally tagged enum must work on the native
/// output path and come back as a value of the enum.
#[tokio::test]
#[ignore]
async fn native_output_internally_tagged_enum() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !uses_native_path_without_thinking(&model_id) {
        eprintln!(
            "[live] {model_id} uses the forced-tool path, so this test would not exercise the native path. Only Claude Sonnet 5.5 and Claude Opus 5.5 run it. Skipping."
        );
        return;
    }
    let mut req = ModelRequest::new();
    req.messages = vec![user("Record a deposit of 100 USD as a ledger entry.")];
    req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "LedgerEntry".to_owned(),
        schema: serde_json::to_value(schemars::schema_for!(LedgerEntry))
            .expect("the schema serializes"),
        strict: false,
    });
    let v = collect_json(&model_id, req).await;
    let parsed: LedgerEntry = serde_json::from_value(v.clone())
        .unwrap_or_else(|e| panic!("the output must deserialize into LedgerEntry ({e}): {v}"));
    match parsed {
        LedgerEntry::Deposit(money) => {
            assert!(!money.currency.is_empty(), "the currency is empty: {v}");
            let _ = money.amount;
        }
        LedgerEntry::Transfer { from, to, amount } => {
            panic!("expected a deposit, got a transfer from {from} to {to} of {amount}: {v}")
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

/// A flattened struct and a flattened internally tagged enum must work on the
/// native output path as a closed schema.
#[tokio::test]
#[ignore]
async fn native_output_flattened_struct_and_enum() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !uses_native_path_without_thinking(&model_id) {
        eprintln!(
            "[live] {model_id} uses the forced-tool path, so this test would not exercise the native path. Only Claude Sonnet 5.5 and Claude Opus 5.5 run it. Skipping."
        );
        return;
    }
    let mut req = ModelRequest::new();
    req.messages = vec![user(
        "Record entry e1 with the note \"rent\" as a deposit of 100.",
    )];
    req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "FlatEntry".to_owned(),
        schema: serde_json::to_value(schemars::schema_for!(FlatEntry))
            .expect("the schema serializes"),
        strict: false,
    });
    let v = collect_json_max(&model_id, req, 2000).await;
    let parsed: FlatEntry = serde_json::from_value(v.clone())
        .unwrap_or_else(|e| panic!("the output must deserialize into FlatEntry ({e}): {v}"));
    assert!(!parsed.id.is_empty(), "the id is empty: {v}");
    assert!(!parsed.detail.note.is_empty(), "the note is empty: {v}");
    let _ = parsed.detail.count;
    match parsed.entry {
        FlatKind::Deposit { amount } => {
            let _ = amount;
        }
        FlatKind::Withdrawal { amount, reason } => {
            panic!("expected a deposit, got a withdrawal of {amount} ({reason}): {v}")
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

/// An adjacently and an externally tagged enum must work on the native output
/// path and come back as values.
#[tokio::test]
#[ignore]
async fn native_output_adjacently_and_externally_tagged() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !uses_native_path_without_thinking(&model_id) {
        eprintln!(
            "[live] {model_id} uses the forced-tool path, so this test would not exercise the native path. Only Claude Sonnet 5.5 and Claude Opus 5.5 run it. Skipping."
        );
        return;
    }
    let mut req = ModelRequest::new();
    req.messages = vec![user(
        "Give the adjacent value as the number 7 and the external value as a debit of 12.5.",
    )];
    req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "TaggedPair".to_owned(),
        schema: serde_json::to_value(schemars::schema_for!(TaggedPair))
            .expect("the schema serializes"),
        strict: false,
    });
    let v = collect_json_max(&model_id, req, 2000).await;
    let parsed: TaggedPair = serde_json::from_value(v.clone())
        .unwrap_or_else(|e| panic!("the output must deserialize into TaggedPair ({e}): {v}"));
    assert!(
        matches!(parsed.adjacent, Adjacent::Number(7)),
        "expected the adjacent number 7: {v}"
    );
    match parsed.external {
        External::Debit { amount } => assert!(
            (amount - 12.5).abs() < 1e-9,
            "expected a debit of 12.5: {v}"
        ),
        External::Credit => panic!("expected a debit, got a credit: {v}"),
    }
}

/// The extended thinking setting from `BEDROCK_THINKING`.
///
/// Unset or empty gives `Disabled`. `enabled` gives a budget of 1024 tokens.
/// `adaptive` gives `Adaptive`. Any other value panics.
fn thinking_from_env() -> ExtendedThinking {
    match std::env::var("BEDROCK_THINKING").as_deref() {
        Err(_) | Ok("") => ExtendedThinking::Disabled,
        Ok("enabled") => ExtendedThinking::Enabled {
            budget_tokens: 1024,
        },
        Ok("adaptive") => ExtendedThinking::Adaptive,
        Ok(other) => panic!("BEDROCK_THINKING must be enabled or adaptive, got {other:?}"),
    }
}

/// Build a model with the SDK config from the environment and the thinking
/// setting from `BEDROCK_THINKING`.
///
/// This does what `BedrockModel::from_env` does, plus `extended_thinking`.
async fn live_model(model_id: &str) -> BedrockModel {
    let cfg = aws_config::defaults(aws_config::BehaviorVersion::v2026_12_14())
        .load()
        .await;
    BedrockModel::converse(model_id)
        .sdk_config(&cfg)
        .extended_thinking(thinking_from_env())
        .build()
        .expect("build should succeed")
}

/// Send `messages` with the `Balance` schema and no tools. Assert that the
/// stream has no error and that the last finish reason is `Stop`. Return the
/// text as JSON.
async fn collect_balance(model_id: &str, messages: Vec<Item>) -> serde_json::Value {
    let mut req = ModelRequest::new();
    req.messages = messages;
    req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "Balance".to_owned(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "amount": {"type": "number"},
                "currency": {"type": "string"}
            },
            "required": ["amount", "currency"]
        }),
        strict: false,
    });
    let max_tokens = if thinking_from_env() == ExtendedThinking::Disabled {
        512
    } else {
        4096
    };
    req.model_settings.max_output_tokens = Some(max_tokens);
    let model = live_model(model_id).await;
    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");
    let mut text = String::new();
    let mut had_error = false;
    let mut finish = None;
    while let Some(ev) = s.next().await {
        match ev {
            Ok(ModelEvent::TokenDelta { text: t }) => text.push_str(&t),
            Ok(ModelEvent::Finish { reason, .. }) => finish = Some(reason),
            Ok(_) => {}
            Err(e) => {
                eprintln!("[live] stream error: {e:?}");
                had_error = true;
            }
        }
    }
    assert!(!had_error, "stream must complete without error");
    assert!(
        matches!(finish, Some(FinishReason::Stop)),
        "an anchor call ends as MalformedOutput: {finish:?}"
    );
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("output must be valid JSON ({e}); got: {text}"))
}

/// Assert the balance is 1234.56 USD.
fn assert_balance(v: &serde_json::Value) {
    let amount = v["amount"]
        .as_f64()
        .unwrap_or_else(|| panic!("amount must be a number: {v}"));
    assert!((amount - 1234.56).abs() < 1e-9, "amount: {v}");
    assert_eq!(v["currency"], "USD", "currency: {v}");
}

/// A finalizing turn after a tool round, with no tools in the request, must
/// return JSON that matches the schema. On the native path the request sends
/// `tool_choice: none`. An anchor call ends as `MalformedOutput`, and this test
/// reports that as a failure.
#[tokio::test]
#[ignore]
async fn structured_output_finalizing_turn_after_tool_round() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !is_anthropic(&model_id) {
        eprintln!("[live] {model_id} is not an Anthropic model — skipping");
        return;
    }
    let v = collect_balance(
        &model_id,
        vec![
            user("What is my balance?"),
            tool_call("tu_1", "get_balance"),
            tool_result("tu_1", "1234.56 USD"),
            user("Report the balance."),
        ],
    )
    .await;
    assert_balance(&v);
}

/// A repair turn after a tool round must return JSON that matches the schema.
/// The last user message reports a schema error and asks for a corrected value.
#[tokio::test]
#[ignore]
async fn structured_output_repair_turn_after_tool_round() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !(uses_native_path_without_thinking(&model_id)
        || (is_anthropic(&model_id) && thinking_from_env() != ExtendedThinking::Disabled))
    {
        eprintln!("[live] {model_id} does not take the native path — skipping");
        return;
    }
    const REPAIR: &str = "Your previous response did not match the required `Balance` schema. Errors: \"amount\" is a required property. Reply with ONLY a JSON value matching the schema — no prose, no code fences.";
    let v = collect_balance(
        &model_id,
        vec![
            user("What is my balance?"),
            tool_call("tu_1", "get_balance"),
            tool_result("tu_1", "1234.56 USD"),
            assistant("Your balance is 1234.56 USD."),
            user(REPAIR),
        ],
    )
    .await;
    assert_balance(&v);
}

/// The typed final output of the agent tests (SMA-956).
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct AccountBalance {
    amount: f64,
    currency: String,
}

/// A tool that always returns the same balance.
struct BalanceTool {
    schema: serde_json::Value,
}

#[async_trait::async_trait]
impl Tool<()> for BalanceTool {
    fn name(&self) -> &str {
        "get_balance"
    }
    fn description(&self) -> &str {
        "Get the current balance of the user's checking account"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new(serde_json::json!("1234.56 USD")))
    }
}

/// Run an agent with a tool and an output type. Assert that the finalizing
/// turn ran, that no repair was necessary, and that the output is 1234.56 USD.
/// Return the number of tool results.
async fn run_balance_agent(model_id: &str, prompt: &str) -> usize {
    let max_tokens = if thinking_from_env() == ExtendedThinking::Disabled {
        512
    } else {
        4096
    };
    let mut settings = ModelSettings::new();
    settings.max_output_tokens = Some(max_tokens);
    let agent = LlmAgent::builder::<()>()
        .name("balance")
        .model(live_model(model_id).await)
        .instructions("You answer questions about a bank account.")
        .model_settings(settings)
        .tool(BalanceTool {
            schema: serde_json::json!({"type": "object", "properties": {}}),
        })
        .output_type::<AccountBalance>()
        .build();
    let events: Vec<AgentEvent> = agent
        .run(
            RunContext::ephemeral(()),
            AgentInput::from_user_text(prompt),
        )
        .await
        .expect("run starts")
        .collect()
        .await;
    let mut tool_results = 0;
    let mut turns = 0;
    let mut texts: Vec<String> = Vec::new();
    // The parts of every text answer, in order.
    let mut answers: Vec<Vec<ContentPart>> = Vec::new();
    for ev in &events {
        match ev {
            AgentEvent::RunFailed { error } => panic!("{model_id}: the run failed: {error}"),
            AgentEvent::RepairStarted { .. } => {
                panic!("{model_id}: the finalizing turn needed a repair: {texts:?}")
            }
            AgentEvent::TurnStarted { .. } => turns += 1,
            AgentEvent::ToolOutputItem { .. } => tool_results += 1,
            AgentEvent::MessageOutput {
                item: Item::AssistantMessage { content, .. },
            } => {
                answers.push(content.clone());
                texts.push(
                    content
                        .iter()
                        .filter_map(|p| match p {
                            ContentPart::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect(),
                );
            }
            _ => {}
        }
    }
    // The text answer is the message before the finalizing output.
    let reasoning = answers.len() >= 2
        && answers[answers.len() - 2].iter().any(|p| {
            matches!(
                p,
                ContentPart::ProviderData { .. } | ContentPart::Reasoning { .. }
            )
        });
    eprintln!(
        "[live] SMA-956 {model_id}: turns={turns} tool_results={tool_results} \
         reasoning={reasoning} {texts:?}"
    );
    assert!(turns >= 2, "the finalizing turn must run after a text turn");
    let last = texts.last().expect("a final message");
    let balance: AccountBalance = serde_json::from_str(last)
        .unwrap_or_else(|e| panic!("output must be valid JSON ({e}); got: {last}"));
    assert!((balance.amount - 1234.56).abs() < 1e-9, "{balance:?}");
    assert_eq!(balance.currency, "USD");
    tool_results
}

/// SMA-956: the finalizing turn of a full agent run works after a tool round.
#[tokio::test]
#[ignore]
async fn agent_with_output_type_after_tool_round() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    let results = run_balance_agent(&model_id, "What is my checking account balance?").await;
    assert!(results >= 1, "the model must call get_balance");
}

/// SMA-956: the finalizing turn of a full agent run works when the model
/// answers with no tool round.
#[tokio::test]
#[ignore]
async fn agent_with_output_type_without_tool_round() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    let prompt = if thinking_from_env() == ExtendedThinking::Disabled {
        "My statement shows a balance of 1234.56 USD. Do not call a tool. \
         State the balance in one sentence."
    } else {
        "My account opened with 1000.00 USD. Then these bookings came in: \
         +410.10, -87.54, -88.00. Do not call a tool. What is the balance now? \
         Think step by step, then answer in one sentence."
    };
    let results = run_balance_agent(&model_id, prompt).await;
    assert_eq!(results, 0, "the model must not call a tool");
}

/// Seed a session with a question and an answer. Run the balance agent with
/// `TokioRunner::resume`. The first request ends with "Continue.". Assert
/// that the run works, that no repair starts and that the answer is right.
async fn run_resume_after_answer(model_id: &str, with_output_type: bool) {
    let max_tokens = if thinking_from_env() == ExtendedThinking::Disabled {
        512
    } else {
        4096
    };
    let mut settings = ModelSettings::new();
    settings.max_output_tokens = Some(max_tokens);
    let builder = LlmAgent::builder::<()>()
        .name("balance")
        .model(live_model(model_id).await)
        .instructions("You answer questions about a bank account.")
        .model_settings(settings)
        .tool(BalanceTool {
            schema: serde_json::json!({"type": "object", "properties": {}}),
        });
    let agent: Box<dyn Agent<()>> = if with_output_type {
        Box::new(builder.output_type::<AccountBalance>().build())
    } else {
        Box::new(builder.build())
    };
    let session: std::sync::Arc<dyn Session> = std::sync::Arc::new(MemorySession::new());
    let text = |s: &str| vec![ContentPart::Text { text: s.into() }];
    session
        .append(&[
            SessionEvent::user_message(text("What is my checking account balance?")),
            // A failed finalizing call leaves this shape: a tool round, then
            // the text answer. Without the tool round, Opus 5.5 says that it
            // made up the number and can refuse the JSON. Mistral needs a call
            // id of 9 letters or digits.
            SessionEvent::tool_called("seed12345", "get_balance", serde_json::json!({})),
            SessionEvent::tool_returned("seed12345", text("1234.56 USD")),
            SessionEvent::assistant_message(
                text("Your checking account balance is 1234.56 USD."),
                "balance",
            ),
        ])
        .await
        .expect("seed the session");
    let result = TokioRunner
        .resume(
            agent.as_ref(),
            RunContext::ephemeral(()).with_session(session),
            RunConfig::default(),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[live] SMA-967 {model_id}: error: {e:?}");
            panic!("{model_id}: resume failed: {e:?}");
        }
    };
    for ev in &result.events {
        match ev {
            AgentEvent::RunFailed { error } => {
                eprintln!("[live] SMA-967 {model_id}: error: {error}");
                panic!("{model_id}: the run failed: {error}");
            }
            AgentEvent::RepairStarted { .. } => {
                panic!("{model_id}: the finalizing turn needed a repair")
            }
            _ => {}
        }
    }
    let out = &result.final_output;
    if with_output_type {
        let balance: AccountBalance = serde_json::from_str(out)
            .unwrap_or_else(|e| panic!("output must be valid JSON ({e}); got: {out}"));
        assert!((balance.amount - 1234.56).abs() < 1e-9, "{balance:?}");
        assert_eq!(balance.currency, "USD");
    } else {
        assert!(!out.trim().is_empty(), "the final text must not be empty");
    }
    eprintln!("[live] SMA-967 {model_id}: ok {out:?}");
}

/// SMA-967: a resume after an assistant answer works with an output type.
#[tokio::test]
#[ignore]
async fn resume_after_assistant_answer_with_output_type() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    run_resume_after_answer(&model_id, true).await;
}

/// SMA-967: a resume after an assistant answer works without an output type.
#[tokio::test]
#[ignore]
async fn resume_after_assistant_answer_without_output_type() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    run_resume_after_answer(&model_id, false).await;
}

/// Spec case (a): a blank user turn after a tool result must be dropped, not
/// sent as an empty text block.
#[tokio::test]
#[ignore]
async fn blank_user_after_tool_result_is_dropped() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    send_and_assert_ok(
        &model_id,
        vec![
            user("Ping the host."),
            Item::AssistantMessage {
                content: vec![ContentPart::ToolUse {
                    call_id: "tu_1".to_owned(),
                    name: "ping".to_owned(),
                    args: serde_json::json!({}),
                }],
                agent: None,
            },
            tool_result("tu_1", "pong"),
            user(""),
        ],
        vec![ping_tool()],
    )
    .await;
}

/// Spec case (b): a replayed blank user turn between real turns is dropped.
#[tokio::test]
#[ignore]
async fn replayed_blank_user_is_dropped() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    send_and_assert_ok(
        &model_id,
        vec![
            user("Name a color."),
            assistant("Blue."),
            user(""),
            user("Name another."),
        ],
        vec![],
    )
    .await;
}

/// Spec case (c): a whitespace-only assistant turn before a tool round is
/// dropped without reordering the tool round.
#[tokio::test]
#[ignore]
async fn whitespace_assistant_before_tool_round_keeps_order() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    send_and_assert_ok(
        &model_id,
        vec![
            user("Ping the host."),
            assistant("  "),
            tool_call("tu_1", "ping"),
            tool_result("tu_1", "pong"),
            assistant("The host answered."),
            user("Thanks. Say bye."),
        ],
        vec![ping_tool()],
    )
    .await;
}

/// Build a history with two parallel calls and `middle` between the results.
fn open_round_history(middle: Item) -> Vec<Item> {
    let tool_use = |id: &str| ContentPart::ToolUse {
        call_id: id.to_owned(),
        name: "ping".to_owned(),
        args: serde_json::json!({}),
    };
    vec![
        user("Ping three hosts."),
        Item::AssistantMessage {
            content: vec![tool_use("tu_1"), tool_use("tu_2")],
            agent: None,
        },
        tool_result("tu_1", "pong"),
        middle,
        tool_result("tu_2", "pong"),
    ]
}

/// SMA-836: a mixed text and tool-use message joins an open tool round.
#[tokio::test]
#[ignore]
async fn mixed_assistant_inside_open_round_is_accepted() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    let mut msgs = open_round_history(Item::AssistantMessage {
        content: vec![
            ContentPart::Text {
                text: "One more.".to_owned(),
            },
            ContentPart::ToolUse {
                call_id: "tu_3".to_owned(),
                name: "ping".to_owned(),
                args: serde_json::json!({}),
            },
        ],
        agent: None,
    });
    msgs.push(tool_result("tu_3", "pong"));
    msgs.push(assistant("done"));
    msgs.push(user("Reply ok."));
    send_and_assert_ok(&model_id, msgs, vec![ping_tool()]).await;
}

/// SMA-836: a text-only assistant message joins an open tool round.
#[tokio::test]
#[ignore]
async fn text_only_assistant_inside_open_round_is_accepted() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    let mut msgs = open_round_history(assistant("Waiting for the second host."));
    msgs.push(assistant("done"));
    msgs.push(user("Reply ok."));
    send_and_assert_ok(&model_id, msgs, vec![ping_tool()]).await;
}

/// Spec case (d): an assistant-first conversation is sent without a
/// placeholder user turn. Only Anthropic Claude models accept this.
#[tokio::test]
#[ignore]
async fn assistant_first_is_sent_without_placeholder() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !model_id.contains("anthropic.claude") {
        eprintln!(
            "[live] SKIPPING assistant_first_is_sent_without_placeholder: \
             {model_id} is not an anthropic.claude model"
        );
        return;
    }
    send_and_assert_ok(
        &model_id,
        vec![assistant("Hello."), user("Say hi.")],
        vec![],
    )
    .await;
}

/// Spec case (e): a whitespace-only system item produces no system block.
#[tokio::test]
#[ignore]
async fn whitespace_only_system_is_absent() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    send_and_assert_ok(
        &model_id,
        vec![
            Item::System {
                content: vec![ContentPart::Text {
                    text: "  \n".to_owned(),
                }],
            },
            user("Say hi."),
        ],
        vec![],
    )
    .await;
}

// ── tool_choice None after a tool round (SMA-833) ─────────────────────────────

/// Send a request with a tool history and `ToolChoice::None`. Assert that the
/// stream has no error, no tool call and no `ToolCalls` finish. Return the text.
async fn tool_choice_none_round(model_id: &str, final_user_turn: &str) -> String {
    let model = BedrockModel::from_env(model_id)
        .await
        .expect("from_env should succeed");

    let mut req = ModelRequest::new();
    req.messages = vec![
        user("What is the weather in Paris? Use the tool."),
        Item::AssistantMessage {
            content: vec![ContentPart::ToolUse {
                call_id: "t1".to_owned(),
                name: "get_weather".to_owned(),
                args: serde_json::json!({"city": "Paris"}),
            }],
            agent: None,
        },
        tool_result("t1", "18 C, sunny"),
        user(final_user_turn),
    ];
    req.tools = vec![ToolDef::new(
        "get_weather",
        "Get the weather for a city",
        serde_json::json!({
            "type": "object",
            "properties": {"city": {"type": "string"}},
            "required": ["city"]
        }),
    )];
    req.model_settings.tool_choice = Some(ToolChoice::None);
    req.model_settings.max_output_tokens = Some(1024);

    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");

    let mut text = String::new();
    let mut errors = Vec::new();
    let mut tool_deltas = 0usize;
    let mut finish = None;
    while let Some(ev) = s.next().await {
        match ev {
            Ok(ModelEvent::TokenDelta { text: t, .. }) => text.push_str(&t),
            Ok(ModelEvent::ToolCallDelta { .. }) => tool_deltas += 1,
            Ok(ModelEvent::Finish { reason }) => finish = Some(reason),
            Ok(_) => {}
            Err(e) => errors.push(format!("{e:?}")),
        }
    }
    eprintln!("[live] text={text:?} finish={finish:?}");
    assert!(errors.is_empty(), "stream must not fail: {errors:?}");
    assert_eq!(tool_deltas, 0, "the model must not call a tool");
    assert!(finish.is_some(), "stream must end with a Finish event");
    assert_ne!(
        finish,
        Some(FinishReason::ToolCalls),
        "finish reason must not be ToolCalls"
    );
    text
}

/// `ToolChoice::None` after a tool round: the model answers in text.
#[tokio::test]
#[ignore]
async fn tool_choice_none_after_tool_round_answers_in_text() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    let text =
        tool_choice_none_round(&model_id, "Summarize the weather result in one sentence.").await;
    assert!(!text.trim().is_empty(), "the answer text must not be empty");
}

/// `ToolChoice::None` after a tool round: a request for a new tool call makes
/// no tool call. Empty text is allowed.
#[tokio::test]
#[ignore]
async fn tool_choice_none_after_tool_round_makes_no_tool_call() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    tool_choice_none_round(
        &model_id,
        "Now also check the weather in Berlin, then answer.",
    )
    .await;
}

// ── native memory tool (SMA-844) ──────────────────────────────────────────────

const MEMORY_PROMPT: &str = "Before you answer, look in your memory directory for earlier notes. \
Then tell me the capital of France.";

fn memory_tool() -> ToolDef {
    ToolDef::new(
        "memory",
        "Memory directory tool.",
        serde_json::json!({
            "type": "object",
            "properties": {"command": {"type": "string"}, "path": {"type": "string"}},
            "required": ["command"]
        }),
    )
    .with_provider_types(vec![ProviderToolType::new("anthropic", "memory_20250818")])
}

/// Turn-2 history of spec section 3: the user message, a `memory` call and its result.
fn memory_round() -> Vec<Item> {
    vec![
        user(MEMORY_PROMPT),
        Item::ToolCall {
            call_id: "tu_mem".to_owned(),
            name: "memory".to_owned(),
            args: serde_json::json!({"command": "view", "path": "/memories"}),
        },
        tool_result("tu_mem", "Directory: /memories\n(empty)"),
    ]
}

fn capital_format() -> ResponseFormat {
    ResponseFormat::JsonSchema {
        name: "Capital".to_owned(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {"capital": {"type": "string"}},
            "required": ["capital"]
        }),
        strict: false,
    }
}

/// Collect text, tool-call names and the finish reason. Panic on an `Err`.
async fn collect(
    model_id: &str,
    mut req: ModelRequest,
) -> (String, Vec<String>, Option<FinishReason>) {
    req.model_settings.max_output_tokens = Some(1024);
    let model = BedrockModel::from_env(model_id)
        .await
        .expect("from_env should succeed");
    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");
    let mut text = String::new();
    let mut names = Vec::new();
    let mut finish = None;
    while let Some(ev) = s.next().await {
        match ev.unwrap_or_else(|e| panic!("stream error: {e:?}")) {
            ModelEvent::TokenDelta { text: t, .. } => text.push_str(&t),
            ModelEvent::ToolCallDelta { name: Some(n), .. } => names.push(n),
            ModelEvent::Finish { reason } => finish = Some(reason),
            _ => {}
        }
    }
    eprintln!("[live] text={text:?} tools={names:?} finish={finish:?}");
    (text, names, finish)
}

fn memory_request(messages: Vec<Item>) -> ModelRequest {
    let mut req = ModelRequest::new();
    req.messages = messages;
    req.tools = vec![memory_tool()];
    req
}

// ── bounded tool loop (SMA-946) ───────────────────────────────────────────────

/// What a bounded tool loop does after one turn.
#[derive(Debug, PartialEq)]
enum Step {
    /// Run each call `(call_id, name, args)` and send the next round.
    Continue(Vec<(String, String, serde_json::Value)>),
    /// The final answer: the text of the turn.
    Done(String),
}

/// The text parts of the `AssistantMessage` items of `turn`, joined.
fn turn_text(turn: &ModelTurn) -> String {
    let mut text = String::new();
    for item in &turn.items {
        if let Item::AssistantMessage { content, .. } = item {
            for part in content {
                if let ContentPart::Text { text: t } = part {
                    text.push_str(t);
                }
            }
        }
    }
    text
}

/// The log label of a call. It is `name:command` when `args["command"]` is a
/// string. Otherwise it is `name`.
fn call_label(name: &str, args: &serde_json::Value) -> String {
    match args.get("command").and_then(|c| c.as_str()) {
        Some(command) => format!("{name}:{command}"),
        None => name.to_owned(),
    }
}

/// Check one turn of a bounded tool loop. Panic on a turn that the loop
/// must not accept. `round` counts from 1.
fn classify_turn(
    label: &str,
    round: usize,
    max_rounds: usize,
    allowed: &[&str],
    turn: &ModelTurn,
) -> Step {
    let calls: Vec<(String, String, serde_json::Value)> = turn
        .items
        .iter()
        .filter_map(|item| match item {
            Item::ToolCall {
                call_id,
                name,
                args,
            } => Some((call_id.clone(), name.clone(), args.clone())),
            _ => None,
        })
        .collect();
    if calls.is_empty() {
        assert!(
            turn.finish_reason == FinishReason::Stop,
            "{label} round {round}: a turn without a tool call must end with Stop, got {:?}",
            turn.finish_reason
        );
        return Step::Done(turn_text(turn));
    }
    for (_, name, _) in &calls {
        // These names come from `src/translate/tools.rs` in this crate
        // (`SYNTHESIZED_TOOL_NAME`, `LEGACY_SYNTHESIZED_TOOL_NAME`). That
        // module is not public, so the test repeats the literals.
        // Since SMA-960 the provider ends a call to the first name as
        // `MalformedOutput`. The check of that name is thus a regression
        // guard. A call to the legacy name still arrives as a normal tool call.
        assert!(
            name != "paigasus_structured_output" && name != "__paigasus_structured_output__",
            "{label} round {round}: the model calls the structured-output placeholder `{name}`; \
             see SMA-960"
        );
        assert!(
            allowed.contains(&name.as_str()),
            "{label} round {round}: the model calls a tool that is not allowed: {name}"
        );
    }
    assert!(
        turn.finish_reason == FinishReason::ToolCalls,
        "{label} round {round}: a tool call must end with ToolCalls, got {:?}",
        turn.finish_reason
    );
    assert!(
        round < max_rounds,
        "{label} round {round}: the turn still holds a tool call after {max_rounds} rounds"
    );
    let text = turn_text(turn);
    if !text.trim().is_empty() {
        eprintln!("[live] {label} round {round}: text and a tool call: {text:?}");
    }
    Step::Continue(calls)
}

/// Send `base`, then one more round for each accepted tool turn, at most
/// `max_rounds` rounds. Return the final text and the number of rounds.
async fn run_tool_loop(
    label: &str,
    model_id: &str,
    base: ModelRequest,
    allowed: &[&str],
    max_rounds: usize,
    result_for: fn(&str, &serde_json::Value) -> String,
) -> (String, usize) {
    let model = BedrockModel::from_env(model_id)
        .await
        .expect("from_env should succeed");
    let mut history = base.messages.clone();
    let mut log: Vec<Vec<String>> = Vec::new();
    for round in 1..=max_rounds {
        let mut req = base.clone();
        req.messages = history.clone();
        let mut stream = model
            .invoke(req, CancellationToken::new())
            .await
            .expect("invoke should succeed");
        let mut acc = ModelTurnAccumulator::new("live");
        while let Some(ev) = stream.next().await {
            let ev = ev.unwrap_or_else(|e| panic!("{label} round {round}: stream error: {e:?}"));
            acc.observe(&ev);
        }
        assert!(
            acc.finish_seen(),
            "{label} round {round}: the stream ended with no Finish event"
        );
        let turn = acc
            .finish()
            .unwrap_or_else(|e| panic!("{label} round {round}: turn does not assemble: {e}"));
        // Print each turn before the check, so that a failed run shows every round.
        eprintln!(
            "[live] {label} round {round}: finish={:?} items={:?}",
            turn.finish_reason, turn.items
        );
        match classify_turn(label, round, max_rounds, allowed, &turn) {
            Step::Continue(calls) => {
                log.push(calls.iter().map(|(_, n, a)| call_label(n, a)).collect());
                history.extend(turn.items);
                for (call_id, name, args) in &calls {
                    history.push(tool_result(call_id, &result_for(name, args)));
                }
            }
            Step::Done(text) => {
                log.push(Vec::new());
                println!("[live] SMA-946 test={label} rounds={round} calls={log:?}");
                return (text, round);
            }
        }
    }
    unreachable!("classify_turn panics in the last round on a tool call")
}

/// The result text for a `memory` call: always `OK`.
fn memory_result(_name: &str, _args: &serde_json::Value) -> String {
    "OK".to_owned()
}

/// The result text for a Nova round-trip call. `_x_tool` returns a record,
/// `get_balance` returns the balance, and any other name returns `OK`.
fn nova_result(name: &str, args: &serde_json::Value) -> String {
    match name {
        "_x_tool" => {
            let id = match args.get("_id").and_then(|v| v.as_str()) {
                Some(id) if args.get("id").is_none() => id,
                _ => panic!("the declared argument name `_id` must be restored, got args {args}"),
            };
            format!("Record {id}: balance 42 USD.")
        }
        "get_balance" => "Balance: 42 USD.".to_owned(),
        _ => "OK".to_owned(),
    }
}

/// Turn 1 (`Auto`) calls `memory`. Turn 2 answers in text.
/// A later round can call a tool again, so turn 2 is a loop of at most 3 rounds (SMA-946).
#[tokio::test]
#[ignore]
async fn live_typed_memory_two_turns() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !is_anthropic(&model_id) {
        eprintln!("[live] {model_id} is not an Anthropic model — skipping");
        return;
    }
    let mut req = memory_request(vec![user(MEMORY_PROMPT)]);
    req.model_settings.tool_choice = Some(ToolChoice::Auto);
    let (_, names, _) = collect(&model_id, req).await;
    assert!(
        names.iter().any(|n| n == "memory"),
        "turn 1 names: {names:?}"
    );

    let mut req = memory_request(memory_round());
    req.model_settings.max_output_tokens = Some(1024);
    let (text, _rounds) = run_tool_loop(
        "live_typed_memory_two_turns",
        &model_id,
        req,
        &["memory"],
        3,
        memory_result,
    )
    .await;
    assert!(!text.trim().is_empty(), "turn 2 text must not be empty");
}

/// A forced `memory` choice produces a `memory` call.
#[tokio::test]
#[ignore]
async fn live_typed_memory_forced_choice() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !is_anthropic(&model_id) {
        eprintln!("[live] {model_id} is not an Anthropic model — skipping");
        return;
    }
    let mut req = memory_request(vec![user(MEMORY_PROMPT)]);
    req.model_settings.tool_choice = Some(ToolChoice::Tool {
        name: "memory".to_owned(),
    });
    let (_, names, _) = collect(&model_id, req).await;
    assert!(names.iter().any(|n| n == "memory"), "names: {names:?}");
}

/// Structured output with a typed tool on the first turn: no error.
#[tokio::test]
#[ignore]
async fn live_typed_memory_forced_structured_output() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !is_anthropic(&model_id) {
        eprintln!("[live] {model_id} is not an Anthropic model — skipping");
        return;
    }
    let mut req = memory_request(vec![user(MEMORY_PROMPT)]);
    req.model_settings.response_format = Some(capital_format());
    collect(&model_id, req).await;
}

/// Structured output after a memory round: valid JSON with a `capital` key.
/// The model can write a note with the `memory` tool before it answers (SMA-946).
/// The test answers each `memory` call with `OK` and sends the next round.
/// It sends at most 3 rounds. Every other turn fails the test.
/// The cap and the rate come from Claude Sonnet 5.5 samples only.
#[tokio::test]
#[ignore]
async fn live_typed_memory_native_structured_after_round() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !uses_native_path_without_thinking(&model_id) {
        eprintln!(
            "[live] {model_id} uses the forced-tool path, so this test would not exercise the native path. Only Claude Sonnet 5.5 and Claude Opus 5.5 run it. Skipping."
        );
        return;
    }
    let mut req = memory_request(memory_round());
    req.model_settings.response_format = Some(capital_format());
    req.model_settings.max_output_tokens = Some(1024);
    let (text, _rounds) = run_tool_loop(
        "live_typed_memory_native_structured_after_round",
        &model_id,
        req,
        &["memory"],
        3,
        memory_result,
    )
    .await;
    let v: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("output must be valid JSON ({e}); got: {text}"));
    assert!(v.get("capital").is_some(), "capital key: {v}");
}

/// `ToolChoice::None` after a memory round: text answer, no tool call.
#[tokio::test]
#[ignore]
async fn live_typed_memory_none_after_round() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    if !is_anthropic(&model_id) {
        eprintln!("[live] {model_id} is not an Anthropic model — skipping");
        return;
    }
    let mut req = memory_request(memory_round());
    req.model_settings.tool_choice = Some(ToolChoice::None);
    let (text, names, _) = collect(&model_id, req).await;
    assert!(!text.trim().is_empty(), "text must not be empty");
    assert!(names.is_empty(), "no tool call expected: {names:?}");
}

// ── forced tool call under end_turn (SMA-878) ─────────────────────────────────

/// A forced `ping` choice ends in `FinishReason::ToolCalls`, even when the
/// model closes the turn with `end_turn` (Mistral Devstral 2 does).
#[tokio::test]
#[ignore]
async fn forced_tool_call_reports_tool_calls() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    // Show the raw stop value that the stream normalizes (debug line).
    let _ = tracing_subscriber::fmt()
        .with_env_filter("paigasus::bedrock::stream=debug")
        .with_test_writer()
        .try_init();
    let mut req = ModelRequest::new();
    req.messages = vec![user("Ping example.com. Use the tool.")];
    req.tools = vec![ping_tool()];
    req.model_settings.tool_choice = Some(ToolChoice::Tool {
        name: "ping".into(),
    });
    let model = BedrockModel::from_env(&model_id)
        .await
        .expect("from_env should succeed");
    req.model_settings.max_output_tokens = Some(256);
    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");
    let mut names = Vec::new();
    let mut finish = None;
    while let Some(ev) = s.next().await {
        match ev.unwrap_or_else(|e| panic!("stream error: {e:?}")) {
            ModelEvent::ToolCallDelta { name: Some(n), .. } => names.push(n),
            ModelEvent::Finish { reason } => finish = Some(reason),
            _ => {}
        }
    }
    let reason = finish.expect("stream must end with a Finish event");
    eprintln!("[live] finish: {reason:?}");
    assert!(names.iter().any(|n| n == "ping"), "tool names: {names:?}");
    assert_eq!(reason, FinishReason::ToolCalls);
}

// ── Nova 1 leading-underscore tool names (SMA-877) ────────────────────────────

/// Nova 1 removes the leading underscores from a tool name. The provider must
/// restore the declared name. Turn 2 replays the call and the result.
/// Use a Nova 1 model ID for this test. On other models, the test passes
/// without a restore.
/// A later round can call a tool again, so turn 2 is a loop of at most 3 rounds (SMA-946).
#[tokio::test]
#[ignore]
async fn nova_1_underscore_tool_round_trip() {
    let Some(model_id) = skip_if_missing_env() else {
        return;
    };
    let tools = vec![
        ToolDef::new(
            "_x_tool",
            "Look up a record by id.",
            serde_json::json!({
                "type": "object",
                "properties": {"_id": {"type": "string"}},
                "required": ["_id"]
            }),
        ),
        ToolDef::new(
            "get_balance",
            "Get the account balance.",
            serde_json::json!({"type": "object", "properties": {}}),
        ),
    ];
    let prompt = user("Look up the record with id abc-1. Use the tool.");

    // Turn 1.
    let mut req = ModelRequest::new();
    req.messages = vec![prompt.clone()];
    req.tools = tools.clone();
    req.model_settings.tool_choice = Some(ToolChoice::Auto);
    req.model_settings.max_output_tokens = Some(1024);
    let model = BedrockModel::from_env(&model_id)
        .await
        .expect("from_env should succeed");
    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");
    let mut text = String::new();
    // call_id -> (name, concatenated args)
    let mut calls: Vec<(String, String, String)> = Vec::new();
    let mut finish = None;
    while let Some(ev) = s.next().await {
        match ev.unwrap_or_else(|e| panic!("stream error: {e:?}")) {
            ModelEvent::TokenDelta { text: t, .. } => text.push_str(&t),
            ModelEvent::ToolCallDelta {
                call_id,
                name,
                args_delta,
            } => {
                let idx = match calls.iter().position(|(id, _, _)| *id == call_id) {
                    Some(i) => i,
                    None => {
                        calls.push((call_id, String::new(), String::new()));
                        calls.len() - 1
                    }
                };
                if let Some(n) = name {
                    calls[idx].1 = n;
                }
                calls[idx].2.push_str(&args_delta);
            }
            ModelEvent::Finish { reason } => finish = Some(reason),
            _ => {}
        }
    }
    eprintln!("[live] turn 1: text={text:?} calls={calls:?} finish={finish:?}");
    let (call_id, name, args) = calls
        .into_iter()
        .find(|(_, n, _)| n == "_x_tool")
        .unwrap_or_else(|| panic!("turn 1 made no `_x_tool` call; text={text:?}"));
    assert_eq!(name, "_x_tool", "the declared tool name must be restored");
    assert_eq!(finish, Some(FinishReason::ToolCalls));
    let parsed: serde_json::Value = serde_json::from_str(&args)
        .unwrap_or_else(|e| panic!("turn 1 args must be JSON ({e}); got: {args}"));
    assert_eq!(
        parsed.get("_id").and_then(|v| v.as_str()),
        Some("abc-1"),
        "turn 1 args must keep `_id`: {args}"
    );
    assert!(
        parsed.get("id").is_none(),
        "turn 1 args must not contain `id`: {args}"
    );

    // Turn 2.
    let mut req = ModelRequest::new();
    req.messages = vec![
        prompt,
        Item::ToolCall {
            call_id: call_id.clone(),
            name,
            args: parsed.clone(),
        },
        tool_result(&call_id, &nova_result("_x_tool", &parsed)),
    ];
    req.tools = tools;
    req.model_settings.tool_choice = Some(ToolChoice::Auto);
    req.model_settings.max_output_tokens = Some(1024);
    let (text, _rounds) = run_tool_loop(
        "nova_1_underscore_tool_round_trip",
        &model_id,
        req,
        &["_x_tool", "get_balance"],
        3,
        nova_result,
    )
    .await;
    assert!(!text.trim().is_empty(), "turn 2 text must not be empty");
}

// ── unit tests of the bounded tool loop (SMA-946) ─────────────────────────────

fn call_item(id: &str, name: &str, args: serde_json::Value) -> Item {
    Item::ToolCall {
        call_id: id.to_owned(),
        name: name.to_owned(),
        args,
    }
}

fn turn_of(items: Vec<Item>, reason: FinishReason) -> ModelTurn {
    ModelTurn::new(items, TokenUsage::default(), reason)
}

fn memory_create_args() -> serde_json::Value {
    serde_json::json!({"command": "create", "path": "/memories/progress.md"})
}

#[test]
fn classify_memory_call_continues() {
    let turn = turn_of(
        vec![call_item("c1", "memory", memory_create_args())],
        FinishReason::ToolCalls,
    );
    assert_eq!(
        classify_turn("t", 1, 3, &["memory"], &turn),
        Step::Continue(vec![(
            "c1".to_owned(),
            "memory".to_owned(),
            memory_create_args()
        )])
    );
}

#[test]
fn classify_text_and_call_continues() {
    let turn = turn_of(
        vec![
            assistant("{\"capital\":\"Paris\"}"),
            call_item("c1", "memory", memory_create_args()),
        ],
        FinishReason::ToolCalls,
    );
    assert!(matches!(
        classify_turn("t", 1, 3, &["memory"], &turn),
        Step::Continue(c) if c.len() == 1
    ));
}

#[test]
fn classify_parallel_calls_continue_in_order() {
    let turn = turn_of(
        vec![
            call_item("a", "memory", memory_create_args()),
            call_item("b", "memory", memory_create_args()),
        ],
        FinishReason::ToolCalls,
    );
    let Step::Continue(calls) = classify_turn("t", 1, 3, &["memory"], &turn) else {
        panic!("expected Continue");
    };
    let ids: Vec<&str> = calls.iter().map(|(id, _, _)| id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
}

#[test]
fn classify_text_stop_is_done() {
    let turn = turn_of(
        vec![assistant("{\"capital\":\"Paris\"}")],
        FinishReason::Stop,
    );
    assert_eq!(
        classify_turn("t", 1, 3, &["memory"], &turn),
        Step::Done("{\"capital\":\"Paris\"}".into())
    );
}

#[test]
#[should_panic(expected = "SMA-960")]
fn classify_placeholder_call_panics() {
    let turn = turn_of(
        vec![call_item(
            "c1",
            "paigasus_structured_output",
            serde_json::json!({}),
        )],
        FinishReason::ToolCalls,
    );
    classify_turn("t", 1, 3, &["memory"], &turn);
}

#[test]
#[should_panic(expected = "SMA-960")]
fn classify_legacy_placeholder_call_panics() {
    let turn = turn_of(
        vec![call_item(
            "c1",
            "__paigasus_structured_output__",
            serde_json::json!({}),
        )],
        FinishReason::ToolCalls,
    );
    classify_turn("t", 1, 3, &["memory"], &turn);
}

/// The finish reason that the provider gives for a placeholder call.
fn placeholder_malformed() -> FinishReason {
    FinishReason::MalformedOutput(
        "tool_use of the placeholder 'paigasus_structured_output'".to_owned(),
    )
}

#[test]
#[should_panic(expected = "must end with Stop")]
fn classify_malformed_turn_without_a_call_panics() {
    let turn = turn_of(vec![], placeholder_malformed());
    classify_turn("t", 1, 3, &["memory"], &turn);
}

#[test]
#[should_panic(expected = "must end with ToolCalls")]
fn classify_malformed_turn_with_a_memory_call_panics() {
    let turn = turn_of(
        vec![call_item("c1", "memory", memory_create_args())],
        placeholder_malformed(),
    );
    classify_turn("t", 1, 3, &["memory"], &turn);
}

#[test]
#[should_panic(expected = "calls a tool that is not allowed")]
fn classify_unknown_tool_panics() {
    let turn = turn_of(
        vec![call_item("c1", "x_tool", serde_json::json!({}))],
        FinishReason::ToolCalls,
    );
    classify_turn("t", 1, 3, &["_x_tool", "get_balance"], &turn);
}

#[test]
#[should_panic(expected = "a tool call must end with ToolCalls")]
fn classify_call_with_stop_panics() {
    let turn = turn_of(
        vec![call_item("c1", "memory", memory_create_args())],
        FinishReason::Stop,
    );
    classify_turn("t", 1, 3, &["memory"], &turn);
}

#[test]
#[should_panic(expected = "a turn without a tool call must end with Stop")]
fn classify_text_with_length_panics() {
    let turn = turn_of(vec![assistant("{\"cap")], FinishReason::Length);
    classify_turn("t", 1, 3, &["memory"], &turn);
}

#[test]
#[should_panic(expected = "a turn without a tool call must end with Stop")]
fn classify_no_call_with_toolcalls_panics() {
    let turn = turn_of(vec![assistant("hi")], FinishReason::ToolCalls);
    classify_turn("t", 1, 3, &["memory"], &turn);
}

#[test]
fn classify_call_in_round_2_of_3_continues() {
    let turn = turn_of(
        vec![call_item("c1", "memory", memory_create_args())],
        FinishReason::ToolCalls,
    );
    match classify_turn("t", 2, 3, &["memory"], &turn) {
        Step::Continue(calls) => assert_eq!(calls.len(), 1),
        other => panic!("expected Continue, got {other:?}"),
    }
}

#[test]
#[should_panic(expected = "still holds a tool call after 3 rounds")]
fn classify_call_in_last_round_panics() {
    let turn = turn_of(
        vec![call_item("c1", "memory", memory_create_args())],
        FinishReason::ToolCalls,
    );
    classify_turn("t", 3, 3, &["memory"], &turn);
}

#[test]
fn memory_call_name_shows_the_command() {
    assert_eq!(
        call_label("memory", &serde_json::json!({"command": "create"})),
        "memory:create"
    );
    assert_eq!(
        call_label("get_balance", &serde_json::json!({})),
        "get_balance"
    );
}

#[test]
fn nova_result_answers_each_declared_tool() {
    assert_eq!(
        nova_result("_x_tool", &serde_json::json!({"_id": "abc-1"})),
        "Record abc-1: balance 42 USD."
    );
    assert_eq!(
        nova_result("get_balance", &serde_json::json!({})),
        "Balance: 42 USD."
    );
}

#[test]
#[should_panic(expected = "the declared argument name `_id` must be restored")]
fn nova_result_rejects_a_stripped_argument_name() {
    nova_result("_x_tool", &serde_json::json!({"id": "abc-1"}));
}
