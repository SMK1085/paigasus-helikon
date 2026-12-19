//! [`Vec<Item>`] → OpenAI Chat / Responses request messages.
//!
//! See SMA-316 spec § "Wire translation" for the rule table. Both backends
//! share many translation rules but the output JSON shape differs; we
//! build serde_json `Value`s directly rather than typed structs to keep
//! the test-fixture surface readable.

use paigasus_helikon_core::{ContentPart, Item, MediaSource};
use serde_json::{json, Value};

/// Translate a conversation `Vec<Item>` into OpenAI Chat Completions
/// `messages: [...]` form.
///
/// Rules per the SMA-316 spec's Wire translation § Chat Completions
/// table. Notably:
/// - Standalone `Item::ToolCall`s (no preceding `AssistantMessage` in
///   the same turn) are gathered into a synthesized
///   `{role: "assistant", content: null, tool_calls: [...]}`.
/// - `UserMessage` containing `ContentPart::ToolResult` (Anthropic
///   nested shape) hoists those parts into top-level `tool` messages.
/// - `ContentPart::Image`/`Audio` inside an `AssistantMessage` are
///   dropped with `tracing::warn!` (Chat assistant role accepts
///   string-or-null only).
/// - `ContentPart::Reasoning` is dropped (OpenAI Chat does not accept
///   reasoning input).
pub(crate) fn to_chat_messages(items: &[Item]) -> Value {
    let mut out: Vec<Value> = Vec::new();
    let mut pending_tool_calls: Vec<Value> = Vec::new();

    fn flush_pending(out: &mut Vec<Value>, pending: &mut Vec<Value>) {
        if !pending.is_empty() {
            out.push(json!({
                "role": "assistant",
                "content": Value::Null,
                "tool_calls": std::mem::take(pending),
            }));
        }
    }

    for item in items {
        match item {
            Item::System { content } => {
                flush_pending(&mut out, &mut pending_tool_calls);
                out.push(json!({"role": "system", "content": text_of(content)}));
            }
            Item::UserMessage { content } => {
                flush_pending(&mut out, &mut pending_tool_calls);
                emit_user_or_hoist(content, &mut out);
            }
            Item::AssistantMessage { content, agent: _ } => {
                // Provider data from another provider carries no text for
                // OpenAI. Skip the whole message so no empty one is sent.
                if item.is_provider_data_only() {
                    continue;
                }
                flush_pending(&mut out, &mut pending_tool_calls);
                out.push(assistant_message(content));
            }
            Item::ToolCall {
                call_id,
                name,
                args,
            } => {
                if let Some(last) = out.last_mut().filter(|m| m["role"] == "assistant") {
                    if last["tool_calls"].is_array() {
                        last["tool_calls"]
                            .as_array_mut()
                            .unwrap()
                            .push(openai_tool_call(call_id, name, args));
                    } else {
                        last["tool_calls"] = json!([openai_tool_call(call_id, name, args)]);
                    }
                } else {
                    pending_tool_calls.push(openai_tool_call(call_id, name, args));
                }
            }
            Item::ToolResult { call_id, content } => {
                flush_pending(&mut out, &mut pending_tool_calls);
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": text_of(content),
                }));
            }
            _ => {
                // Future Item variants (Item is #[non_exhaustive]) — skip with warn.
                tracing::warn!(
                    target: "paigasus::openai::translate",
                    "unknown Item variant; skipping"
                );
            }
        }
    }
    flush_pending(&mut out, &mut pending_tool_calls);
    Value::Array(out)
}

fn text_of(parts: &[ContentPart]) -> String {
    let mut s = String::new();
    for p in parts {
        if let ContentPart::Text { text } = p {
            if !s.is_empty() {
                s.push('\n');
            }
            s.push_str(text);
        }
    }
    s
}

fn emit_user_or_hoist(content: &[ContentPart], out: &mut Vec<Value>) {
    let mut user_parts: Vec<&ContentPart> = Vec::new();
    let mut hoisted: Vec<(String, String)> = Vec::new(); // (call_id, text)

    for p in content {
        match p {
            ContentPart::ToolResult { call_id, content } => {
                hoisted.push((call_id.clone(), text_of(content)));
            }
            // Provider data from another provider has no OpenAI form.
            ContentPart::ProviderData { .. } => {}
            other => user_parts.push(other),
        }
    }

    if !user_parts.is_empty() {
        out.push(user_message(&user_parts));
    }
    for (call_id, body) in hoisted {
        out.push(json!({
            "role": "tool",
            "tool_call_id": call_id,
            "content": body,
        }));
    }
}

fn user_message(parts: &[&ContentPart]) -> Value {
    // If everything is plain text, emit `content: "..."` (string).
    // Otherwise, emit the multimodal parts array.
    if parts.iter().all(|p| matches!(p, ContentPart::Text { .. })) {
        let mut text = String::new();
        for p in parts {
            if let ContentPart::Text { text: t } = p {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            }
        }
        return json!({"role": "user", "content": text});
    }
    let arr: Vec<Value> = parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text { text } => Some(json!({"type": "text", "text": text})),
            ContentPart::Image { source } => {
                media_url(source).map(|url| json!({"type": "image_url", "image_url": {"url": url}}))
            }
            ContentPart::Audio { source } => media_url(source)
                .map(|data| json!({"type": "input_audio", "input_audio": {"data": data}})),
            _ => None,
        })
        .collect();
    json!({"role": "user", "content": arr})
}

/// Translate a [`MediaSource`] into a URL/data string suitable for OpenAI's
/// `image_url.url` or `input_audio.data` fields.
///
/// Returns `None` for unknown future variants so callers can skip the part
/// entirely rather than emitting an empty string into a required field.
fn media_url(src: &MediaSource) -> Option<String> {
    match src {
        MediaSource::Url { url } => Some(url.clone()),
        MediaSource::Base64 { mime_type, data } => Some(format!("data:{mime_type};base64,{data}")),
        _ => {
            tracing::warn!(
                target: "paigasus::openai::translate",
                "unsupported MediaSource variant; skipping multimodal part"
            );
            None
        }
    }
}

fn assistant_message(content: &[ContentPart]) -> Value {
    // Assistant role accepts string-or-null content + sibling tool_calls.
    // Hoist nested ToolUse blocks into tool_calls; warn on Image/Audio
    // parts (not representable); drop Reasoning.
    let mut text = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    for p in content {
        match p {
            ContentPart::Text { text: t } => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            }
            ContentPart::ToolUse {
                call_id,
                name,
                args,
            } => {
                tool_calls.push(openai_tool_call(call_id, name, args));
            }
            ContentPart::Reasoning { .. } => { /* drop */ }
            ContentPart::ProviderData { .. } => { /* foreign provider data: drop */ }
            ContentPart::Image { .. } | ContentPart::Audio { .. } => {
                tracing::warn!(
                    target: "paigasus::openai::translate",
                    "dropping multimodal ContentPart from AssistantMessage (Chat assistant role accepts only string content)"
                );
            }
            ContentPart::ToolResult { .. } => {
                tracing::warn!(
                    target: "paigasus::openai::translate",
                    "dropping ContentPart::ToolResult nested in AssistantMessage (only valid on UserMessage in Anthropic shape)"
                );
            }
            _ => { /* future variants */ }
        }
    }

    let content_value = if text.is_empty() && !tool_calls.is_empty() {
        Value::Null
    } else {
        Value::String(text)
    };

    let mut obj = serde_json::Map::new();
    obj.insert("role".to_owned(), Value::String("assistant".to_owned()));
    obj.insert("content".to_owned(), content_value);
    if !tool_calls.is_empty() {
        obj.insert("tool_calls".to_owned(), Value::Array(tool_calls));
    }
    Value::Object(obj)
}

fn openai_tool_call(call_id: &str, name: &str, args: &Value) -> Value {
    json!({
        "id": call_id,
        "type": "function",
        "function": {
            "name": name,
            "arguments": args.to_string(),
        }
    })
}

/// Translate a conversation `Vec<Item>` into OpenAI Responses-API
/// `input: [...]` form.
///
/// System and user items become `{type: "message", role, content: [parts]}`
/// blocks. An assistant item becomes `{type: "message", role: "assistant",
/// content: "<text>"}`. The content is a string. `async-openai` needs `id`
/// and `status` for an assistant message with content parts. It accepts an
/// assistant message without them only in the string form (SMA-968).
/// `Item::ToolCall` becomes a `function_call` item; `Item::ToolResult` becomes a
/// `function_call_output` item. The same standalone-`ToolCall` rule
/// applies — there is no special carrier needed because the Responses
/// API treats function_call items as top-level.
pub(crate) fn to_responses_input(items: &[Item]) -> Value {
    let mut out: Vec<Value> = Vec::new();
    for item in items {
        match item {
            Item::System { content } => {
                out.push(json!({
                    "type": "message",
                    "role": "system",
                    "content": [{"type": "input_text", "text": text_of(content)}],
                }));
            }
            Item::UserMessage { content } => {
                let mut text_parts: Vec<Value> = Vec::new();
                let mut hoisted: Vec<Value> = Vec::new();
                for p in content {
                    match p {
                        ContentPart::Text { text } => {
                            text_parts.push(json!({"type": "input_text", "text": text}));
                        }
                        ContentPart::Image { source } => {
                            if let Some(url) = media_url(source) {
                                text_parts.push(json!({"type": "input_image", "image_url": url}));
                            }
                        }
                        ContentPart::ToolResult { call_id, content } => {
                            hoisted.push(json!({
                                "type": "function_call_output",
                                "call_id": call_id,
                                "output": text_of(content),
                            }));
                        }
                        // Provider data from another provider has no OpenAI form.
                        ContentPart::ProviderData { .. } => {}
                        _ => { /* drop reasoning/audio/future variants */ }
                    }
                }
                if !text_parts.is_empty() {
                    out.push(json!({"type": "message", "role": "user", "content": text_parts}));
                }
                out.extend(hoisted);
            }
            Item::AssistantMessage { content, agent: _ } => {
                let text = text_of(content);
                if !text.is_empty() {
                    out.push(json!({"type": "message", "role": "assistant", "content": text}));
                }
                // Hoist nested ToolUse blocks into top-level function_call items.
                for p in content {
                    if let ContentPart::ToolUse {
                        call_id,
                        name,
                        args,
                    } = p
                    {
                        out.push(json!({
                            "type": "function_call",
                            "call_id": call_id,
                            "name": name,
                            "arguments": args.to_string(),
                        }));
                    }
                }
            }
            Item::ToolCall {
                call_id,
                name,
                args,
            } => {
                out.push(json!({
                    "type": "function_call",
                    "call_id": call_id,
                    "name": name,
                    "arguments": args.to_string(),
                }));
            }
            Item::ToolResult { call_id, content } => {
                out.push(json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": text_of(content),
                }));
            }
            _ => {
                // Future Item variants — skip.
                tracing::warn!(
                    target: "paigasus::openai::translate",
                    "unknown Item variant; skipping in to_responses_input"
                );
            }
        }
    }
    Value::Array(out)
}

#[cfg(test)]
mod chat_tests {
    use super::*;

    fn text(t: &str) -> ContentPart {
        ContentPart::Text { text: t.to_owned() }
    }

    #[test]
    fn system_message_is_text_only() {
        let items = vec![Item::System {
            content: vec![text("be helpful")],
        }];
        let out = to_chat_messages(&items);
        assert_eq!(out, json!([{"role": "system", "content": "be helpful"}]));
    }

    #[test]
    fn user_message_text_only() {
        let items = vec![Item::UserMessage {
            content: vec![text("hi")],
        }];
        let out = to_chat_messages(&items);
        assert_eq!(out, json!([{"role": "user", "content": "hi"}]));
    }

    #[test]
    fn user_message_with_image_url_emits_multimodal_parts() {
        let items = vec![Item::UserMessage {
            content: vec![
                text("look:"),
                ContentPart::Image {
                    source: MediaSource::Url {
                        url: "https://example.com/cat.png".to_owned(),
                    },
                },
            ],
        }];
        let out = to_chat_messages(&items);
        let parts = out[0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], json!({"type": "text", "text": "look:"}));
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "https://example.com/cat.png");
    }

    #[test]
    fn user_message_with_base64_image_renders_data_uri() {
        let items = vec![Item::UserMessage {
            content: vec![ContentPart::Image {
                source: MediaSource::Base64 {
                    mime_type: "image/png".to_owned(),
                    data: "AAAA".to_owned(),
                },
            }],
        }];
        let out = to_chat_messages(&items);
        assert_eq!(
            out[0]["content"][0]["image_url"]["url"],
            "data:image/png;base64,AAAA"
        );
    }

    #[test]
    fn assistant_with_text_emits_assistant_role() {
        let items = vec![Item::AssistantMessage {
            content: vec![text("done")],
            agent: Some("planner".to_owned()),
        }];
        let out = to_chat_messages(&items);
        assert_eq!(out[0]["role"], "assistant");
        assert_eq!(out[0]["content"], "done");
        // `agent` attribution is intentionally dropped (no OpenAI slot).
        assert!(out[0].get("agent").is_none());
    }

    #[test]
    fn assistant_with_nested_tool_use_hoists_to_sibling_tool_calls() {
        let items = vec![Item::AssistantMessage {
            content: vec![
                text("calling..."),
                ContentPart::ToolUse {
                    call_id: "c1".to_owned(),
                    name: "search".to_owned(),
                    args: json!({"q": "rust"}),
                },
            ],
            agent: None,
        }];
        let out = to_chat_messages(&items);
        assert_eq!(out[0]["role"], "assistant");
        assert_eq!(out[0]["content"], "calling...");
        let tcs = out[0]["tool_calls"].as_array().unwrap();
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0]["id"], "c1");
        assert_eq!(tcs[0]["function"]["name"], "search");
        // arguments serialized as a JSON string per OpenAI's shape.
        let args_str = tcs[0]["function"]["arguments"].as_str().unwrap();
        let args: Value = serde_json::from_str(args_str).unwrap();
        assert_eq!(args, json!({"q": "rust"}));
    }

    #[test]
    fn assistant_image_content_part_is_dropped_with_warning() {
        let items = vec![Item::AssistantMessage {
            content: vec![
                text("here:"),
                ContentPart::Image {
                    source: MediaSource::Url {
                        url: "x".to_owned(),
                    },
                },
            ],
            agent: None,
        }];
        let out = to_chat_messages(&items);
        assert!(out[0]["content"].is_string() || out[0]["content"].is_null());
        assert_eq!(out[0]["content"], "here:");
    }

    #[test]
    fn standalone_tool_calls_synthesize_assistant_carrier() {
        let items = vec![
            Item::ToolCall {
                call_id: "c1".to_owned(),
                name: "a".to_owned(),
                args: json!({}),
            },
            Item::ToolCall {
                call_id: "c2".to_owned(),
                name: "b".to_owned(),
                args: json!({"x": 1}),
            },
        ];
        let out = to_chat_messages(&items);
        assert_eq!(out.as_array().unwrap().len(), 1);
        assert_eq!(out[0]["role"], "assistant");
        assert!(out[0]["content"].is_null());
        assert_eq!(out[0]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(out[0]["tool_calls"][0]["id"], "c1");
        assert_eq!(out[0]["tool_calls"][1]["id"], "c2");
    }

    #[test]
    fn tool_call_folds_into_preceding_assistant() {
        let items = vec![
            Item::AssistantMessage {
                content: vec![text("calling")],
                agent: None,
            },
            Item::ToolCall {
                call_id: "c1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            },
        ];
        let out = to_chat_messages(&items);
        assert_eq!(out.as_array().unwrap().len(), 1);
        assert_eq!(out[0]["content"], "calling");
        assert_eq!(out[0]["tool_calls"][0]["id"], "c1");
    }

    #[test]
    fn tool_result_emits_tool_role() {
        let items = vec![Item::ToolResult {
            call_id: "c1".to_owned(),
            content: vec![text("ok")],
        }];
        let out = to_chat_messages(&items);
        assert_eq!(
            out,
            json!([{
                "role": "tool",
                "tool_call_id": "c1",
                "content": "ok",
            }])
        );
    }

    /// SMA-804: a checkpoint `Inject` leaves a tool result directly followed
    /// by a user message. Chat sends a `tool` message then a `user` message.
    #[test]
    fn tool_result_then_user_message_request_shape() {
        let items = vec![
            Item::UserMessage {
                content: vec![text("start")],
            },
            Item::AssistantMessage {
                content: vec![text("calling")],
                agent: None,
            },
            Item::ToolCall {
                call_id: "c1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            },
            Item::ToolResult {
                call_id: "c1".to_owned(),
                content: vec![text("pong")],
            },
            Item::UserMessage {
                content: vec![text("news")],
            },
        ];
        let out = to_chat_messages(&items);
        assert_eq!(
            out,
            json!([
                {"role": "user", "content": "start"},
                {"role": "assistant", "content": "calling", "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "ping", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "pong"},
                {"role": "user", "content": "news"},
            ])
        );
    }

    #[test]
    fn user_message_with_nested_tool_result_hoists_to_tool_role() {
        let items = vec![Item::UserMessage {
            content: vec![ContentPart::ToolResult {
                call_id: "c1".to_owned(),
                content: vec![text("nested ok")],
            }],
        }];
        let out = to_chat_messages(&items);
        assert_eq!(out.as_array().unwrap().len(), 1);
        assert_eq!(out[0]["role"], "tool");
        assert_eq!(out[0]["tool_call_id"], "c1");
        assert_eq!(out[0]["content"], "nested ok");
    }

    #[test]
    fn reasoning_content_part_dropped_on_chat() {
        let items = vec![Item::AssistantMessage {
            content: vec![
                ContentPart::Reasoning {
                    text: "scratch".to_owned(),
                },
                text("answer"),
            ],
            agent: None,
        }];
        let out = to_chat_messages(&items);
        assert_eq!(out[0]["content"], "answer");
    }
}

#[cfg(test)]
mod responses_tests {
    use super::*;

    fn text(t: &str) -> ContentPart {
        ContentPart::Text { text: t.to_owned() }
    }

    /// Translate `items` and check that `async-openai` accepts the result.
    pub(super) fn responses_input(items: &[Item]) -> Value {
        let out = to_responses_input(items);
        serde_json::from_value::<Vec<async_openai::types::responses::InputItem>>(out.clone())
            .expect("async-openai must accept the translated input");
        out
    }

    #[test]
    fn user_message_text_emits_input_text_part() {
        let items = vec![Item::UserMessage {
            content: vec![text("hi")],
        }];
        let out = responses_input(&items);
        // Responses API input: list of {type, role, content: [parts]}
        assert_eq!(out[0]["type"], "message");
        assert_eq!(out[0]["role"], "user");
        let parts = out[0]["content"].as_array().unwrap();
        assert_eq!(
            parts[0],
            serde_json::json!({"type": "input_text", "text": "hi"})
        );
    }

    #[test]
    fn assistant_text_emits_string_content() {
        let items = vec![Item::AssistantMessage {
            content: vec![text("done")],
            agent: None,
        }];
        let out = responses_input(&items);
        assert_eq!(
            out[0],
            json!({"type": "message", "role": "assistant", "content": "done"})
        );
    }

    #[test]
    fn assistant_text_parts_join_with_newline() {
        let items = vec![Item::AssistantMessage {
            content: vec![
                text("a"),
                ContentPart::Reasoning {
                    text: "hidden".to_owned(),
                },
                text("say \"b\"\nc"),
            ],
            agent: None,
        }];
        let out = responses_input(&items);
        assert_eq!(
            out,
            json!([{"type": "message", "role": "assistant", "content": "a\nsay \"b\"\nc"}])
        );
    }

    #[test]
    fn empty_assistant_text_keeps_its_tool_calls() {
        let items = vec![Item::AssistantMessage {
            content: vec![
                text(""),
                ContentPart::ToolUse {
                    call_id: "c1".to_owned(),
                    name: "ping".to_owned(),
                    args: json!({}),
                },
            ],
            agent: None,
        }];
        let out = responses_input(&items);
        assert_eq!(
            out,
            json!([{"type": "function_call", "call_id": "c1", "name": "ping", "arguments": "{}"}])
        );
    }

    #[test]
    fn tool_call_emits_function_call_item() {
        let items = vec![Item::ToolCall {
            call_id: "c1".to_owned(),
            name: "ping".to_owned(),
            args: serde_json::json!({"x": 1}),
        }];
        let out = responses_input(&items);
        assert_eq!(out[0]["type"], "function_call");
        assert_eq!(out[0]["call_id"], "c1");
        assert_eq!(out[0]["name"], "ping");
        let args_str = out[0]["arguments"].as_str().unwrap();
        let args: Value = serde_json::from_str(args_str).unwrap();
        assert_eq!(args, serde_json::json!({"x": 1}));
    }

    /// SMA-804: a checkpoint `Inject` leaves a tool result directly followed
    /// by a user message. Responses sends a `function_call_output` item then
    /// a `user` message item.
    #[test]
    fn tool_result_then_user_message_request_shape() {
        let items = vec![
            Item::UserMessage {
                content: vec![text("start")],
            },
            Item::AssistantMessage {
                content: vec![text("calling")],
                agent: None,
            },
            Item::ToolCall {
                call_id: "c1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            },
            Item::ToolResult {
                call_id: "c1".to_owned(),
                content: vec![text("pong")],
            },
            Item::UserMessage {
                content: vec![text("news")],
            },
        ];
        let out = responses_input(&items);
        assert_eq!(
            out,
            json!([
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "start"}]},
                {"type": "message", "role": "assistant", "content": "calling"},
                {"type": "function_call", "call_id": "c1", "name": "ping", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "pong"},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "news"}]},
            ])
        );
    }

    #[test]
    fn tool_result_emits_function_call_output_item() {
        let items = vec![Item::ToolResult {
            call_id: "c1".to_owned(),
            content: vec![text("42")],
        }];
        let out = responses_input(&items);
        assert_eq!(out[0]["type"], "function_call_output");
        assert_eq!(out[0]["call_id"], "c1");
        assert_eq!(out[0]["output"], "42");
    }
}

/// The static guard in `tests/workspace-lints` proves these call sites use
/// `target:` rather than `target =`. This proves what that *buys*: the event
/// actually lands on the declared target, so `RUST_LOG` /
/// `EnvFilter` selectors naming it work (SMA-543).
#[cfg(test)]
mod tracing_target_tests {
    use super::*;
    use crate::test_tracing;

    #[test]
    fn dropped_multimodal_part_warns_on_the_declared_target() {
        test_tracing::start();

        // Same input as `assistant_image_content_part_is_dropped_with_warning`:
        // an Image part on an AssistantMessage is not representable in the
        // Chat assistant role, so `assistant_message` warns and drops it.
        let items = vec![Item::AssistantMessage {
            content: vec![ContentPart::Image {
                source: MediaSource::Url {
                    url: "x".to_owned(),
                },
            }],
            agent: None,
        }];
        let _ = to_chat_messages(&items);

        assert_eq!(
            test_tracing::targets(),
            vec!["paigasus::openai::translate".to_owned()],
            "the warn must land on its declared target, not on the module path"
        );
    }
}

/// Provider data from another provider is dropped without a message and
/// without a warning (SMA-827).
#[cfg(test)]
mod provider_data_tests {
    use super::responses_tests::responses_input;
    use super::*;
    use crate::test_tracing;

    fn text(t: &str) -> ContentPart {
        ContentPart::Text { text: t.to_owned() }
    }

    fn pd() -> ContentPart {
        ContentPart::ProviderData {
            provider: "gemini".to_owned(),
            call_id: None,
            data: json!({"sig": "SIG_A"}),
        }
    }

    fn user(t: &str) -> Item {
        Item::UserMessage {
            content: vec![text(t)],
        }
    }

    fn pd_assistant() -> Item {
        Item::AssistantMessage {
            content: vec![pd()],
            agent: None,
        }
    }

    fn call(id: &str) -> Item {
        Item::ToolCall {
            call_id: id.to_owned(),
            name: "f".to_owned(),
            args: json!({}),
        }
    }

    fn result(id: &str) -> Item {
        Item::ToolResult {
            call_id: id.to_owned(),
            content: vec![text("ok")],
        }
    }

    #[test]
    fn provider_data_only_assistant_alone_emits_nothing() {
        test_tracing::start();
        let out = to_chat_messages(&[user("q"), pd_assistant(), user("r")]);
        assert_eq!(
            out,
            json!([{"role": "user", "content": "q"}, {"role": "user", "content": "r"}])
        );
        assert!(test_tracing::captured().is_empty());
    }

    #[test]
    fn provider_data_only_assistant_then_calls_forms_one_message() {
        test_tracing::start();
        let tail = [call("a"), call("b"), result("a"), result("b")];
        let mut with = vec![user("q"), pd_assistant()];
        with.extend(tail.iter().cloned());
        let mut without = vec![user("q")];
        without.extend(tail.iter().cloned());
        let out = to_chat_messages(&with);
        assert_eq!(out, to_chat_messages(&without));
        let arr = out.as_array().unwrap();
        assert_eq!(arr.len(), 4);
        assert_eq!(arr[1]["role"], "assistant");
        assert_eq!(arr[1]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(arr[2]["role"], "tool");
        assert_eq!(arr[3]["role"], "tool");
        assert!(test_tracing::captured().is_empty());
    }

    #[test]
    fn provider_data_in_user_message_is_dropped() {
        test_tracing::start();
        let out = to_chat_messages(&[Item::UserMessage {
            content: vec![text("q"), pd()],
        }]);
        assert_eq!(out, json!([{"role": "user", "content": "q"}]));
        let out = to_chat_messages(&[Item::UserMessage {
            content: vec![pd()],
        }]);
        assert_eq!(out, json!([]));
        assert!(test_tracing::captured().is_empty());
    }

    #[test]
    fn provider_data_dropped_without_warning() {
        test_tracing::start();
        let out = responses_input(&[
            Item::UserMessage {
                content: vec![text("q"), pd()],
            },
            Item::AssistantMessage {
                content: vec![text("a"), pd()],
                agent: None,
            },
            pd_assistant(),
        ]);
        let s = out.to_string();
        assert!(!s.contains("SIG_A") && !s.contains("gemini"));
        assert_eq!(out.as_array().unwrap().len(), 2);
        assert!(test_tracing::captured().is_empty());
    }
}
