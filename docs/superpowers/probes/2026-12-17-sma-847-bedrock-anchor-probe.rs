//! SMA-847 probe: does the model call the structured-output anchor on the
//! native path? Results: docs/superpowers/specs/2026-12-17-sma-847-bedrock-native-anchor-tool-choice-none-design.md
//!
//! It is not compiled in place. To run it, copy it to
//! crates/paigasus-helikon-providers-bedrock/tests/probe_sma847.rs, then:
//!
//! eval "$(aws configure export-credentials --profile maip-dev-admin --format env)"
//! AWS_REGION=eu-central-1 PROBE_MODEL=eu.anthropic.claude-sonnet-5-5 PROBE_N=30 \
//! PROBE_SHAPES=AR PROBE_VARIANTS=V0,VN \
//! cargo test -p paigasus-helikon-providers-bedrock --test probe_sma847 -- --ignored --nocapture
//!
//! To turn on extended thinking, also set `PROBE_THINKING=1` (enabled) or
//! `PROBE_THINKING=adaptive` (adaptive) in the same command.
//!
//! Delete the copy afterwards.
//!
//! The first version counted a response with a tool call before text as
//! `anchor_only`. The anchor totals that the spec cites add both counters, so
//! they do not change.
#![allow(missing_docs)]

use aws_sdk_bedrockruntime::types::{
    ContentBlock, ConversationRole, JsonSchemaDefinition, Message, OutputConfig, OutputFormat,
    OutputFormatStructure, OutputFormatType, StopReason, Tool, ToolConfiguration,
    ToolInputSchema, ToolResultBlock, ToolResultContentBlock, ToolSpecification, ToolUseBlock,
};
use aws_smithy_types::Document;
use futures_util::{stream, StreamExt};

const SCHEMA: &str = r#"{"type":"object","properties":{"amount":{"type":"number"},"currency":{"type":"string"}},"required":["amount","currency"],"additionalProperties":false}"#;

fn json_to_doc(v: &serde_json::Value) -> Document {
    match v {
        serde_json::Value::Null => Document::Null,
        serde_json::Value::Bool(b) => Document::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Document::Number(aws_smithy_types::Number::PosInt(u))
            } else if let Some(i) = n.as_i64() {
                Document::Number(aws_smithy_types::Number::NegInt(i))
            } else {
                Document::Number(aws_smithy_types::Number::Float(n.as_f64().unwrap()))
            }
        }
        serde_json::Value::String(s) => Document::String(s.clone()),
        serde_json::Value::Array(a) => Document::Array(a.iter().map(json_to_doc).collect()),
        serde_json::Value::Object(o) => Document::Object(
            o.iter().map(|(k, v)| (k.clone(), json_to_doc(v))).collect(),
        ),
    }
}

fn msg(role: ConversationRole, blocks: Vec<ContentBlock>) -> Message {
    let mut b = Message::builder().role(role);
    for c in blocks {
        b = b.content(c);
    }
    b.build().unwrap()
}

/// Shape A: the live test (user, call, result, user).
/// Shape B: the core finalizing turn before SMA-956 (user, call, result, assistant prose).
/// Shape F: the core finalizing turn after SMA-956 (shape B, then the finalizing message).
fn history(shape: char) -> Vec<Message> {
    let mut m = vec![
        msg(ConversationRole::User, vec![ContentBlock::Text("What is my balance?".into())]),
        msg(
            ConversationRole::Assistant,
            vec![ContentBlock::ToolUse(
                ToolUseBlock::builder()
                    .tool_use_id("tu_1")
                    .name("get_balance")
                    .input(Document::Object(Default::default()))
                    .build()
                    .unwrap(),
            )],
        ),
        msg(
            ConversationRole::User,
            vec![ContentBlock::ToolResult(
                ToolResultBlock::builder()
                    .tool_use_id("tu_1")
                    .content(ToolResultContentBlock::Text("1234.56 USD".into()))
                    .build()
                    .unwrap(),
            )],
        ),
    ];
    match shape {
        'A' => m.push(msg(ConversationRole::User, vec![ContentBlock::Text("Report the balance.".into())])),
        'R' => {
            m.push(msg(
                ConversationRole::Assistant,
                vec![ContentBlock::Text("Your balance is 1234.56 USD.".into())],
            ));
            m.push(msg(
                ConversationRole::User,
                vec![ContentBlock::Text(
                    "Your previous response did not match the required `Balance` schema. Errors: \"amount\" is a required property. Reply with ONLY a JSON value matching the schema — no prose, no code fences."
                        .into(),
                )],
            ));
        }
        'F' => {
            m.push(msg(
                ConversationRole::Assistant,
                vec![ContentBlock::Text("Your balance is 1234.56 USD.".into())],
            ));
            m.push(msg(
                ConversationRole::User,
                vec![ContentBlock::Text(
                    "Give your final answer as a JSON value that matches the `Balance` schema. Reply with ONLY the JSON value — no prose, no code fences."
                        .into(),
                )],
            ));
        }
        _ => m.push(msg(
            ConversationRole::Assistant,
            vec![ContentBlock::Text("Your balance is 1234.56 USD.".into())],
        )),
    }
    m
}

fn tool(variant: &str) -> Tool {
    let (desc, schema) = if variant.starts_with("VP") {
        ("Placeholder. Never call this tool.", serde_json::json!({"type":"object"}))
    } else {
        ("Return data matching the Balance schema.", serde_json::from_str(SCHEMA).unwrap())
    };
    Tool::ToolSpec(
        ToolSpecification::builder()
            .name("paigasus_structured_output")
            .description(desc)
            .input_schema(ToolInputSchema::Json(json_to_doc(&schema)))
            .build()
            .unwrap(),
    )
}

#[derive(Debug, Default, Clone)]
struct Tally {
    ok_text: u32,
    anchor_only: u32,
    anchor_and_text: u32,
    other: u32,
    errors: u32,
    bad_json: u32,
    samples: Vec<String>,
}

async fn one(
    client: &aws_sdk_bedrockruntime::Client,
    model: &str,
    shape: char,
    variant: &str,
) -> Result<(bool, bool, String, Option<StopReason>), String> {
    let output = OutputConfig::builder()
        .text_format(
            OutputFormat::builder()
                .r#type(OutputFormatType::JsonSchema)
                .structure(OutputFormatStructure::JsonSchema(
                    JsonSchemaDefinition::builder().name("Balance").schema(SCHEMA).build().unwrap(),
                ))
                .build()
                .unwrap(),
        )
        .build();
    let mut req = client
        .converse()
        .model_id(model)
        .set_messages(Some(history(shape)))
        .tool_config(ToolConfiguration::builder().tools(tool(variant)).build().unwrap())
        .output_config(output)
        .inference_config(
            aws_sdk_bedrockruntime::types::InferenceConfiguration::builder()
                .max_tokens(512)
                .build(),
        );
    let mut extra = serde_json::Map::new();
    if variant.ends_with('N') {
        extra.insert("tool_choice".into(), serde_json::json!({"type": "none"}));
    }
    if std::env::var("PROBE_THINKING").is_ok() {
        extra.insert(
            "thinking".into(),
            if std::env::var("PROBE_THINKING").as_deref() == Ok("adaptive") { serde_json::json!({"type": "adaptive"}) } else { serde_json::json!({"type": "enabled", "budget_tokens": 1024}) },
        );
        req = req.inference_config(
            aws_sdk_bedrockruntime::types::InferenceConfiguration::builder()
                .max_tokens(4096)
                .build(),
        );
    }
    if !extra.is_empty() {
        req = req.additional_model_request_fields(json_to_doc(&serde_json::Value::Object(extra)));
    }
    let resp = req.send().await.map_err(|e| format!("{:?}", aws_sdk_bedrockruntime::error::DisplayErrorContext(&e)))?;
    let mut text = String::new();
    let mut anchor = false;
    let mut saw_text = false;
    if let Some(aws_sdk_bedrockruntime::types::ConverseOutput::Message(m)) = resp.output() {
        for c in m.content() {
            match c {
                ContentBlock::Text(t) => {
                    if !t.trim().is_empty() {
                        saw_text = true;
                    }
                    text.push_str(t);
                }
                ContentBlock::ToolUse(tu) => {
                    anchor = true;
                    text.push_str(&format!("<TOOL {} {:?}>", tu.name(), tu.input()));
                }
                _ => {}
            }
        }
    }
    let has_text = saw_text;
    Ok((anchor, has_text, text, Some(resp.stop_reason().clone())))
}

#[tokio::test]
#[ignore]
async fn probe() {
    let model = std::env::var("PROBE_MODEL").unwrap();
    let n: u32 = std::env::var("PROBE_N").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
    let variants: Vec<String> = std::env::var("PROBE_VARIANTS")
        .unwrap_or_else(|_| "V0,VN,VP,VPN".into())
        .split(',')
        .map(str::to_owned)
        .collect();
    let shapes: Vec<char> = std::env::var("PROBE_SHAPES").unwrap_or_else(|_| "AB".into()).chars().collect();
    let conf = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
    let client = aws_sdk_bedrockruntime::Client::new(&conf);
    for shape in &shapes {
        for v in &variants {
            let runs = stream::iter(0..n)
                .map(|_| one(&client, &model, *shape, v))
                .buffer_unordered(4)
                .collect::<Vec<_>>()
                .await;
            let mut t = Tally::default();
            for r in runs {
                match r {
                    Err(e) => {
                        t.errors += 1;
                        if t.samples.len() < 2 {
                            t.samples.push(format!("ERR {}", &e[..e.len().min(400)]));
                        }
                    }
                    Ok((anchor, has_text, text, stop)) => {
                        match (anchor, has_text) {
                            (false, true) => {
                                t.ok_text += 1;
                                if serde_json::from_str::<serde_json::Value>(&text)
                                    .ok()
                                    .filter(|j| j["amount"].as_f64() == Some(1234.56) && j["currency"] == "USD")
                                    .is_none()
                                {
                                    t.bad_json += 1;
                                    if t.samples.len() < 4 {
                                        t.samples.push(format!("BADJSON {text}"));
                                    }
                                }
                            }
                            (true, false) => t.anchor_only += 1,
                            (true, true) => t.anchor_and_text += 1,
                            (false, false) => t.other += 1,
                        }
                        if anchor && t.samples.len() < 4 {
                            t.samples.push(format!("ANCHOR {stop:?} {text}"));
                        }
                    }
                }
            }
            println!(
                "[probe] model={model} shape={shape} variant={v} n={n} text_only={} anchor_only={} anchor_and_text={} empty={} errors={} bad_json={}",
                t.ok_text, t.anchor_only, t.anchor_and_text, t.other, t.errors, t.bad_json
            );
            for s in &t.samples {
                println!("[probe]   sample: {s}");
            }
        }
    }
}
