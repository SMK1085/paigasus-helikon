//! [`Vec<Item>`] → OpenAI Chat / Responses request messages.
//!
//! See SMA-316 spec § "Wire translation" for the rule table. Both backends
//! share many translation rules but the output JSON shape differs; we
//! build serde_json `Value`s directly rather than typed structs to keep
//! the test-fixture surface readable.

use async_openai::types::responses::{InputItem, ReasoningItem};
use paigasus_helikon_core::{ContentPart, Item, MediaSource};
use serde::Deserialize as _;
use serde_json::{json, Map, Value};

use crate::translate::layout::{Entry, Layout, Origin, PROVIDER_DATA_KEY};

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
/// content: "<text>"}`. The content is a string. `async-openai` accepts
/// `output_text` parts only in a message with `id` and `status`, and core does
/// not store these two fields (SMA-968).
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

/// How the Responses backend sends stored layouts back.
pub(crate) struct Replay<'a> {
    /// The model of this request.
    pub origin: &'a Origin,
    /// `true` with `store(false)`: a reasoning item without
    /// `encrypted_content` stays out.
    pub need_encrypted: bool,
    /// `false` leaves out all reasoning items.
    pub reasoning: bool,
}

/// The typed `input` items of a Responses request.
///
/// With `replay`, an assistant message with a layout part and the
/// [`Item::ToolCall`]s directly after it are one group. The group goes out in
/// the order of the layout. All other items, and a group that cannot be
/// converted, have the form of [`to_responses_input`].
///
/// `None` ignores all layouts.
pub(crate) fn to_input_items(
    items: &[Item],
    replay: Option<&Replay<'_>>,
) -> Result<Vec<InputItem>, serde_json::Error> {
    let mut out: Vec<InputItem> = Vec::new();
    let mut rest = items;
    while let Some((item, tail)) = rest.split_first() {
        if let (Some(replay), Item::AssistantMessage { content, .. }) = (replay, item) {
            let calls = tail
                .iter()
                .take_while(|item| matches!(item, Item::ToolCall { .. }))
                .count();
            let (calls, after) = tail.split_at(calls);
            if let Some(group) = replay_group(content, calls, replay) {
                out.extend(group);
                rest = after;
                continue;
            }
        }
        out.extend(serde_json::from_value::<Vec<InputItem>>(
            to_responses_input(std::slice::from_ref(item)),
        )?);
        rest = tail;
    }
    Ok(out)
}

/// A tool call of a group.
struct GroupCall<'a> {
    call_id: &'a str,
    name: &'a str,
    args: &'a Value,
}

impl GroupCall<'_> {
    /// The `function_call` item. It has the `stored` string if that string
    /// gives the same JSON value as the arguments of the call.
    fn item(&self, stored: Option<&str>) -> Value {
        let arguments = stored
            .filter(|s| serde_json::from_str::<Value>(s).is_ok_and(|v| v == *self.args))
            .map_or_else(|| self.args.to_string(), str::to_owned);
        json!({
            "type": "function_call",
            "call_id": self.call_id,
            "name": self.name,
            "arguments": arguments,
        })
    }
}

/// The items of one group in layout order. `None` if the message has no usable
/// layout, or if the items cannot be converted. A layout with our key that
/// cannot be used gives one DEBUG line.
fn replay_group(
    content: &[ContentPart],
    following: &[Item],
    replay: &Replay<'_>,
) -> Option<Vec<InputItem>> {
    // Only the first part with our key counts.
    let data = content.iter().find_map(|part| match part {
        ContentPart::ProviderData { provider, data, .. } if provider == PROVIDER_DATA_KEY => {
            Some(data)
        }
        _ => None,
    })?;
    let Some(layout) = Layout::parse(data) else {
        log_unusable_layout();
        return None;
    };
    // The vendor owns the reasoning of one model. Each tested model accepts the
    // `phase` of another model, so only the provider name counts for `phase`.
    let same_provider = layout.origin.provider == replay.origin.provider;

    let nested = content.iter().filter_map(|part| match part {
        ContentPart::ToolUse {
            call_id,
            name,
            args,
        } => Some(GroupCall {
            call_id,
            name,
            args,
        }),
        _ => None,
    });
    let following = following.iter().filter_map(|item| match item {
        Item::ToolCall {
            call_id,
            name,
            args,
        } => Some(GroupCall {
            call_id,
            name,
            args,
        }),
        _ => None,
    });
    // A used call becomes `None`.
    let mut calls: Vec<Option<GroupCall<'_>>> = nested.chain(following).map(Some).collect();

    let text = text_of(content);
    let lengths = layout
        .items
        .iter()
        .try_fold(0_usize, |sum, entry| match entry {
            Entry::Message { chars, .. } => sum.checked_add(*chars),
            _ => Some(sum),
        });
    // If the lengths do not agree with the text, one message gets all of it.
    let split = lengths == Some(text.chars().count());
    let mut unread = text.chars();
    let mut has_message = false;

    // Pass 1: the item of each entry that is not reasoning.
    let mut items: Vec<Option<Value>> = layout
        .items
        .iter()
        .map(|entry| match entry {
            Entry::Message { phase, chars, .. } => {
                let first = !std::mem::replace(&mut has_message, true);
                let slice: String = if split {
                    unread.by_ref().take(*chars).collect()
                } else if first {
                    text.clone()
                } else {
                    String::new()
                };
                let phase = phase.as_deref().filter(|_| same_provider);
                (!slice.is_empty()).then(|| message_item(slice, phase))
            }
            Entry::Call {
                call_id, arguments, ..
            } => calls
                .iter_mut()
                .find(|call| call.as_ref().is_some_and(|c| c.call_id == call_id))
                .and_then(Option::take)
                .map(|call| call.item(Some(arguments))),
            Entry::Reasoning { .. } | Entry::Other => None,
        })
        .collect();

    // Pass 2: the vendor refuses a reasoning item without the item that
    // followed it.
    let send_reasoning = replay.reasoning && layout.origin == *replay.origin;
    let mut next_present = false;
    for (entry, slot) in layout.items.iter().zip(&mut items).rev() {
        match entry {
            Entry::Reasoning { item } => {
                if send_reasoning && next_present {
                    *slot = reasoning_item(item, replay.need_encrypted);
                }
            }
            _ => next_present = slot.is_some(),
        }
    }

    let mut out: Vec<Value> = Vec::new();
    if !has_message && !text.is_empty() {
        out.push(message_item(text.clone(), None));
    }
    out.extend(items.into_iter().flatten());
    out.extend(calls.iter().flatten().map(|call| call.item(None)));
    // The error is not logged, because it can quote the content.
    serde_json::from_value(Value::Array(out))
        .map_err(|_| log_unusable_layout())
        .ok()
}

/// One DEBUG line for a group that goes out without replay. The text is fixed,
/// so that no content of the history is in the log.
fn log_unusable_layout() {
    tracing::debug!(
        target: "paigasus::openai::responses",
        "a stored layout cannot be used, so its group goes out without replay"
    );
}

/// An assistant message with string content. It has no `id`: the vendor refuses
/// such an id if its reasoning item is not in the request.
fn message_item(text: String, phase: Option<&str>) -> Value {
    let mut item = json!({"type": "message", "role": "assistant", "content": text});
    if let Some(phase) = phase {
        item["phase"] = Value::from(phase);
    }
    item
}

/// The stored reasoning item with its `type`. `None` if it does not have the
/// shape of a reasoning input item, or if it lacks a needed
/// `encrypted_content`.
///
/// The typed input item that [`replay_group`] builds from it drops unknown
/// fields. An item with no `id` goes out with `id: null`, which OpenAI accepts.
fn reasoning_item(stored: &Map<String, Value>, need_encrypted: bool) -> Option<Value> {
    let parsed = ReasoningItem::deserialize(Value::Object(stored.clone())).ok()?;
    if need_encrypted && parsed.encrypted_content.is_none() {
        return None;
    }
    let mut item = stored.clone();
    item.insert("type".to_owned(), Value::from("reasoning"));
    Some(Value::Object(item))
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

#[cfg(test)]
mod replay_tests {
    use serde_json::Map;

    use super::responses_tests::responses_input;
    use super::*;
    use crate::backend::test_support::assert_no_sentinel_in_logs;
    use crate::test_tracing;
    use crate::translate::layout::PROVIDER_DATA_KEY;

    fn text(t: &str) -> ContentPart {
        ContentPart::Text { text: t.to_owned() }
    }

    fn part(key: &str, data: Value) -> ContentPart {
        ContentPart::ProviderData {
            provider: key.to_owned(),
            call_id: None,
            data,
        }
    }

    fn data(entries: Value) -> Value {
        json!({"v": 1, "origin": {"provider": "openai", "model": "m"}, "items": entries})
    }

    fn layout(entries: Value) -> ContentPart {
        part(PROVIDER_DATA_KEY, data(entries))
    }

    fn assistant(content: Vec<ContentPart>) -> Item {
        Item::AssistantMessage {
            content,
            agent: None,
        }
    }

    fn tool_call(call_id: &str, args: Value) -> Item {
        Item::ToolCall {
            call_id: call_id.to_owned(),
            name: "n".to_owned(),
            args,
        }
    }

    /// An assistant message with `body` and a layout of `entries`, then one
    /// call with empty arguments for each of `calls`.
    fn group(body: &str, calls: &[&str], entries: Value) -> Vec<Item> {
        let mut content = Vec::new();
        if !body.is_empty() {
            content.push(text(body));
        }
        content.push(layout(entries));
        let mut items = vec![assistant(content)];
        items.extend(calls.iter().map(|id| tool_call(id, json!({}))));
        items
    }

    // Stored entries.

    /// A reasoning entry with encrypted content.
    fn r(id: &str) -> Value {
        json!({"type":"reasoning","item":{"id":id,"summary":[],"encrypted_content":"enc"}})
    }

    fn c_args(call_id: &str, arguments: &str) -> Value {
        json!({"type":"call","id":format!("fc_{call_id}"),"call_id":call_id,"arguments":arguments})
    }

    fn c(call_id: &str) -> Value {
        c_args(call_id, "{}")
    }

    fn m(chars: usize, phase: Option<&str>) -> Value {
        json!({"type":"message","id":"msg_1","phase":phase,"chars":chars})
    }

    // Output items.

    fn reasoning(id: &str) -> Value {
        json!({"type":"reasoning","id":id,"summary":[],"encrypted_content":"enc"})
    }

    fn call_args(call_id: &str, arguments: &str) -> Value {
        json!({"type":"function_call","call_id":call_id,"name":"n","arguments":arguments})
    }

    fn call(call_id: &str) -> Value {
        call_args(call_id, "{}")
    }

    fn message(content: &str, phase: Option<&str>) -> Value {
        let mut item = json!({"type":"message","role":"assistant","content":content});
        if let Some(phase) = phase {
            item["phase"] = json!(phase);
        }
        item
    }

    fn origin(provider: &str, model: &str) -> Origin {
        Origin {
            provider: provider.to_owned(),
            model: model.to_owned(),
        }
    }

    fn output(items: &[Item], replay: Option<&Replay<'_>>) -> Value {
        serde_json::to_value(to_input_items(items, replay).unwrap()).unwrap()
    }

    /// The output for the model `openai`/`m` with `store(false)`.
    fn replayed(items: &[Item]) -> Value {
        let origin = origin("openai", "m");
        output(
            items,
            Some(&Replay {
                origin: &origin,
                need_encrypted: true,
                reasoning: true,
            }),
        )
    }

    /// The typed form of what `to_responses_input` gives.
    fn today(items: &[Item]) -> Value {
        let typed: Vec<InputItem> = serde_json::from_value(responses_input(items)).unwrap();
        serde_json::to_value(typed).unwrap()
    }

    #[test]
    fn calls_go_back_in_layout_order() {
        let items = group(
            "",
            &["a", "b"],
            json!([r("rs_1"), c("b"), r("rs_2"), c("a")]),
        );
        assert_eq!(
            replayed(&items),
            json!([reasoning("rs_1"), call("b"), reasoning("rs_2"), call("a")])
        );
    }

    #[test]
    fn two_messages_get_their_text_and_phase() {
        let items = group(
            "Grüße 👋done",
            &[],
            json!([m(7, Some("commentary")), m(4, Some("final_answer"))]),
        );
        assert_eq!(
            replayed(&items),
            json!([
                message("Grüße 👋", Some("commentary")),
                message("done", Some("final_answer")),
            ])
        );
    }

    #[test]
    fn another_text_length_gives_one_message() {
        for (first, second) in [(3, 9), (0, 9), (3, usize::MAX)] {
            let items = group(
                "changed",
                &[],
                json!([
                    m(first, Some("commentary")),
                    m(second, Some("final_answer"))
                ]),
            );
            assert_eq!(
                replayed(&items),
                json!([message("changed", Some("commentary"))]),
                "{first} {second}"
            );
        }
    }

    #[test]
    fn text_without_a_message_entry_goes_first() {
        let items = group("text", &["a"], json!([r("rs_1"), c("a")]));
        assert_eq!(
            replayed(&items),
            json!([message("text", None), reasoning("rs_1"), call("a")])
        );
    }

    #[test]
    fn an_empty_message_entry_is_left_out() {
        let items = group("", &["a"], json!([m(0, None), r("rs_1"), c("a")]));
        assert_eq!(replayed(&items), json!([reasoning("rs_1"), call("a")]));
    }

    #[test]
    fn reasoning_before_an_empty_message_is_left_out() {
        let items = group("", &[], json!([r("rs_1"), m(0, None)]));
        assert_eq!(replayed(&items), json!([]));
    }

    #[test]
    fn a_missing_call_drops_its_reasoning() {
        let items = group("", &["a"], json!([r("rs_1"), c("gone"), r("rs_2"), c("a")]));
        assert_eq!(replayed(&items), json!([reasoning("rs_2"), call("a")]));
    }

    #[test]
    fn an_unlisted_call_goes_last() {
        let items = group("", &["a", "x", "y"], json!([r("rs_1"), c("a")]));
        assert_eq!(
            replayed(&items),
            json!([reasoning("rs_1"), call("a"), call("x"), call("y")])
        );
    }

    #[test]
    fn one_call_id_twice_uses_the_call_once() {
        let items = group("", &["a"], json!([c("a"), r("rs_1"), c("a")]));
        assert_eq!(replayed(&items), json!([call("a")]));
    }

    #[test]
    fn trailing_reasoning_is_left_out() {
        let items = group("text", &[], json!([m(4, None), r("rs_1")]));
        assert_eq!(replayed(&items), json!([message("text", None)]));
    }

    #[test]
    fn reasoning_before_other_is_left_out() {
        let items = group("", &["a"], json!([r("rs_1"), {"type":"other"}, c("a")]));
        assert_eq!(replayed(&items), json!([call("a")]));
    }

    #[test]
    fn two_reasoning_items_before_one_call_stay() {
        let items = group("", &["a"], json!([r("rs_1"), r("rs_2"), c("a")]));
        assert_eq!(
            replayed(&items),
            json!([reasoning("rs_1"), reasoning("rs_2"), call("a")])
        );
    }

    #[test]
    fn another_origin_drops_only_the_reasoning() {
        let items = group("", &["a"], json!([r("rs_1"), c_args("a", "{ }")]));
        let origin = origin("openai", "n");
        let replay = Replay {
            origin: &origin,
            need_encrypted: true,
            reasoning: true,
        };
        assert_eq!(
            output(&items, Some(&replay)),
            json!([call_args("a", "{ }")])
        );
    }

    #[test]
    fn another_provider_name_drops_the_reasoning() {
        let items = group("", &["a"], json!([r("rs_1"), c("a")]));
        let origin = origin("openai_compatible", "m");
        let replay = Replay {
            origin: &origin,
            need_encrypted: true,
            reasoning: true,
        };
        assert_eq!(output(&items, Some(&replay)), json!([call("a")]));
    }

    /// Every tested model accepts the `phase` of another model, so only the
    /// provider name counts.
    #[test]
    fn another_model_of_the_same_provider_keeps_phase() {
        let items = group(
            "text",
            &["a"],
            json!([m(4, Some("commentary")), r("rs_1"), c("a")]),
        );
        let origin = origin("openai", "n");
        let replay = Replay {
            origin: &origin,
            need_encrypted: true,
            reasoning: true,
        };
        assert_eq!(
            output(&items, Some(&replay)),
            json!([message("text", Some("commentary")), call("a")])
        );
    }

    #[test]
    fn another_provider_name_gives_no_phase() {
        let items = group(
            "text",
            &["a"],
            json!([m(4, Some("commentary")), r("rs_1"), c("a")]),
        );
        let origin = origin("openai_compatible", "m");
        let replay = Replay {
            origin: &origin,
            need_encrypted: true,
            reasoning: true,
        };
        let got = output(&items, Some(&replay));
        assert_eq!(got, json!([message("text", None), call("a")]));
        assert!(got[0].get("phase").is_none(), "{got}");
    }

    fn result(call_id: &str) -> Item {
        Item::ToolResult {
            call_id: call_id.to_owned(),
            content: vec![text("ok")],
        }
    }

    fn call_output(call_id: &str) -> Value {
        json!({"type":"function_call_output","call_id":call_id,"output":"ok"})
    }

    #[test]
    fn a_tool_result_ends_the_group() {
        let items = vec![
            assistant(vec![layout(json!([r("rs_1"), c("a"), r("rs_2"), c("b")]))]),
            tool_call("a", json!({})),
            result("a"),
            tool_call("b", json!({})),
            result("b"),
        ];
        assert_eq!(
            replayed(&items),
            json!([
                reasoning("rs_1"),
                call("a"),
                call_output("a"),
                call("b"),
                call_output("b"),
            ])
        );
    }

    #[test]
    fn each_assistant_message_has_its_own_layout() {
        let items = vec![
            assistant(vec![
                text("one"),
                layout(json!([r("rs_1"), m(3, Some("commentary"))])),
            ]),
            assistant(vec![
                text("three"),
                layout(json!([
                    r("rs_2"),
                    m(5, Some("final_answer")),
                    r("rs_3"),
                    c("a")
                ])),
            ]),
            tool_call("a", json!({})),
        ];
        assert_eq!(
            replayed(&items),
            json!([
                reasoning("rs_1"),
                message("one", Some("commentary")),
                reasoning("rs_2"),
                message("three", Some("final_answer")),
                reasoning("rs_3"),
                call("a"),
            ])
        );
    }

    #[test]
    fn one_call_id_in_two_turns_stays_in_its_turn() {
        let turn = |id: &str, arguments: &str, args: Value| {
            vec![
                assistant(vec![layout(json!([r(id), c_args("a", arguments)]))]),
                tool_call("a", args),
                result("a"),
            ]
        };
        let mut items = turn("rs_1", "{ }", json!({}));
        items.extend(turn("rs_2", r#"{ "n": 2 }"#, json!({"n":2})));
        assert_eq!(
            replayed(&items),
            json!([
                reasoning("rs_1"),
                call_args("a", "{ }"),
                call_output("a"),
                reasoning("rs_2"),
                call_args("a", r#"{ "n": 2 }"#),
                call_output("a"),
            ])
        );
    }

    /// A layout that the replay cannot use gives one DEBUG line with no content.
    #[test]
    fn a_fallback_gives_one_debug_line_with_no_content() {
        const SENTINEL: &str = "SMA980_SENTINEL";
        let mut v2 = data(json!([r(SENTINEL)]));
        v2["v"] = json!(2);
        // The typed input item refuses this `phase`, and its error quotes it.
        let bad_phase = data(json!([r(SENTINEL), m(4, Some(SENTINEL))]));
        for bad in [v2, bad_phase] {
            test_tracing::start();
            replayed(&[assistant(vec![
                text("text"),
                part(PROVIDER_DATA_KEY, bad.clone()),
            ])]);
            let lines = test_tracing::captured_with_debug();
            assert_eq!(lines.len(), 1, "{bad}: {lines:?}");
            let (target, fields) = &lines[0];
            assert_eq!(target, "paigasus::openai::responses");
            assert!(fields.contains("layout cannot be used"), "{fields}");
            assert_no_sentinel_in_logs(SENTINEL);
        }

        // A usable layout, a foreign part and no replay give no line.
        test_tracing::start();
        replayed(&group("text", &[], json!([m(4, None)])));
        replayed(&[assistant(vec![text("text"), part("gemini", Value::Null)])]);
        output(
            &[assistant(vec![part(PROVIDER_DATA_KEY, Value::Null)])],
            None,
        );
        assert!(test_tracing::captured_with_debug().is_empty());
    }

    #[test]
    fn no_message_or_call_has_an_id() {
        let items = group("text", &["a"], json!([m(4, None), r("rs_1"), c("a")]));
        let got = replayed(&items);
        assert_eq!(
            got,
            json!([message("text", None), reasoning("rs_1"), call("a")])
        );
        assert!(got[0].get("id").is_none(), "{got}");
        assert!(got[2].get("id").is_none(), "{got}");
        assert_eq!(got[1]["id"], "rs_1");
    }

    #[test]
    fn no_encrypted_content_with_store_false() {
        let bare = json!({"type":"reasoning","item":{"id":"rs_1","summary":[]}});
        let items = group("", &["a"], json!([bare, c("a")]));
        assert_eq!(replayed(&items), json!([call("a")]));

        let origin = origin("openai", "m");
        let replay = Replay {
            origin: &origin,
            need_encrypted: false,
            reasoning: true,
        };
        assert_eq!(
            output(&items, Some(&replay)),
            json!([{"type":"reasoning","id":"rs_1","summary":[]}, call("a")])
        );
    }

    #[test]
    fn reasoning_off_drops_all_reasoning() {
        let items = group("", &["a"], json!([r("rs_1"), c("a")]));
        let origin = origin("openai", "m");
        let replay = Replay {
            origin: &origin,
            need_encrypted: true,
            reasoning: false,
        };
        assert_eq!(output(&items, Some(&replay)), json!([call("a")]));
    }

    #[test]
    fn a_reasoning_item_of_a_wrong_shape_is_left_out() {
        let bad =
            json!({"type":"reasoning","item":{"id":"rs_0","summary":7,"encrypted_content":"e"}});
        let items = group("", &["a"], json!([bad, r("rs_1"), c("a")]));
        assert_eq!(replayed(&items), json!([reasoning("rs_1"), call("a")]));
    }

    fn call_with_stored(args: Value, stored: &str) -> Value {
        replayed(&[
            assistant(vec![layout(json!([r("rs_1"), c_args("a", stored)]))]),
            tool_call("a", args),
        ])
    }

    #[test]
    fn equal_arguments_use_the_stored_string() {
        let stored = r#"{"b": 1, "a": 2}"#;
        assert_eq!(
            call_with_stored(json!({"a":2,"b":1}), stored),
            json!([reasoning("rs_1"), call_args("a", stored)])
        );
    }

    #[test]
    fn changed_arguments_use_the_call() {
        for stored in [r#"{"a": 2}"#, "not json"] {
            assert_eq!(
                call_with_stored(json!({"a":3}), stored),
                json!([reasoning("rs_1"), call_args("a", r#"{"a":3}"#)]),
                "{stored}"
            );
        }
    }

    #[test]
    fn nested_tool_use_is_in_the_group() {
        let items = vec![
            assistant(vec![
                ContentPart::ToolUse {
                    call_id: "a".to_owned(),
                    name: "n".to_owned(),
                    args: json!({}),
                },
                layout(json!([r("rs_1"), c("b"), r("rs_2"), c("a")])),
            ]),
            tool_call("b", json!({})),
            Item::ToolResult {
                call_id: "a".to_owned(),
                content: vec![text("ok")],
            },
        ];
        assert_eq!(
            replayed(&items),
            json!([
                reasoning("rs_1"),
                call("b"),
                reasoning("rs_2"),
                call("a"),
                {"type":"function_call_output","call_id":"a","output":"ok"},
            ])
        );
    }

    #[test]
    fn a_bad_layout_gives_the_form_of_today() {
        let entries = json!([r("rs_1"), c("b"), c("a")]);
        let mut v2 = data(entries.clone());
        v2["v"] = json!(2);
        let mut items_7 = data(entries.clone());
        items_7["items"] = json!(7);
        // The typed input item refuses this `phase`, so the group as a whole
        // goes out as today.
        let unknown_phase = data(json!([r("rs_1"), c("b"), c("a"), m(4, Some("draft"))]));
        for bad in [v2, items_7, Value::Null, unknown_phase] {
            let items = vec![
                assistant(vec![text("text"), part(PROVIDER_DATA_KEY, bad.clone())]),
                tool_call("a", json!({})),
                tool_call("b", json!({})),
            ];
            assert_eq!(replayed(&items), today(&items), "{bad}");
        }
    }

    #[test]
    fn the_first_layout_part_counts() {
        let first = layout(json!([r("rs_1"), c("a")]));
        let second = layout(json!([r("rs_2"), c("a")]));
        let items = vec![
            assistant(vec![first, second.clone()]),
            tool_call("a", json!({})),
        ];
        assert_eq!(replayed(&items), json!([reasoning("rs_1"), call("a")]));

        // A bad first part does not make the second one count.
        let items = vec![
            assistant(vec![part(PROVIDER_DATA_KEY, Value::Null), second]),
            tool_call("a", json!({})),
        ];
        assert_eq!(replayed(&items), json!([call("a")]));
    }

    #[test]
    fn no_replay_ignores_every_layout() {
        let items = group("text", &["a", "b"], json!([r("rs_1"), c("b"), c("a")]));
        assert_eq!(output(&items, None), today(&items));
    }

    #[test]
    fn a_foreign_part_changes_nothing() {
        let items = vec![
            assistant(vec![
                text("text"),
                part("gemini", data(json!([r("rs_1"), c("b"), c("a")]))),
            ]),
            tool_call("a", json!({})),
            tool_call("b", json!({})),
        ];
        assert_eq!(replayed(&items), today(&items));
    }

    /// `value` with the keys of every object in sorted order.
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut keys: Vec<&String> = object.keys().collect();
                keys.sort();
                let mut out = Map::new();
                for key in keys {
                    out.insert(key.clone(), sorted(&object[key.as_str()]));
                }
                Value::Object(out)
            }
            Value::Array(array) => Value::Array(array.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }

    #[test]
    fn sorted_keys_keep_the_arguments() {
        let arguments = r#"{"b": 1,  "a": 2}"#;
        let original = data(json!([r("rs_1"), c_args("a", arguments)]));
        let stored: Value =
            serde_json::from_str(&serde_json::to_string(&sorted(&original)).unwrap()).unwrap();
        let items = |data: Value| {
            vec![
                assistant(vec![part(PROVIDER_DATA_KEY, data)]),
                tool_call("a", json!({"a":2,"b":1})),
            ]
        };
        let got = replayed(&items(stored));
        assert_eq!(got, replayed(&items(original)));
        assert_eq!(got[1]["arguments"], arguments);
    }
}
