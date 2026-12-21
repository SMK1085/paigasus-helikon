//! Translation between Paigasus carrier types and Anthropic wire format.

pub(crate) mod cache;
pub(crate) mod native_schema;
#[cfg(test)]
mod probe_evidence;
pub(crate) mod request;
pub(crate) mod response_format;
pub(crate) mod tools;

use paigasus_helikon_core::{ContentPart, Item, ModelError, ModelRequest, ToolChoice};
use serde_json::{json, Value};

use crate::builder::Config;
use crate::policy::{NativeNotice, OutputPath, SchemaPointers};
use crate::settings::ExtendedThinking;
use response_format::{
    plan_native, synthesize_for_response_format, validate_conflict, validate_tool_names,
    Synthesized,
};

/// Copy of `items` without the `ProviderData` parts of this crate.
fn strip_own_provider_data(items: &[Item]) -> Vec<Item> {
    items
        .iter()
        .map(|item| match item {
            Item::AssistantMessage { content, agent } => Item::AssistantMessage {
                content: content
                    .iter()
                    .filter(|p| {
                        !matches!(p, ContentPart::ProviderData { provider, .. }
                            if provider == crate::PROVIDER_DATA_KEY)
                    })
                    .cloned()
                    .collect(),
                agent: agent.clone(),
            },
            other => other.clone(),
        })
        .collect()
}

/// Built request body + whether the stream translator should be in synthesis mode.
#[derive(Debug)]
pub(crate) struct PreparedRequest {
    pub(crate) body: Value,
    pub(crate) synthesizing_output: bool,
    /// Changes that the native path made to the request. Empty on `ForcedTool`.
    pub(crate) notices: Vec<NativeNotice>,
    /// The input pointers for the pointer notices. Empty on `ForcedTool`.
    pub(crate) schema_pointers: SchemaPointers,
}

impl PreparedRequest {
    /// Returns `true` when the body forces a tool call (`tool_choice` `any` or `tool`).
    pub(crate) fn has_forced_tool_choice(&self) -> bool {
        matches!(
            self.body["tool_choice"]["type"].as_str(),
            Some("any") | Some("tool")
        )
    }
}

/// Build the JSON request body from the caller's `ModelRequest` plus the
/// builder-baked `Config`. Runs all synchronous validation guards.
///
/// `path` selects the structured-output wire path. `ForcedTool` synthesizes a
/// forced tool. `Native` sends `output_config.format` and no forced `tool_choice`.
pub(crate) fn build_body(
    cfg: &Config,
    req: &ModelRequest,
    path: OutputPath,
) -> Result<PreparedRequest, ModelError> {
    validate_tool_names(&req.tools).map_err(|m| ModelError::Other(anyhow::anyhow!(m)))?;
    validate_conflict(
        req.model_settings.response_format.as_ref(),
        req.model_settings.tool_choice.as_ref(),
    )
    .map_err(|m| ModelError::Other(anyhow::anyhow!(m)))?;
    let native = match path {
        OutputPath::ForcedTool => None,
        OutputPath::Native => Some(plan_native(
            req.model_settings.response_format.as_ref(),
            req.model_settings.tool_choice.as_ref(),
            &req.tools,
        )?),
    };

    // With `Disabled`, the provider sends no thinking block back. The
    // history then builds as if it had no provider data of this crate.
    let stripped;
    let messages = if cfg.extended_thinking == ExtendedThinking::Disabled {
        stripped = strip_own_provider_data(&req.messages);
        &stripped
    } else {
        &req.messages
    };
    let translated = request::translate_messages(messages);
    if translated.messages.as_array().is_none_or(|a| a.is_empty()) {
        return Err(ModelError::Other(anyhow::anyhow!(
            "no message with content to send (empty or whitespace-only text and unsupported parts are not sent)"
        )));
    }
    if translated.trailing_message_dropped {
        return Err(ModelError::Other(anyhow::anyhow!(
            "the last message has no content to send (empty or whitespace-only text and unsupported parts are not sent); the request would end with an assistant message"
        )));
    }

    let mut tools_array = tools::translate_tools(&req.tools, cfg.native_tool_types);

    let Synthesized {
        tool,
        tool_choice,
        synthesizing,
    } = match native {
        Some(_) => Synthesized {
            tool: None,
            tool_choice: None,
            synthesizing: false,
        },
        None => synthesize_for_response_format(req.model_settings.response_format.as_ref()),
    };
    if let Some(extra) = tool {
        if let Some(arr) = tools_array.as_array_mut() {
            arr.push(extra);
        }
    }

    let mut messages = translated.messages;
    // The per-request hint replaces the instance strategy for this request.
    let system = match &req.model_settings.cache {
        Some(hint) => cache::apply_cache_hint(
            hint,
            translated.system,
            &mut tools_array,
            &mut messages,
            &translated.prefix_ends,
        ),
        None => cache::apply_cache_strategy(
            cfg.cache_strategy,
            translated.system,
            &mut tools_array,
            &mut messages,
        ),
    };

    let mut body = serde_json::Map::new();
    body.insert("model".into(), Value::String(cfg.model_id.clone()));
    body.insert("stream".into(), Value::Bool(true));
    body.insert("messages".into(), messages);
    body.insert(
        "max_tokens".into(),
        Value::Number(
            req.model_settings
                .max_output_tokens
                .map(|m| m.into())
                .unwrap_or_else(|| cfg.max_output_default.into()),
        ),
    );
    if let Some(s) = system {
        body.insert("system".into(), s);
    }
    if tools_array
        .as_array()
        .map(|a| !a.is_empty())
        .unwrap_or(false)
    {
        body.insert("tools".into(), tools_array);
    }

    // tool_choice: synthesis overrides caller; otherwise translate caller's preference.
    let tc_value = match &native {
        Some(plan) => plan.tool_choice.clone(),
        None => match tool_choice {
            Some(v) => Some(v),
            None => req
                .model_settings
                .tool_choice
                .as_ref()
                .map(translate_tool_choice),
        },
    };
    if let Some(v) = tc_value {
        body.insert("tool_choice".into(), v);
    }

    if let Some(t) = req.model_settings.temperature {
        body.insert("temperature".into(), json!(t));
    }
    if let Some(p) = req.model_settings.top_p {
        body.insert("top_p".into(), json!(p));
    }
    if let Some(k) = cfg.top_k {
        body.insert("top_k".into(), json!(k));
    }
    match cfg.extended_thinking {
        ExtendedThinking::Disabled => {}
        ExtendedThinking::Enabled { budget_tokens } => {
            body.insert(
                "thinking".into(),
                json!({"type": "enabled", "budget_tokens": budget_tokens}),
            );
        }
        ExtendedThinking::Adaptive => {
            body.insert(
                "thinking".into(),
                json!({
                    "type": "adaptive",
                    "block_binding": {"prefix_mismatch_behavior": "drop_block"}
                }),
            );
        }
    }

    let mut notices = Vec::new();
    let mut schema_pointers = SchemaPointers::default();
    if let Some(plan) = native {
        if let Some(format) = plan.format {
            body.insert("output_config".into(), json!({ "format": format }));
        }
        notices = plan.notices;
        schema_pointers = plan.schema_pointers;
    }

    if let Some(effort) = cfg.effort {
        // Only the native format sets `output_config` before this point; add `effort` to it.
        body.entry("output_config")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("output_config is an object")
            .insert("effort".into(), json!(effort.as_str()));
    }

    if req.model_settings.previous_response_id.is_some() {
        tracing::debug!(
            target: "paigasus::anthropic::translate",
            "previous_response_id is Anthropic-irrelevant; ignoring",
        );
    }

    Ok(PreparedRequest {
        body: Value::Object(body),
        synthesizing_output: synthesizing,
        notices,
        schema_pointers,
    })
}

fn translate_tool_choice(tc: &ToolChoice) -> Value {
    match tc {
        ToolChoice::Auto => json!({"type": "auto"}),
        ToolChoice::Required => json!({"type": "any"}),
        ToolChoice::None => json!({"type": "none"}),
        ToolChoice::Tool { name } => json!({"type": "tool", "name": name}),
        _ => json!({"type": "auto"}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::AnthropicModelBuilder;
    use paigasus_helikon_core::{ContentPart, Item, ModelRequest, ResponseFormat, ToolDef};

    fn cfg() -> Config {
        crate::test_support::install_crypto_provider();
        AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-test")
            .build_config()
            .unwrap()
    }

    fn user_text(s: &str) -> Item {
        Item::UserMessage {
            content: vec![ContentPart::Text { text: s.to_owned() }],
        }
    }

    fn asst_text(s: &str) -> Item {
        Item::AssistantMessage {
            content: vec![ContentPart::Text { text: s.to_owned() }],
            agent: None,
        }
    }

    fn sys_text(s: &str) -> Item {
        Item::System {
            content: vec![ContentPart::Text { text: s.to_owned() }],
        }
    }

    fn tool_call(id: &str) -> Item {
        Item::ToolCall {
            call_id: id.to_owned(),
            name: "ping".to_owned(),
            args: json!({}),
        }
    }

    fn tool_result(id: &str) -> Item {
        Item::ToolResult {
            call_id: id.to_owned(),
            content: vec![ContentPart::Text {
                text: "pong".to_owned(),
            }],
        }
    }

    fn build_err(items: Vec<Item>) -> ModelError {
        let mut req = ModelRequest::new();
        req.messages = items;
        build_body(&cfg(), &req, OutputPath::ForcedTool).unwrap_err()
    }

    #[test]
    fn blank_only_user_is_rejected() {
        let err = build_err(vec![user_text("")]);
        assert!(matches!(err, ModelError::Other(_)));
        assert!(err.to_string().contains("no message with content"));
    }

    #[test]
    fn system_only_is_rejected() {
        let err = build_err(vec![sys_text("be nice")]);
        assert!(matches!(err, ModelError::Other(_)));
        assert!(err.to_string().contains("no message with content"));
    }

    #[test]
    fn system_and_blank_user_is_rejected() {
        let err = build_err(vec![sys_text("be nice"), user_text(" ")]);
        assert!(matches!(err, ModelError::Other(_)));
        assert!(err.to_string().contains("no message with content"));
    }

    #[test]
    fn trailing_blank_user_after_assistant_is_rejected() {
        let err = build_err(vec![user_text("q"), asst_text("a"), user_text("")]);
        assert!(matches!(err, ModelError::Other(_)));
        assert!(err.to_string().contains("would end with an assistant"));
    }

    #[test]
    fn caller_prefill_after_blank_user_is_sent() {
        let mut req = ModelRequest::new();
        req.messages = vec![
            user_text("q"),
            asst_text("a"),
            user_text(""),
            asst_text("b"),
        ];
        let p = build_body(&cfg(), &req, OutputPath::ForcedTool).unwrap();
        assert_eq!(
            p.body["messages"],
            json!([
                {"role": "user", "content": [{"type": "text", "text": "q"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "a"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "b"}]},
            ])
        );
    }

    #[test]
    fn trailing_blank_assistant_after_blank_user_is_rejected() {
        let err = build_err(vec![
            user_text("q"),
            asst_text("a"),
            user_text(""),
            asst_text(""),
        ]);
        assert!(matches!(err, ModelError::Other(_)));
        assert!(err.to_string().contains("would end with an assistant"));
    }

    #[test]
    fn blank_user_after_tool_result_is_sent() {
        let mut req = ModelRequest::new();
        req.messages = vec![
            user_text("q"),
            asst_text("a"),
            tool_call("tu_1"),
            tool_result("tu_1"),
            user_text(""),
        ];
        let p = build_body(&cfg(), &req, OutputPath::ForcedTool).unwrap();
        assert_eq!(
            p.body["messages"],
            json!([
                {"role": "user", "content": [{"type": "text", "text": "q"}]},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "a"},
                    {"type": "tool_use", "id": "tu_1", "name": "ping", "input": {}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "tu_1", "content": "pong"},
                ]},
            ])
        );
    }

    #[test]
    fn last_turn_cache_skips_dropped_blank_user() {
        crate::test_support::install_crypto_provider();
        let cfg = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-test")
            .cache_strategy(crate::settings::CacheStrategy::LastTurn)
            .build_config()
            .unwrap();
        let mut req = ModelRequest::new();
        req.messages = vec![
            user_text("q"),
            asst_text("a"),
            tool_call("tu_1"),
            tool_result("tu_1"),
            user_text(""),
        ];
        let p = build_body(&cfg, &req, OutputPath::ForcedTool).unwrap();
        let msgs = p.body["messages"].as_array().unwrap();
        let last_block = msgs.last().unwrap()["content"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(last_block["type"], "tool_result");
        assert_eq!(last_block["tool_use_id"], "tu_1");
        assert!(last_block.get("cache_control").is_some());
        for m in msgs {
            for b in m["content"].as_array().unwrap() {
                if b["type"] == "text" {
                    assert!(!b["text"].as_str().unwrap().trim().is_empty());
                }
            }
        }
    }

    #[test]
    fn basic_request_has_model_messages_max_tokens_stream() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        let p = build_body(&cfg(), &req, OutputPath::ForcedTool).unwrap();
        assert_eq!(p.body["model"], "claude-sonnet-4-6");
        assert_eq!(p.body["stream"], true);
        assert!(p.body["messages"].is_array());
        assert_eq!(p.body["max_tokens"], 32_768);
        assert!(!p.synthesizing_output);
    }

    #[test]
    fn caller_max_tokens_overrides_model_default() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.model_settings.max_output_tokens = Some(1024);
        let p = build_body(&cfg(), &req, OutputPath::ForcedTool).unwrap();
        assert_eq!(p.body["max_tokens"], 1024);
    }

    #[test]
    fn tool_choice_none_emits_native_none() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new("search", "", serde_json::json!({}))];
        req.model_settings.tool_choice = Some(ToolChoice::None);
        let p = build_body(&cfg(), &req, OutputPath::ForcedTool).unwrap();
        assert_eq!(p.body["tool_choice"], serde_json::json!({"type": "none"}));
        assert!(
            p.body["tools"].is_array(),
            "tools stay in body so prefix matches cached turns"
        );
    }

    #[test]
    fn json_schema_synthesizes_forced_tool() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("Build a person.")];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "Person".to_owned(),
            schema: serde_json::json!({"type": "object"}),
            strict: false,
        });
        let p = build_body(&cfg(), &req, OutputPath::ForcedTool).unwrap();
        assert!(p.synthesizing_output);
        assert_eq!(
            p.body["tool_choice"],
            serde_json::json!({"type": "tool", "name": "__paigasus_structured_output__"}),
        );
        let tools = p.body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "__paigasus_structured_output__");
    }

    #[test]
    fn reserved_tool_name_rejected_synchronously() {
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![ToolDef::new(
            "__paigasus_structured_output__",
            "",
            serde_json::json!({}),
        )];
        let err = build_body(&cfg(), &req, OutputPath::ForcedTool).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn history_does_not_change_thinking_setting() {
        use crate::provider_data::{part, AnthropicData, ThinkingBlock};
        let mut cfg = cfg();
        cfg.extended_thinking = ExtendedThinking::Enabled {
            budget_tokens: 2048,
        };
        let with_thinking = Item::AssistantMessage {
            content: vec![
                part(
                    AnthropicData::Block {
                        index: 0,
                        block: ThinkingBlock::Thinking {
                            thinking: "t".to_owned(),
                            signature: "SIG_FAKE_1".to_owned(),
                        },
                    },
                    None,
                ),
                ContentPart::Text {
                    text: "hi".to_owned(),
                },
            ],
            agent: None,
        };
        let expected = serde_json::json!({"type": "enabled", "budget_tokens": 2048});
        for history in [
            vec![user_text("q"), with_thinking],
            vec![user_text("q"), asst_text("hi")],
        ] {
            let mut req = ModelRequest::new();
            req.messages = history;
            assert_eq!(
                build_body(&cfg, &req, OutputPath::ForcedTool).unwrap().body["thinking"],
                expected
            );
        }
    }

    /// A history with thinking blocks and position parts of this crate. The
    /// parts hold the tool call before the text, but the positions put the text
    /// first. So only a replay that reads the positions moves the text first.
    fn history_with_blocks() -> Vec<Item> {
        use crate::provider_data::{part, AnthropicData, ThinkingBlock};
        vec![
            user_text("q"),
            Item::AssistantMessage {
                content: vec![
                    ContentPart::ToolUse {
                        call_id: "c1".to_owned(),
                        name: "ping".to_owned(),
                        args: serde_json::json!({}),
                    },
                    ContentPart::Text {
                        text: "t".to_owned(),
                    },
                    part(
                        AnthropicData::Block {
                            index: 0,
                            block: ThinkingBlock::Thinking {
                                thinking: "r".to_owned(),
                                signature: "SIG_FAKE_1".to_owned(),
                            },
                        },
                        None,
                    ),
                    part(
                        AnthropicData::Text {
                            index: 1,
                            bytes: None,
                        },
                        None,
                    ),
                    part(AnthropicData::ToolUse { index: 2 }, Some("c1")),
                ],
                agent: None,
            },
            Item::ToolResult {
                call_id: "c1".to_owned(),
                content: vec![ContentPart::Text {
                    text: "pong".to_owned(),
                }],
            },
            user_text("next"),
        ]
    }

    fn messages_with(t: ExtendedThinking, history: Vec<Item>) -> Value {
        let mut cfg = cfg();
        cfg.extended_thinking = t;
        let mut req = ModelRequest::new();
        req.messages = history;
        build_body(&cfg, &req, OutputPath::ForcedTool).unwrap().body["messages"].clone()
    }

    fn has_thinking(messages: &Value) -> bool {
        messages.to_string().contains("\"type\":\"thinking\"")
    }

    #[test]
    fn disabled_sends_no_thinking_block_and_keeps_old_order() {
        let history = history_with_blocks();
        let plain: Vec<Item> = history
            .iter()
            .map(|i| match i {
                Item::AssistantMessage { content, agent } => Item::AssistantMessage {
                    content: content
                        .iter()
                        .filter(|p| !matches!(p, ContentPart::ProviderData { .. }))
                        .cloned()
                        .collect(),
                    agent: agent.clone(),
                },
                other => other.clone(),
            })
            .collect();
        let out = messages_with(ExtendedThinking::Disabled, history);
        assert!(!has_thinking(&out), "{out}");
        assert_eq!(out, messages_with(ExtendedThinking::Disabled, plain));
        let types: Vec<&str> = out[1]["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["type"].as_str().unwrap())
            .collect();
        assert_eq!(types, ["tool_use", "text"], "{out}");
        let adaptive = messages_with(ExtendedThinking::Adaptive, history_with_blocks());
        let types: Vec<&str> = adaptive[1]["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["type"].as_str().unwrap())
            .collect();
        assert_eq!(types, ["thinking", "text", "tool_use"], "{adaptive}");
    }

    #[test]
    fn adaptive_and_enabled_send_the_thinking_block() {
        for t in [
            ExtendedThinking::Adaptive,
            ExtendedThinking::Enabled {
                budget_tokens: 2048,
            },
        ] {
            let out = messages_with(t, history_with_blocks());
            assert!(has_thinking(&out), "{t:?}: {out}");
            assert!(out.to_string().contains("SIG_FAKE_1"), "{t:?}: {out}");
        }
    }

    #[test]
    fn extended_thinking_adaptive_emits_adaptive_payload() {
        let mut cfg = cfg();
        cfg.extended_thinking = ExtendedThinking::Adaptive;
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        let p = build_body(&cfg, &req, OutputPath::ForcedTool).unwrap();
        assert_eq!(
            p.body["thinking"],
            serde_json::json!({
                "type": "adaptive",
                "block_binding": {"prefix_mismatch_behavior": "drop_block"}
            })
        );
    }

    fn effort_body(effort: Option<crate::Effort>, t: ExtendedThinking) -> serde_json::Value {
        let mut cfg = cfg();
        cfg.effort = effort;
        cfg.extended_thinking = t;
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        build_body(&cfg, &req, OutputPath::ForcedTool).unwrap().body
    }

    #[test]
    fn effort_unset_emits_no_output_config() {
        let body = effort_body(None, ExtendedThinking::Adaptive);
        assert!(body.get("output_config").is_none());
    }

    #[test]
    fn effort_levels_emit_wire_strings() {
        use crate::Effort;
        for (e, s) in [
            (Effort::Low, "low"),
            (Effort::Medium, "medium"),
            (Effort::High, "high"),
            (Effort::XHigh, "xhigh"),
            (Effort::Max, "max"),
        ] {
            let body = effort_body(Some(e), ExtendedThinking::Disabled);
            assert_eq!(body["output_config"], serde_json::json!({"effort": s}));
        }
    }

    #[test]
    fn effort_works_with_adaptive_and_enabled() {
        use crate::Effort;
        let body = effort_body(Some(Effort::High), ExtendedThinking::Adaptive);
        assert_eq!(body["output_config"], serde_json::json!({"effort": "high"}));
        assert_eq!(body["thinking"]["type"], "adaptive");
        let body = effort_body(
            Some(Effort::High),
            ExtendedThinking::Enabled {
                budget_tokens: 2048,
            },
        );
        assert_eq!(body["output_config"], serde_json::json!({"effort": "high"}));
        assert_eq!(body["thinking"]["type"], "enabled");
    }

    #[test]
    fn effort_merges_into_existing_output_config() {
        // The crate emits no other `output_config` today. This test checks the
        // merge rule on the same map operation the code uses.
        let mut body = serde_json::Map::new();
        body.insert(
            "output_config".into(),
            serde_json::json!({"format": {"type": "json_schema"}}),
        );
        body.entry("output_config")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .unwrap()
            .insert("effort".into(), serde_json::json!("high"));
        assert_eq!(
            body["output_config"],
            serde_json::json!({"format": {"type": "json_schema"}, "effort": "high"})
        );
    }

    #[test]
    fn extended_thinking_enabled_has_no_block_binding() {
        let mut cfg = cfg();
        cfg.extended_thinking = ExtendedThinking::Enabled {
            budget_tokens: 2048,
        };
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        let p = build_body(&cfg, &req, OutputPath::ForcedTool).unwrap();
        assert!(p.body["thinking"].get("block_binding").is_none());
    }

    fn memory_def() -> ToolDef {
        ToolDef::new(
            "memory",
            "custom description",
            serde_json::json!({"type":"object","properties":{"command":{"type":"string"}}}),
        )
        .with_provider_types(vec![paigasus_helikon_core::ProviderToolType::new(
            crate::PROVIDER_ID,
            "memory_20250818",
        )])
    }

    #[test]
    fn cache_marker_lands_on_typed_entry_when_last() {
        let mut cfg = cfg();
        cfg.cache_strategy = crate::settings::CacheStrategy::Tools;
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![memory_def()];
        let p = build_body(&cfg, &req, OutputPath::ForcedTool).unwrap();
        assert_eq!(
            p.body["tools"][0],
            serde_json::json!({"type":"memory_20250818","name":"memory","cache_control":{"type":"ephemeral"}})
        );
    }

    #[test]
    fn structured_output_tool_takes_marker_and_typed_entry_unchanged() {
        let mut cfg = cfg();
        cfg.cache_strategy = crate::settings::CacheStrategy::Tools;
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![memory_def()];
        req.model_settings.response_format = Some(ResponseFormat::JsonSchema {
            name: "Person".to_owned(),
            schema: serde_json::json!({"type": "object"}),
            strict: false,
        });
        let p = build_body(&cfg, &req, OutputPath::ForcedTool).unwrap();
        let tools = p.body["tools"].as_array().unwrap();
        let last = tools.last().unwrap();
        assert_eq!(last["name"], "__paigasus_structured_output__");
        assert_eq!(
            last["cache_control"],
            serde_json::json!({"type":"ephemeral"})
        );
        assert_eq!(
            tools[0],
            serde_json::json!({"type":"memory_20250818","name":"memory"})
        );
    }

    #[test]
    fn builder_opt_out_reaches_body() {
        let mut cfg = cfg();
        cfg.native_tool_types = false;
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![memory_def()];
        let p = build_body(&cfg, &req, OutputPath::ForcedTool).unwrap();
        assert!(p.body["tools"][0].get("input_schema").is_some());
        assert!(p.body["tools"][0].get("type").is_none());
    }

    #[test]
    fn public_setter_opt_out_reaches_body() {
        crate::test_support::install_crypto_provider();
        let cfg = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-test")
            .native_tool_types(false)
            .build_config()
            .unwrap();
        assert!(!cfg.native_tool_types);
        let mut req = ModelRequest::new();
        req.messages = vec![user_text("hi")];
        req.tools = vec![memory_def()];
        let p = build_body(&cfg, &req, OutputPath::ForcedTool).unwrap();
        assert!(p.body["tools"][0].get("input_schema").is_some());
        assert!(p.body["tools"][0].get("type").is_none());
    }

    #[test]
    fn native_tool_types_defaults_to_true() {
        assert!(cfg().native_tool_types);
    }
}

/// The per-request cache hint (`ModelSettings.cache`) in the request body.
#[cfg(test)]
mod cache_hint {
    use super::*;
    use crate::builder::AnthropicModelBuilder;
    use crate::provider_data::{part, AnthropicData, ThinkingBlock};
    use crate::settings::CacheStrategy;
    use paigasus_helikon_core::{
        CacheBreakpoints, CacheHint, CacheTtl, ContentPart, Item, ModelRequest, ToolDef,
    };
    use request::BlockRef;

    fn cfg(strategy: CacheStrategy, thinking: ExtendedThinking) -> Config {
        crate::test_support::install_crypto_provider();
        AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-test")
            .cache_strategy(strategy)
            .extended_thinking(thinking)
            .build_config()
            .unwrap()
    }

    fn plain_cfg() -> Config {
        cfg(CacheStrategy::None, ExtendedThinking::Disabled)
    }

    fn body(cfg: &Config, items: Vec<Item>, tools: usize, hint: Option<CacheHint>) -> Value {
        let mut req = ModelRequest::new();
        req.messages = items;
        req.tools = (0..tools)
            .map(|n| ToolDef::new(format!("tool_{n}"), "", json!({"type": "object"})))
            .collect();
        req.model_settings.cache = hint;
        build_body(cfg, &req, OutputPath::ForcedTool).unwrap().body
    }

    fn hint(breakpoints: CacheBreakpoints) -> Option<CacheHint> {
        Some(CacheHint::new(breakpoints, CacheTtl::FiveMinutes))
    }

    fn five() -> Value {
        json!({"type": "ephemeral"})
    }

    /// Every `cache_control` value in `value`, with its JSON pointer path.
    fn markers(value: &Value) -> Vec<(String, Value)> {
        fn walk(value: &Value, path: &str, out: &mut Vec<(String, Value)>) {
            match value {
                Value::Object(map) => {
                    for (k, v) in map {
                        if k == "cache_control" {
                            out.push((path.to_owned(), v.clone()));
                        } else {
                            walk(v, &format!("{path}/{k}"), out);
                        }
                    }
                }
                Value::Array(arr) => {
                    for (i, v) in arr.iter().enumerate() {
                        walk(v, &format!("{path}/{i}"), out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(value, "", &mut out);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn paths(value: &Value) -> Vec<String> {
        markers(value).into_iter().map(|(p, _)| p).collect()
    }

    fn user(t: &str) -> Item {
        Item::UserMessage {
            content: vec![ContentPart::Text { text: t.to_owned() }],
        }
    }

    fn asst(t: &str) -> Item {
        Item::AssistantMessage {
            content: vec![ContentPart::Text { text: t.to_owned() }],
            agent: None,
        }
    }

    fn sys(t: &str) -> Item {
        Item::System {
            content: vec![ContentPart::Text { text: t.to_owned() }],
        }
    }

    #[test]
    fn hint_system_only_five_minutes() {
        let b = body(
            &plain_cfg(),
            vec![sys("S"), user("q"), asst("a")],
            2,
            hint(CacheBreakpoints::none().with_system()),
        );
        assert_eq!(markers(&b), vec![("/system/0".to_owned(), five())]);
    }

    #[test]
    fn hint_one_hour_writes_ttl_on_every_marker() {
        let all = CacheBreakpoints::none()
            .with_system()
            .with_last_message()
            .with_after_message(2);
        let b = body(
            &plain_cfg(),
            vec![sys("S"), user("q"), asst("a"), user("new")],
            2,
            Some(CacheHint::new(all, CacheTtl::OneHour)),
        );
        let found = markers(&b);
        assert_eq!(
            paths(&b),
            [
                "/messages/1/content/0",
                "/messages/2/content/0",
                "/system/0"
            ]
        );
        for (_, m) in found {
            assert_eq!(m, json!({"type": "ephemeral", "ttl": "1h"}));
        }
    }

    #[test]
    fn hint_last_message_only() {
        let b = body(
            &plain_cfg(),
            vec![sys("S"), user("q"), asst("a"), user("new")],
            2,
            hint(CacheBreakpoints::none().with_last_message()),
        );
        assert_eq!(
            markers(&b),
            vec![("/messages/2/content/0".to_owned(), five())]
        );
    }

    #[test]
    fn hint_after_message_marks_end_of_stored_history() {
        let b = body(
            &plain_cfg(),
            vec![user("q"), asst("a"), user("new")],
            0,
            hint(CacheBreakpoints::none().with_after_message(1)),
        );
        assert_eq!(b["messages"][1]["content"][0]["text"], "a");
        assert_eq!(
            markers(&b),
            vec![("/messages/1/content/0".to_owned(), five())]
        );
    }

    #[test]
    fn hint_overrides_instance_strategy() {
        let b = body(
            &cfg(CacheStrategy::Tools, ExtendedThinking::Disabled),
            vec![user("q"), asst("a"), user("new")],
            2,
            hint(CacheBreakpoints::none().with_last_message()),
        );
        for tool in b["tools"].as_array().unwrap() {
            assert!(tool.get("cache_control").is_none(), "{tool}");
        }
        assert_eq!(paths(&b), ["/messages/2/content/0"]);
    }

    #[test]
    fn hint_with_no_breakpoints_sets_no_marker() {
        let b = body(
            &cfg(CacheStrategy::SystemAndTools, ExtendedThinking::Disabled),
            vec![sys("S"), user("q"), asst("a"), user("new")],
            2,
            hint(CacheBreakpoints::none()),
        );
        assert!(markers(&b).is_empty(), "{b}");
        assert!(!b.to_string().contains("cache_control"));
    }

    /// The body that `CacheStrategy::LastTurn` gave before SMA-882 for the
    /// history of `baseline_last_turn_cache` (its `insta` snapshot).
    #[test]
    fn no_hint_keeps_instance_strategy() {
        let items = vec![
            user("q"),
            Item::AssistantMessage {
                content: vec![
                    ContentPart::Reasoning {
                        text: "r".to_owned(),
                    },
                    ContentPart::Text {
                        text: "t".to_owned(),
                    },
                ],
                agent: None,
            },
            Item::ToolCall {
                call_id: "tu_1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            },
            Item::ToolResult {
                call_id: "tu_1".to_owned(),
                content: vec![ContentPart::Text {
                    text: "pong".to_owned(),
                }],
            },
            asst("done"),
        ];
        let golden = json!({
            "max_tokens": 32768,
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "q"}]},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "t"},
                    {"type": "tool_use", "id": "tu_1", "name": "ping", "input": {}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "tu_1", "content": "pong"},
                ]},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "done", "cache_control": {"type": "ephemeral"}},
                ]},
            ],
            "model": "claude-sonnet-4-6",
            "stream": true,
        });
        let b = body(
            &cfg(CacheStrategy::LastTurn, ExtendedThinking::Disabled),
            items,
            0,
            None,
        );
        assert_eq!(b, golden);
    }

    #[test]
    fn never_more_than_four_markers() {
        let items = || vec![sys("S"), user("q"), asst("a"), user("new")];
        let last = items().len() - 1;
        for system in [false, true] {
            for last_message in [false, true] {
                for after in [false, true] {
                    for ttl in [CacheTtl::FiveMinutes, CacheTtl::OneHour] {
                        let mut bp = CacheBreakpoints::none();
                        if system {
                            bp = bp.with_system();
                        }
                        if last_message {
                            bp = bp.with_last_message();
                        }
                        if after {
                            bp = bp.with_after_message(last);
                        }
                        let b = body(&plain_cfg(), items(), 2, Some(CacheHint::new(bp, ttl)));
                        let found = markers(&b);
                        assert!(found.len() <= 4, "{bp:?} {ttl:?}: {found:?}");
                        let on_messages = found
                            .iter()
                            .filter(|(p, _)| p.starts_with("/messages"))
                            .count();
                        let want = usize::from(last_message || after);
                        assert_eq!(on_messages, want, "{bp:?} {ttl:?}: {found:?}");
                        assert_eq!(found.len(), want + usize::from(system));
                    }
                }
            }
        }
        // With no system text and no tools, all three rules land on the one
        // last block, so the body holds exactly one marker.
        let all = CacheBreakpoints::none()
            .with_system()
            .with_last_message()
            .with_after_message(0);
        let b = body(&plain_cfg(), vec![user("q")], 0, hint(all));
        assert_eq!(
            markers(&b),
            vec![("/messages/0/content/0".to_owned(), five())]
        );
    }

    #[test]
    fn after_message_skips_trailing_thinking_block() {
        let thinking_last = Item::AssistantMessage {
            content: vec![
                ContentPart::Text {
                    text: "a".to_owned(),
                },
                part(
                    AnthropicData::Text {
                        index: 0,
                        bytes: None,
                    },
                    None,
                ),
                part(
                    AnthropicData::Block {
                        index: 1,
                        block: ThinkingBlock::Thinking {
                            thinking: "t".to_owned(),
                            signature: "SIG_FAKE_1".to_owned(),
                        },
                    },
                    None,
                ),
            ],
            agent: None,
        };
        let b = body(
            &cfg(CacheStrategy::None, ExtendedThinking::Adaptive),
            vec![user("q"), thinking_last, user("new")],
            0,
            hint(CacheBreakpoints::none().with_after_message(1)),
        );
        let blocks = &b["messages"][1]["content"];
        assert_eq!(blocks[0]["type"], "text", "{b}");
        assert_eq!(blocks[1]["type"], "thinking", "{b}");
        assert_eq!(
            markers(&b),
            vec![("/messages/1/content/0".to_owned(), five())]
        );
    }

    /// Each text piece of a split message (SMA-854) keeps the item index of
    /// its source message, so it counts for that item only.
    #[test]
    fn after_message_counts_split_pieces_for_their_own_item() {
        let split = || Item::AssistantMessage {
            content: vec![
                ContentPart::Text {
                    text: "ab".to_owned(),
                },
                part(
                    AnthropicData::Block {
                        index: 0,
                        block: ThinkingBlock::Thinking {
                            thinking: "t".to_owned(),
                            signature: "SIG_FAKE_1".to_owned(),
                        },
                    },
                    None,
                ),
                part(
                    AnthropicData::Text {
                        index: 1,
                        bytes: Some(1),
                    },
                    None,
                ),
                part(
                    AnthropicData::Text {
                        index: 2,
                        bytes: Some(1),
                    },
                    None,
                ),
            ],
            agent: None,
        };
        let adaptive = cfg(CacheStrategy::None, ExtendedThinking::Adaptive);
        let at = |i| {
            body(
                &adaptive,
                vec![user("q"), split(), user("new")],
                0,
                hint(CacheBreakpoints::none().with_after_message(i)),
            )
        };
        let b = at(1);
        let blocks = &b["messages"][1]["content"];
        assert_eq!(blocks[0]["type"], "thinking", "{b}");
        assert_eq!(blocks[1]["text"], "a", "{b}");
        assert_eq!(blocks[2]["text"], "b", "{b}");
        assert_eq!(paths(&b), ["/messages/1/content/2"]);
        assert_eq!(paths(&at(0)), ["/messages/0/content/0"]);
    }

    #[test]
    fn after_message_on_tool_result_marks_tool_result_not_next_user_text() {
        let items = vec![
            user("q"),
            asst("a"),
            Item::ToolCall {
                call_id: "tu_1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            },
            Item::ToolResult {
                call_id: "tu_1".to_owned(),
                content: vec![ContentPart::Text {
                    text: "pong".to_owned(),
                }],
            },
            user("new"),
        ];
        let b = body(
            &plain_cfg(),
            items,
            0,
            hint(CacheBreakpoints::none().with_after_message(3)),
        );
        let merged = &b["messages"][2]["content"];
        assert_eq!(merged[0]["type"], "tool_result", "{b}");
        assert_eq!(merged[1]["text"], "new", "{b}");
        assert_eq!(
            markers(&b),
            vec![("/messages/2/content/0".to_owned(), five())]
        );
    }

    #[test]
    fn after_message_on_second_of_two_tool_results_marks_last_tool_result() {
        let call = |id: &str| Item::ToolCall {
            call_id: id.to_owned(),
            name: "ping".to_owned(),
            args: json!({}),
        };
        let result = |id: &str| Item::ToolResult {
            call_id: id.to_owned(),
            content: vec![ContentPart::Text {
                text: "pong".to_owned(),
            }],
        };
        let items = vec![
            user("q"),
            call("tu_1"),
            call("tu_2"),
            result("tu_1"),
            result("tu_2"),
            user("new"),
        ];
        let b = body(
            &plain_cfg(),
            items,
            0,
            hint(CacheBreakpoints::none().with_after_message(4)),
        );
        let merged = &b["messages"][2]["content"];
        assert_eq!(merged[0]["type"], "tool_result", "{b}");
        assert_eq!(merged[1]["type"], "tool_result", "{b}");
        assert_eq!(merged[2]["text"], "new", "{b}");
        assert_eq!(
            markers(&b),
            vec![("/messages/2/content/1".to_owned(), five())]
        );
    }

    #[test]
    fn after_message_out_of_range_sets_no_breakpoint() {
        let b = body(
            &plain_cfg(),
            vec![user("q"), asst("a")],
            0,
            hint(CacheBreakpoints::none().with_after_message(5)),
        );
        assert!(markers(&b).is_empty(), "{b}");
    }

    #[test]
    fn after_message_on_dropped_item_marks_previous_block() {
        let two_texts = Item::UserMessage {
            content: vec![
                ContentPart::Text {
                    text: "q1".to_owned(),
                },
                ContentPart::Text {
                    text: "q2".to_owned(),
                },
            ],
        };
        let b = body(
            &plain_cfg(),
            vec![two_texts, asst("  "), user("new")],
            0,
            hint(CacheBreakpoints::none().with_after_message(1)),
        );
        assert_eq!(b["messages"][0]["content"][1]["text"], "q2", "{b}");
        assert_eq!(
            markers(&b),
            vec![("/messages/0/content/1".to_owned(), five())]
        );
    }

    #[test]
    fn system_breakpoint_without_system_marks_last_tool() {
        let b = body(
            &plain_cfg(),
            vec![user("q")],
            2,
            hint(CacheBreakpoints::none().with_system()),
        );
        assert!(b.get("system").is_none());
        assert_eq!(markers(&b), vec![("/tools/1".to_owned(), five())]);
    }

    #[test]
    fn prefix_ends_matches_items_for_plain_history() {
        let out = request::translate_messages(&[user("q"), asst("a"), user("r"), asst("b")]);
        let want: Vec<Option<BlockRef>> = (0..4)
            .map(|i| {
                Some(BlockRef {
                    message: i,
                    block: 0,
                })
            })
            .collect();
        assert_eq!(out.prefix_ends, want);
    }

    #[test]
    fn prefix_ends_of_merged_tool_result_and_user_text() {
        let out = request::translate_messages(&[
            user("q"),
            Item::ToolCall {
                call_id: "tu_1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            },
            Item::ToolResult {
                call_id: "tu_1".to_owned(),
                content: vec![],
            },
            user("new"),
        ]);
        let at = |message, block| Some(BlockRef { message, block });
        assert_eq!(
            out.prefix_ends,
            vec![at(0, 0), at(1, 0), at(2, 0), at(2, 1)]
        );
    }

    #[test]
    fn prefix_ends_is_none_before_the_first_block() {
        let out = request::translate_messages(&[sys("S"), user("q")]);
        assert_eq!(
            out.prefix_ends,
            vec![
                None,
                Some(BlockRef {
                    message: 0,
                    block: 0
                })
            ]
        );
    }
}

/// Request bodies recorded from the code before SMA-840.
/// Each history has no Anthropic provider data, so its body must not change.
/// Exception: SMA-836 changed `baseline_nested_open_round`, because the API
/// rejected the old body (a user turn without the result of `t2`).
#[cfg(test)]
mod baseline {
    use super::*;
    use crate::builder::AnthropicModelBuilder;
    use crate::settings::CacheStrategy;
    use paigasus_helikon_core::{ContentPart, Item, ModelRequest};

    fn builder() -> AnthropicModelBuilder {
        crate::test_support::install_crypto_provider();
        AnthropicModelBuilder::new("claude-sonnet-4-6").api_key("sk-test")
    }

    fn default_cfg() -> Config {
        builder().build_config().unwrap()
    }

    /// Build the request body for `items` and return it as JSON.
    fn baseline_body(cfg: &Config, items: Vec<Item>) -> serde_json::Value {
        let mut req = ModelRequest::new();
        req.messages = items;
        build_body(cfg, &req, OutputPath::ForcedTool).unwrap().body
    }

    fn text(t: &str) -> ContentPart {
        ContentPart::Text { text: t.to_owned() }
    }

    fn reasoning(t: &str) -> ContentPart {
        ContentPart::Reasoning { text: t.to_owned() }
    }

    fn user(t: &str) -> Item {
        Item::UserMessage {
            content: vec![text(t)],
        }
    }

    fn asst(t: &str) -> Item {
        asst_parts(vec![text(t)])
    }

    fn asst_parts(content: Vec<ContentPart>) -> Item {
        Item::AssistantMessage {
            content,
            agent: None,
        }
    }

    fn call(id: &str) -> Item {
        Item::ToolCall {
            call_id: id.into(),
            name: "ping".into(),
            args: json!({}),
        }
    }

    fn result(id: &str) -> Item {
        Item::ToolResult {
            call_id: id.into(),
            content: vec![text("pong")],
        }
    }

    fn use_part(id: &str) -> ContentPart {
        ContentPart::ToolUse {
            call_id: id.into(),
            name: "ping".into(),
            args: json!({}),
        }
    }

    fn tool_loop_items() -> Vec<Item> {
        vec![
            user("q"),
            asst_parts(vec![reasoning("r"), text("t")]),
            call("tu_1"),
            result("tu_1"),
            asst("done"),
        ]
    }

    #[test]
    fn baseline_text_turns() {
        let items = vec![user("q"), asst("a"), user("r")];
        insta::assert_json_snapshot!("baseline_text_turns", baseline_body(&default_cfg(), items));
    }

    #[test]
    fn baseline_accumulator_tool_loop() {
        insta::assert_json_snapshot!(
            "baseline_accumulator_tool_loop",
            baseline_body(&default_cfg(), tool_loop_items())
        );
    }

    #[test]
    fn baseline_nested_open_round() {
        // SMA-836 changed this snapshot: the API rejected the old body.
        let items = vec![
            user("q"),
            asst_parts(vec![use_part("t1"), use_part("t2")]),
            result("t1"),
            asst_parts(vec![text("b"), use_part("t3")]),
            result("t2"),
            result("t3"),
        ];
        insta::assert_json_snapshot!(
            "baseline_nested_open_round",
            baseline_body(&default_cfg(), items)
        );
    }

    #[test]
    fn baseline_handoff_transcript() {
        let items = vec![
            user("q"),
            asst_parts(vec![reasoning("r")]),
            user("You are now handling a transferred conversation. Continue assisting the user."),
        ];
        insta::assert_json_snapshot!(
            "baseline_handoff_transcript",
            baseline_body(&default_cfg(), items)
        );
    }

    #[test]
    fn baseline_transfer_split() {
        let items = vec![
            user("q"),
            asst_parts(vec![text("t")]),
            call("a"),
            result("a"),
            call("b"),
            result("b"),
        ];
        insta::assert_json_snapshot!(
            "baseline_transfer_split",
            baseline_body(&default_cfg(), items)
        );
    }

    #[test]
    fn baseline_foreign_provider_data() {
        let pd = || ContentPart::ProviderData {
            provider: "gemini".to_owned(),
            call_id: None,
            data: json!({"sig": "SIG_A"}),
        };
        let items = vec![
            Item::UserMessage {
                content: vec![text("q"), pd()],
            },
            asst_parts(vec![pd()]),
            asst_parts(vec![text("a"), pd()]),
        ];
        insta::assert_json_snapshot!(
            "baseline_foreign_provider_data",
            baseline_body(&default_cfg(), items)
        );
    }

    #[test]
    fn baseline_last_turn_cache() {
        let cfg = builder()
            .cache_strategy(CacheStrategy::LastTurn)
            .build_config()
            .unwrap();
        insta::assert_json_snapshot!(
            "baseline_last_turn_cache",
            baseline_body(&cfg, tool_loop_items())
        );
    }

    #[test]
    fn baseline_thinking_enabled() {
        let cfg = builder()
            .extended_thinking(ExtendedThinking::Enabled {
                budget_tokens: 2048,
            })
            .build_config()
            .unwrap();
        insta::assert_json_snapshot!(
            "baseline_thinking_enabled",
            baseline_body(&cfg, tool_loop_items())
        );
    }
}

#[cfg(test)]
mod round_trip {
    use super::*;
    use crate::builder::AnthropicModelBuilder;
    use crate::sse::{AnthropicEvent, ContentBlockDelta, ContentBlockHead};
    use crate::stream::MessageTranslator;
    use paigasus_helikon_core::{
        AgentEvent, ContentPart, Item, ModelEvent, ModelRequest, ModelTurnAccumulator,
        SessionRecorder,
    };

    /// `Adaptive`, because `Disabled` sends no thinking block back.
    fn cfg() -> Config {
        crate::test_support::install_crypto_provider();
        AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-test")
            .extended_thinking(ExtendedThinking::Adaptive)
            .build_config()
            .unwrap()
    }

    fn translate_events(events: Vec<AnthropicEvent>) -> Vec<ModelEvent> {
        let mut t = MessageTranslator::new(false);
        let mut out = Vec::new();
        for e in events {
            for item in t.consume(e).unwrap() {
                out.push(item.unwrap());
            }
        }
        for last in t.finish() {
            out.push(last.unwrap());
        }
        out
    }

    fn fixture_events(fixture: &str) -> Vec<ModelEvent> {
        let events = fixture
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .map(|j| serde_json::from_str(j).unwrap())
            .collect();
        translate_events(events)
    }

    fn items_of(events: &[ModelEvent]) -> Vec<Item> {
        let mut acc = ModelTurnAccumulator::new("root");
        for e in events {
            acc.observe(e);
        }
        // Hand-built event lists end before the stream's own `Finish`.
        if !acc.finish_seen() {
            acc.observe(&ModelEvent::Finish {
                reason: paigasus_helikon_core::FinishReason::ToolCalls,
            });
        }
        acc.finish().unwrap().items
    }

    /// The items of one fixture turn, and the events they came from.
    fn turn_items(fixture: &str) -> (Vec<Item>, Vec<ModelEvent>) {
        let events = fixture_events(fixture);
        (items_of(&events), events)
    }

    fn joined(events: &[ModelEvent], reasoning: bool) -> String {
        events
            .iter()
            .filter_map(|e| match e {
                ModelEvent::ReasoningDelta { text } if reasoning => Some(text.as_str()),
                ModelEvent::TokenDelta { text } if !reasoning => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn user_q() -> Item {
        Item::UserMessage {
            content: vec![ContentPart::Text { text: "q".into() }],
        }
    }

    fn results_for(items: &[Item]) -> Vec<Item> {
        items
            .iter()
            .filter_map(|i| match i {
                Item::ToolCall { call_id, .. } => Some(Item::ToolResult {
                    call_id: call_id.clone(),
                    content: vec![ContentPart::Text {
                        text: "{\"ok\":true}".into(),
                    }],
                }),
                _ => None,
            })
            .collect()
    }

    fn body_of(messages: Vec<Item>) -> Value {
        let mut req = ModelRequest::new();
        req.messages = messages;
        build_body(&cfg(), &req, OutputPath::ForcedTool)
            .unwrap()
            .body
    }

    fn turn2_body(items: &[Item]) -> Value {
        let mut messages = vec![user_q()];
        messages.extend(items.iter().cloned());
        messages.extend(results_for(items));
        body_of(messages)
    }

    /// The content of the first assistant message of a body.
    fn assistant_content(body: &Value) -> Value {
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "assistant")
            .unwrap_or_else(|| panic!("no assistant message in {body}"))["content"]
            .clone()
    }

    fn has_provider_data(items: &[Item]) -> bool {
        items.iter().any(|i| match i {
            Item::AssistantMessage { content, .. } => content
                .iter()
                .any(|p| matches!(p, ContentPart::ProviderData { .. })),
            _ => false,
        })
    }

    fn thinking(text: &str, sig: &str) -> Value {
        json!({"type": "thinking", "thinking": text, "signature": sig})
    }

    fn tool_use(id: &str, input: Value) -> Value {
        json!({"type": "tool_use", "id": id, "name": "lookup_city_code", "input": input})
    }

    fn call_id(items: &[Item]) -> String {
        items
            .iter()
            .find_map(|i| match i {
                Item::ToolCall { call_id, .. } => Some(call_id.clone()),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn thinking_text_tool_use_round_trip() {
        let (items, events) = turn_items(include_str!(
            "../../tests/fixtures/thinking_text_tool_use.txt"
        ));
        let body = turn2_body(&items);
        assert_eq!(
            assistant_content(&body),
            json!([
                thinking(&joined(&events, true), "SIG_FAKE_1"),
                {"type": "text", "text": joined(&events, false)},
                tool_use(&call_id(&items), json!({"city": "Paris"})),
            ]),
            "{body}"
        );
    }

    #[test]
    fn redacted_round_trip() {
        let (items, events) = turn_items(include_str!(
            "../../tests/fixtures/redacted_thinking_tool_use.txt"
        ));
        let body = turn2_body(&items);
        assert_eq!(
            assistant_content(&body),
            json!([
                {"type": "redacted_thinking", "data": "REDACTED_FAKE_1"},
                {"type": "redacted_thinking", "data": "REDACTED_FAKE_2"},
                {"type": "text", "text": joined(&events, false)},
                tool_use(&call_id(&items), json!({"city": "Paris"})),
            ]),
            "{body}"
        );
    }

    #[test]
    fn empty_thinking_round_trip() {
        let (items, events) = turn_items(include_str!(
            "../../tests/fixtures/empty_thinking_tool_use.txt"
        ));
        let body = turn2_body(&items);
        assert_eq!(
            assistant_content(&body),
            json!([
                thinking("", "SIG_FAKE_1"),
                {"type": "text", "text": joined(&events, false)},
                tool_use(&call_id(&items), json!({"city": "Paris"})),
            ]),
            "{body}"
        );
    }

    #[test]
    fn interleaved_round_trip() {
        let (items, _events) = turn_items(include_str!(
            "../../tests/fixtures/interleaved_thinking.txt"
        ));
        let body = turn2_body(&items);
        let content = assistant_content(&body);
        let blocks = content.as_array().unwrap();
        assert_eq!(blocks.len(), 4, "{body}");
        assert_eq!(blocks[0]["type"], "thinking", "{body}");
        assert_eq!(blocks[0]["signature"], "SIG_FAKE_1", "{body}");
        assert_eq!(blocks[1]["type"], "tool_use", "{body}");
        assert_eq!(blocks[1]["id"], "toolu_fake_b", "{body}");
        assert_eq!(blocks[2]["type"], "thinking", "{body}");
        assert_eq!(blocks[2]["signature"], "SIG_FAKE_2", "{body}");
        assert_eq!(blocks[3]["type"], "tool_use", "{body}");
        assert_eq!(blocks[3]["id"], "toolu_fake_a", "{body}");
    }

    #[test]
    fn unsigned_round_trip() {
        let (items, _events) = turn_items(include_str!(
            "../../tests/fixtures/unsigned_thinking_tool_use.txt"
        ));
        assert!(!has_provider_data(&items), "{items:?}");
        let body = turn2_body(&items);
        // The request field `thinking` is set by `Adaptive`; the blocks are not.
        assert!(
            !body["messages"].to_string().contains("\"thinking\":"),
            "{body}"
        );
        assert!(
            !assistant_content(&body)
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["type"] == "thinking"),
            "{body}"
        );
        assert!(
            assistant_content(&body)
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["type"] == "tool_use" && b["id"] == "toolu_fake_c"),
            "the tool_use block is still sent: {body}"
        );
    }

    #[test]
    fn no_thinking_turn_writes_no_provider_data() {
        let continuation = include_str!("../../tests/fixtures/tool_use_then_continuation.txt");
        // The fixture holds two messages; split it at each `message_start`.
        let mut parts: Vec<String> = Vec::new();
        for line in continuation.lines() {
            // Skip SSE comment lines (the provenance header) and the blank
            // line that ends the header, so they never start a part.
            if line.starts_with(':') || (parts.is_empty() && line.is_empty()) {
                continue;
            }
            if line == "event: message_start" || parts.is_empty() {
                parts.push(String::new());
            }
            let last = parts.last_mut().unwrap();
            last.push_str(line);
            last.push('\n');
        }
        assert_eq!(parts.len(), 2, "two messages in the fixture");
        for part in &parts {
            let (items, _) = turn_items(part);
            assert!(!has_provider_data(&items), "{items:?}");
        }
        let (items, _) = turn_items(include_str!("../../tests/fixtures/parallel_tool_use.txt"));
        assert!(!has_provider_data(&items), "{items:?}");
    }

    fn start(index: u32, head: ContentBlockHead) -> AnthropicEvent {
        AnthropicEvent::ContentBlockStart {
            index,
            content_block: head,
        }
    }

    fn delta(index: u32, d: ContentBlockDelta) -> AnthropicEvent {
        AnthropicEvent::ContentBlockDelta { index, delta: d }
    }

    fn stop(index: u32) -> AnthropicEvent {
        AnthropicEvent::ContentBlockStop { index }
    }

    fn thinking_block(index: u32, sig: &str) -> Vec<AnthropicEvent> {
        vec![
            start(
                index,
                ContentBlockHead::Thinking {
                    thinking: String::new(),
                    signature: String::new(),
                },
            ),
            delta(
                index,
                ContentBlockDelta::SignatureDelta {
                    signature: sig.to_owned(),
                },
            ),
            stop(index),
        ]
    }

    fn text_block(index: u32, text: &str) -> Vec<AnthropicEvent> {
        vec![
            start(index, ContentBlockHead::Text),
            delta(
                index,
                ContentBlockDelta::TextDelta {
                    text: text.to_owned(),
                },
            ),
            stop(index),
        ]
    }

    fn tool_block(index: u32, id: &str) -> Vec<AnthropicEvent> {
        vec![
            start(
                index,
                ContentBlockHead::ToolUse {
                    id: id.to_owned(),
                    name: "lookup_city_code".to_owned(),
                    input: json!({}),
                },
            ),
            delta(
                index,
                ContentBlockDelta::InputJsonDelta {
                    partial_json: "{}".to_owned(),
                },
            ),
            stop(index),
        ]
    }

    /// The events of `[Th0, Text "A"(1), tu_x(2), Th3, Text "B"(4), tu_y(5)]`.
    fn two_text_blocks_events() -> Vec<AnthropicEvent> {
        let mut events = Vec::new();
        events.extend(thinking_block(0, "SIG_FAKE_1"));
        events.extend(text_block(1, "A"));
        events.extend(tool_block(2, "tu_x"));
        events.extend(thinking_block(3, "SIG_FAKE_2"));
        events.extend(text_block(4, "B"));
        events.extend(tool_block(5, "tu_y"));
        events.push(AnthropicEvent::MessageStop);
        events
    }

    /// `(type, signature or text or id)` for each block of `content`.
    fn shape_of(content: &Value) -> Vec<(String, String)> {
        content
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                let kind = b["type"].as_str().unwrap().to_owned();
                let key = match kind.as_str() {
                    "thinking" => b["signature"].as_str().unwrap().to_owned(),
                    "text" => b["text"].as_str().unwrap().to_owned(),
                    _ => b["id"].as_str().unwrap().to_owned(),
                };
                (kind, key)
            })
            .collect()
    }

    fn shape(want: &[(&str, &str)]) -> Vec<(String, String)> {
        want.iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    }

    #[test]
    fn two_text_blocks_go_back_at_their_own_positions() {
        let items = items_of(&translate_events(two_text_blocks_events()));
        let body = turn2_body(&items);
        let content = assistant_content(&body);
        let want = shape(&[
            ("thinking", "SIG_FAKE_1"),
            ("text", "A"),
            ("tool_use", "tu_x"),
            ("thinking", "SIG_FAKE_2"),
            ("text", "B"),
            ("tool_use", "tu_y"),
        ]);
        assert_eq!(shape_of(&content), want, "{body}");
    }

    /// The synthesized structured-output tool sends its JSON as text, so
    /// the text is longer than the sum of the text blocks. The replay falls
    /// back to one joined text block.
    #[test]
    fn structured_output_text_falls_back() {
        let mut events = Vec::new();
        events.extend(thinking_block(0, "SIG_FAKE_1"));
        events.extend(text_block(1, "A"));
        events.extend(thinking_block(2, "SIG_FAKE_2"));
        events.push(start(
            3,
            ContentBlockHead::ToolUse {
                id: "tu_synth".to_owned(),
                name: crate::translate::response_format::SYNTHESIZED_TOOL_NAME.to_owned(),
                input: json!({}),
            },
        ));
        events.push(delta(
            3,
            ContentBlockDelta::InputJsonDelta {
                partial_json: "{}".to_owned(),
            },
        ));
        events.push(stop(3));
        events.extend(text_block(4, "B"));
        events.push(AnthropicEvent::MessageStop);
        let mut t = MessageTranslator::new(true);
        let mut out = Vec::new();
        for e in events {
            for item in t.consume(e).unwrap() {
                out.push(item.unwrap());
            }
        }
        out.extend(t.finish().into_iter().map(Result::unwrap));
        // A later user turn, so that the assistant message is not the last
        // one and keeps its thinking blocks.
        let mut messages = vec![user_q()];
        messages.extend(items_of(&out));
        messages.push(user_q());
        let body = body_of(messages);
        let content = assistant_content(&body);
        let texts: Vec<&Value> = content
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["type"] == "text")
            .collect();
        assert_eq!(texts.len(), 1, "one joined text block: {body}");
        assert_eq!(
            shape_of(&content),
            shape(&[
                ("thinking", "SIG_FAKE_1"),
                ("text", "A{}B"),
                ("thinking", "SIG_FAKE_2"),
            ]),
            "{body}"
        );
    }

    /// Record a user turn and the items through a session, then project.
    fn session_messages(items: &[Item]) -> Vec<Item> {
        let mut recorder = SessionRecorder::new("root");
        recorder.record_input(&[user_q()]);
        for item in items {
            match item {
                Item::AssistantMessage { .. } => {
                    recorder.observe(&AgentEvent::MessageOutput { item: item.clone() })
                }
                Item::ToolCall { .. } => {
                    recorder.observe(&AgentEvent::ToolCallItem { item: item.clone() })
                }
                _ => {}
            }
        }
        for result in results_for(items) {
            recorder.observe(&AgentEvent::ToolOutputItem { item: result });
        }
        paigasus_helikon_core::project(&recorder.drain()).messages
    }

    #[test]
    fn session_projection_round_trip() {
        let cases = [
            (
                turn_items(include_str!(
                    "../../tests/fixtures/thinking_text_tool_use.txt"
                ))
                .0,
                false,
            ),
            (
                turn_items(include_str!(
                    "../../tests/fixtures/interleaved_thinking.txt"
                ))
                .0,
                false,
            ),
            (
                // SMA-854: the session keeps `bytes`, so the projected body
                // splits the text as the direct body does.
                items_of(&translate_events(two_text_blocks_events())),
                true,
            ),
        ];
        for (items, expect_split) in &cases {
            let direct = assistant_content(&turn2_body(items));
            assert!(
                direct
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|b| b["type"] == "thinking"),
                "direct body must carry thinking: {direct}"
            );
            let projected = body_of(session_messages(items));
            assert_eq!(assistant_content(&projected), direct, "{projected}");
            if *expect_split {
                let texts = direct
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .count();
                assert_eq!(texts, 2, "the projected body splits: {projected}");
            }
        }
    }
}

#[cfg(test)]
mod native {
    use super::*;
    use crate::builder::AnthropicModelBuilder;
    use crate::policy::NativeNotice;
    use crate::settings::{CacheStrategy, Effort};
    use native_schema::native_output_schema;
    use paigasus_helikon_core::{ResponseFormat, ToolDef};

    const SYNTH: &str = "__paigasus_structured_output__";

    fn cfg_for(model: &str, thinking: ExtendedThinking) -> Config {
        crate::test_support::install_crypto_provider();
        AnthropicModelBuilder::new(model)
            .api_key("sk-test")
            .extended_thinking(thinking)
            .build_config()
            .unwrap()
    }

    fn cfg() -> Config {
        cfg_for("claude-sonnet-4-6", ExtendedThinking::Disabled)
    }

    fn user(s: &str) -> Item {
        Item::UserMessage {
            content: vec![ContentPart::Text { text: s.to_owned() }],
        }
    }

    fn schema() -> Value {
        json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]})
    }

    fn json_schema() -> ResponseFormat {
        ResponseFormat::JsonSchema {
            name: "Person".to_owned(),
            schema: schema(),
            strict: true,
        }
    }

    fn tool(name: &str) -> ToolDef {
        ToolDef::new(name, "d", json!({"type": "object"}))
    }

    fn req(
        rf: Option<ResponseFormat>,
        tc: Option<ToolChoice>,
        tools: Vec<ToolDef>,
    ) -> ModelRequest {
        let mut r = ModelRequest::new();
        r.messages = vec![user("hi")];
        r.tools = tools;
        r.model_settings.response_format = rf;
        r.model_settings.tool_choice = tc;
        r
    }

    fn native(r: &ModelRequest) -> Result<PreparedRequest, ModelError> {
        build_body(&cfg(), r, OutputPath::Native)
    }

    fn assert_no_forced(body: &Value) {
        let t = body["tool_choice"]["type"].as_str();
        assert!(!matches!(t, Some("any") | Some("tool")), "forced: {body}");
        if let Some(tools) = body["tools"].as_array() {
            assert!(tools.iter().all(|t| t["name"] != SYNTH), "synth: {body}");
        }
    }

    fn err_text(e: ModelError) -> String {
        match e {
            ModelError::Other(e) => e.to_string(),
            other => panic!("unexpected error {other:?}"),
        }
    }

    #[test]
    fn native_json_schema_sends_output_config_format() {
        let p = native(&req(Some(json_schema()), None, vec![])).unwrap();
        assert_eq!(
            p.body["output_config"],
            json!({"format": {"type": "json_schema", "schema": native_output_schema(&schema()).unwrap().schema}})
        );
        assert!(!p.synthesizing_output);
        assert!(p.body.get("tools").is_none());
        assert_no_forced(&p.body);
    }

    #[test]
    fn native_schema_error_is_model_error_other_and_forced_path_skips_it() {
        let map = ResponseFormat::JsonSchema {
            name: "M".to_owned(),
            schema: json!({"type":"object","properties":{"m":{"type":"object",
                "additionalProperties":{"type":"integer"}}}}),
            strict: true,
        };
        let r = req(Some(map), None, vec![]);
        let text = err_text(native(&r).unwrap_err());
        assert!(text.starts_with(native_schema::ERROR_PREFIX), "{text}");
        assert!(
            text.contains("`additionalProperties` at /properties/m"),
            "{text}"
        );
        // The forced path sends the raw schema and does not run the transform.
        let p = build_body(&cfg(), &r, OutputPath::ForcedTool).unwrap();
        assert!(p.notices.is_empty());
        assert_eq!(p.schema_pointers, SchemaPointers::default());
    }

    #[test]
    fn native_schema_pointers_reach_the_prepared_request() {
        let rf = ResponseFormat::JsonSchema {
            name: "M".to_owned(),
            schema: json!({"type":"object","properties":{"meta":{"type":"object"}}}),
            strict: true,
        };
        let p = native(&req(Some(rf), Some(ToolChoice::Required), vec![tool("t")])).unwrap();
        assert_eq!(
            p.notices,
            vec![
                NativeNotice::FreeObjectClosed,
                NativeNotice::RequiredOmitted
            ]
        );
        assert_eq!(p.schema_pointers.closed_free_objects, ["/properties/meta"]);
        assert!(p.schema_pointers.removed_branches.is_empty());
        assert_eq!(
            p.body["output_config"]["format"]["schema"]["properties"]["meta"],
            json!({"type":"object","additionalProperties":false})
        );
    }

    #[test]
    fn native_json_schema_with_tool_history_has_no_anchor() {
        let mut r = req(Some(json_schema()), None, vec![]);
        r.messages = vec![
            user("hi"),
            Item::ToolCall {
                call_id: "c1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            },
            Item::ToolResult {
                call_id: "c1".to_owned(),
                content: vec![ContentPart::Text {
                    text: "pong".to_owned(),
                }],
            },
        ];
        let p = native(&r).unwrap();
        assert!(p.body.get("tools").is_none());
    }

    #[test]
    fn native_json_object_degrades_to_text() {
        let p = native(&req(Some(ResponseFormat::JsonObject), None, vec![])).unwrap();
        assert!(p.body.get("output_config").is_none());
        assert!(!p.synthesizing_output);
        assert_no_forced(&p.body);
        assert_eq!(p.notices, vec![NativeNotice::JsonObjectAsText]);
    }

    #[test]
    fn native_required_with_tools_is_omitted() {
        let p = native(&req(None, Some(ToolChoice::Required), vec![tool("t")])).unwrap();
        assert!(p.body.get("tool_choice").is_none());
        assert_eq!(p.notices, vec![NativeNotice::RequiredOmitted]);
    }

    #[test]
    fn native_required_with_json_schema_and_no_tools_is_omitted() {
        let p = native(&req(
            Some(json_schema()),
            Some(ToolChoice::Required),
            vec![],
        ))
        .unwrap();
        assert!(p.body.get("tool_choice").is_none());
        assert_eq!(p.notices, vec![NativeNotice::RequiredOmitted]);
    }

    #[test]
    fn native_required_without_tools_errors() {
        let e = native(&req(None, Some(ToolChoice::Required), vec![])).unwrap_err();
        assert_eq!(
            err_text(e),
            "ToolChoice::Required requires at least one tool to be defined"
        );
    }

    #[test]
    fn native_tool_choice_tool_known_is_omitted() {
        let tc = ToolChoice::Tool {
            name: "t".to_owned(),
        };
        let p = native(&req(None, Some(tc), vec![tool("t")])).unwrap();
        assert!(p.body.get("tool_choice").is_none());
        assert_eq!(p.notices, vec![NativeNotice::ToolOmitted]);
    }

    #[test]
    fn native_tool_choice_tool_unknown_errors() {
        let tc = ToolChoice::Tool {
            name: "nope".to_owned(),
        };
        let e = native(&req(None, Some(tc), vec![tool("t")])).unwrap_err();
        assert!(err_text(e).contains("which is not defined in the tool list"));
    }

    #[test]
    fn native_auto_and_none_pass_through() {
        let p = native(&req(None, Some(ToolChoice::Auto), vec![])).unwrap();
        assert_eq!(p.body["tool_choice"], json!({"type": "auto"}));
        let p = native(&req(None, Some(ToolChoice::None), vec![tool("t")])).unwrap();
        assert_eq!(p.body["tool_choice"], json!({"type": "none"}));
        assert!(p.notices.is_empty());
    }

    #[test]
    fn native_conflict_still_errors() {
        let tc = ToolChoice::Tool {
            name: "t".to_owned(),
        };
        let r = req(Some(json_schema()), Some(tc), vec![tool("t")]);
        let forced = err_text(build_body(&cfg(), &r, OutputPath::ForcedTool).unwrap_err());
        assert_eq!(err_text(native(&r).unwrap_err()), forced);
    }

    #[test]
    fn native_user_tools_plus_json_schema() {
        let p = native(&req(Some(json_schema()), None, vec![tool("t")])).unwrap();
        let tools = p.body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "t");
        assert!(p.body["output_config"]["format"].is_object());
        assert_no_forced(&p.body);
    }

    #[test]
    fn native_effort_merges_with_format() {
        crate::test_support::install_crypto_provider();
        let cfg = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-test")
            .effort(Effort::High)
            .build_config()
            .unwrap();
        let r = req(Some(json_schema()), None, vec![]);
        let p = build_body(&cfg, &r, OutputPath::Native).unwrap();
        assert_eq!(
            p.body["output_config"],
            json!({
                "format": {"type": "json_schema", "schema": native_output_schema(&schema()).unwrap().schema},
                "effort": "high"
            })
        );
    }

    #[test]
    fn native_and_forced_bodies_are_byte_equal_without_forcing_inputs() {
        let mut cache_cfg = cfg();
        cache_cfg.cache_strategy = CacheStrategy::SystemAndTools;
        let adaptive = cfg_for("claude-sonnet-4-6", ExtendedThinking::Adaptive);
        let mut history = req(None, None, vec![]);
        history.messages = vec![
            user("hi"),
            Item::AssistantMessage {
                content: vec![ContentPart::Text {
                    text: "yo".to_owned(),
                }],
                agent: None,
            },
            user("again"),
        ];
        let cases: Vec<(Config, ModelRequest)> = vec![
            (cfg(), req(None, None, vec![])),
            (cfg(), req(None, Some(ToolChoice::Auto), vec![tool("t")])),
            (cfg(), req(None, Some(ToolChoice::None), vec![tool("t")])),
            (cache_cfg, req(None, None, vec![tool("t")])),
            (adaptive, history),
        ];
        for (c, r) in &cases {
            let f = build_body(c, r, OutputPath::ForcedTool).unwrap();
            let n = build_body(c, r, OutputPath::Native).unwrap();
            assert_eq!(
                serde_json::to_string(&f.body).unwrap(),
                serde_json::to_string(&n.body).unwrap()
            );
            assert!(f.notices.is_empty() && n.notices.is_empty());
        }
    }

    #[test]
    fn forced_path_is_unchanged_for_sonnet_5_and_haiku_5_5() {
        for model in ["claude-sonnet-5", "claude-haiku-5-5"] {
            let c = cfg_for(model, ExtendedThinking::Disabled);
            let r = req(Some(json_schema()), None, vec![]);
            let p = build_body(&c, &r, OutputPath::ForcedTool).unwrap();
            assert!(p.synthesizing_output);
            assert_eq!(
                p.body["tool_choice"],
                json!({"type": "tool", "name": SYNTH})
            );
            assert!(p.body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == SYNTH));
        }
    }

    fn cache_cfg(strategy: CacheStrategy) -> Config {
        let mut c = cfg();
        c.cache_strategy = strategy;
        c
    }

    fn marked(v: &Value) -> bool {
        v.get("cache_control").is_some()
    }

    #[test]
    fn native_cache_marker_goes_to_last_user_tool() {
        let r = req(Some(json_schema()), None, vec![tool("a"), tool("b")]);
        let p = build_body(&cache_cfg(CacheStrategy::Tools), &r, OutputPath::Native).unwrap();
        let tools = p.body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert!(!marked(&tools[0]));
        assert_eq!(tools[1]["name"], "b");
        assert_eq!(tools[1]["cache_control"], json!({"type": "ephemeral"}));
    }

    #[test]
    fn native_cache_no_tools_has_no_tools_marker() {
        let r = req(Some(json_schema()), None, vec![]);
        let p = build_body(&cache_cfg(CacheStrategy::Tools), &r, OutputPath::Native).unwrap();
        assert!(p.body.get("tools").is_none());
        assert!(!p.body.to_string().contains("\"name\":\"__paigasus"));
    }

    /// A hint has at most three breakpoints (`system`, `after_message` and
    /// `last_message`), so the limit of four markers (`MAX_MARKERS` in
    /// `cache.rs`) cannot be reached by any input. This test checks that a
    /// full hint on the native path sets exactly those three markers, and no
    /// marker on the other tools or messages.
    #[test]
    fn native_cache_full_hint_sets_exactly_three_markers() {
        use paigasus_helikon_core::{CacheBreakpoints, CacheHint, CacheTtl};
        let mut r = req(
            Some(json_schema()),
            None,
            vec![tool("a"), tool("b"), tool("c")],
        );
        r.messages = vec![
            Item::System {
                content: vec![ContentPart::Text {
                    text: "sys".to_owned(),
                }],
            },
            user("one"),
            user("two"),
            user("three"),
            user("four"),
        ];
        let bp = CacheBreakpoints::none()
            .with_system()
            .with_after_message(2)
            .with_last_message();
        r.model_settings.cache = Some(CacheHint::new(bp, CacheTtl::FiveMinutes));
        let p = build_body(&cache_cfg(CacheStrategy::None), &r, OutputPath::Native).unwrap();
        let s = p.body["system"].as_array().unwrap();
        assert!(marked(&s[s.len() - 1]), "system marker");
        let tools = p.body["tools"].as_array().unwrap();
        assert!(tools.iter().all(|t| !marked(t)), "no tool marker");
        let marked_messages: Vec<usize> = p.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                m["content"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(marked))
            })
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            marked_messages,
            vec![1, 3],
            "after_message and last_message"
        );
        let count = p.body.to_string().matches("\"cache_control\":{").count();
        assert_eq!(count, 3);
    }

    #[test]
    fn has_forced_tool_choice_detects_any_and_tool() {
        let mk = |tc: Option<Value>| {
            let mut body = json!({});
            if let Some(v) = tc {
                body["tool_choice"] = v;
            }
            PreparedRequest {
                body,
                synthesizing_output: false,
                notices: vec![],
                schema_pointers: SchemaPointers::default(),
            }
        };
        assert!(mk(Some(json!({"type": "any"}))).has_forced_tool_choice());
        assert!(mk(Some(json!({"type": "tool", "name": "x"}))).has_forced_tool_choice());
        assert!(!mk(Some(json!({"type": "auto"}))).has_forced_tool_choice());
        assert!(!mk(Some(json!({"type": "none"}))).has_forced_tool_choice());
        assert!(!mk(None).has_forced_tool_choice());
    }
}
