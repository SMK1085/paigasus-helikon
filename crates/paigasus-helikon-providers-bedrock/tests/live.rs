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
//! ## Required environment variables
//!
//! | Variable | Description |
//! |---|---|
//! | `BEDROCK_MODEL_ID` | Bedrock model id to test against |
//! | `AWS_DEFAULT_REGION` | (or `AWS_REGION`) — AWS region |
//! | AWS credentials | Any standard AWS credential chain value |
//!
//! When any required variable is unset the test prints a loud skip message and
//! returns early (the test passes so CI stays green).

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelEvent, ModelRequest,
    ProviderToolType, ResponseFormat, ToolChoice, ToolDef,
};
use paigasus_helikon_providers_bedrock::BedrockModel;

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

/// A finalizing turn after a tool round, with no tools in the request, must
/// return JSON that matches the schema.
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
    let mut req = ModelRequest::new();
    req.messages = vec![
        user("What is my balance?"),
        tool_call("tu_1", "get_balance"),
        tool_result("tu_1", "1234.56 USD"),
        user("Report the balance."),
    ];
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
    let v = collect_json(&model_id, req).await;
    assert!(v["amount"].is_number(), "amount: {v}");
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

/// Turn 1 (`Auto`) calls `memory`. Turn 2 answers in text.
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

    let (text, _, _) = collect(&model_id, memory_request(memory_round())).await;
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
    let (text, _, _) = collect(&model_id, req).await;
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
            args: parsed,
        },
        tool_result(&call_id, "Record abc-1: balance 42 USD."),
    ];
    req.tools = tools;
    req.model_settings.tool_choice = Some(ToolChoice::Auto);
    req.model_settings.max_output_tokens = Some(1024);
    let mut s = model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke should succeed");
    let mut text = String::new();
    let mut finish = None;
    while let Some(ev) = s.next().await {
        match ev.unwrap_or_else(|e| panic!("stream error: {e:?}")) {
            ModelEvent::TokenDelta { text: t, .. } => text.push_str(&t),
            ModelEvent::Finish { reason } => finish = Some(reason),
            _ => {}
        }
    }
    eprintln!("[live] turn 2: text={text:?} finish={finish:?}");
    assert!(!text.trim().is_empty(), "turn 2 text must not be empty");
    assert_eq!(finish, Some(FinishReason::Stop));
}
