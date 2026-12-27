//! The layout of one response of the Responses API.
//!
//! The layout records the order of the output items of a response, and the
//! values that the history of core does not keep: the reasoning items, the
//! `phase` of each message and the exact `arguments` of each call. [`Capture`]
//! reads it from the raw stream events, and one [`ModelEvent::ProviderData`]
//! event carries it. A caller can store it, so its JSON form is a stored
//! format.

use std::collections::BTreeMap;

use async_openai::types::responses::ReasoningItem;
use paigasus_helikon_core::ModelEvent;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::backend::event::SafeType;

/// The `provider` key of the [`ModelEvent::ProviderData`] events of the
/// Responses backend.
///
/// The event holds the layout of one response: its reasoning items and the
/// order of its output items. A caller that stores a history keeps these parts
/// and sends them back unchanged.
pub const PROVIDER_DATA_KEY: &str = "openai_responses";

/// The version of the JSON form of [`Layout`].
const VERSION: u32 = 1;

/// The values of `phase` that the layout keeps.
const PHASES: [&str; 2] = ["commentary", "final_answer"];

/// The model that made a response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Origin {
    /// The provider name of the model.
    pub provider: String,
    /// The model id.
    pub model: String,
}

/// One output item of a response.
///
/// Its `Debug` form shows the kind of the entry only, because an entry can hold
/// encrypted reasoning or tool arguments.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Entry {
    /// A reasoning item.
    Reasoning {
        /// The raw item without its `type` key.
        item: Map<String, Value>,
    },
    /// An assistant message.
    Message {
        /// The item id.
        id: Option<String>,
        /// A known `phase` value.
        phase: Option<String>,
        /// The number of Unicode scalar values in the output text and the
        /// refusal text.
        chars: usize,
    },
    /// A function call.
    Call {
        /// The item id.
        id: Option<String>,
        /// The id that the tool result refers to.
        call_id: String,
        /// The exact `arguments` string of the vendor.
        arguments: String,
    },
    /// An item of any other type, a malformed item, or a function call that
    /// did not complete. The replay sends nothing for it. It keeps the
    /// position, so that the reasoning before it does not go to the next item.
    Other,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Reasoning { .. } => "Reasoning",
            Self::Message { .. } => "Message",
            Self::Call { .. } => "Call",
            Self::Other => "Other",
        })
    }
}

/// The `data` of the [`ModelEvent::ProviderData`] event of one response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Layout {
    /// The version of this form.
    pub v: u32,
    /// The model that made the response.
    pub origin: Origin,
    /// The output items in `output_index` order.
    pub items: Vec<Entry>,
}

impl Layout {
    /// Read the `data` of a stored event.
    ///
    /// `None` for a version that is not [`VERSION`] or for a wrong shape.
    pub(crate) fn parse(data: &Value) -> Option<Layout> {
        Layout::deserialize(data)
            .ok()
            .filter(|layout| layout.v == VERSION)
    }
}

#[derive(Deserialize)]
struct RawMessage {
    id: Option<String>,
    phase: Option<Value>,
    content: Vec<RawPart>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RawPart {
    OutputText {
        text: String,
    },
    Refusal {
        refusal: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct RawCall {
    id: Option<String>,
    call_id: String,
    arguments: String,
    status: Option<String>,
}

/// Collects the layout of one response from the raw stream events.
///
/// It never fails. An item that it cannot read becomes [`Entry::Other`].
pub(crate) struct Capture {
    origin: Origin,
    /// The items by `output_index`. The terminal event does not replace an
    /// entry.
    items: BTreeMap<u64, Entry>,
}

impl Capture {
    /// Create an empty capture for one response of `origin`.
    pub(crate) fn new(origin: Origin) -> Self {
        Self {
            origin,
            items: BTreeMap::new(),
        }
    }

    /// Read one raw event. Call it before the pre-pass removes unread items.
    ///
    /// The item of a `response.output_item.done` event goes in at its
    /// `output_index`. `response.completed` and `response.incomplete` fill only
    /// the positions that had no such event: the `encrypted_content` of the
    /// done event is the complete one.
    pub(crate) fn observe(&mut self, event: &Value) {
        match event.get("type").and_then(Value::as_str) {
            Some("response.output_item.done") => {
                let index = event.get("output_index").and_then(Value::as_u64);
                if let (Some(index), Some(item)) = (index, event.get("item")) {
                    self.items.insert(index, entry_of(item));
                }
            }
            Some("response.completed" | "response.incomplete") => {
                let output = event
                    .get("response")
                    .and_then(|r| r.get("output"))
                    .and_then(Value::as_array);
                for (index, item) in (0..).zip(output.into_iter().flatten()) {
                    self.items.entry(index).or_insert_with(|| entry_of(item));
                }
            }
            _ => {}
        }
    }

    /// The event of the response, or `None` if it has no reasoning item and no
    /// `phase`. So the history of a model without reasoning does not change.
    ///
    /// It takes the items, so call it one time.
    pub(crate) fn finish(&mut self) -> Option<ModelEvent> {
        let items: Vec<Entry> = std::mem::take(&mut self.items).into_values().collect();
        let needed = items.iter().any(|entry| {
            matches!(
                entry,
                Entry::Reasoning { .. } | Entry::Message { phase: Some(_), .. }
            )
        });
        if !needed {
            return None;
        }
        let layout = Layout {
            v: VERSION,
            origin: self.origin.clone(),
            items,
        };
        Some(ModelEvent::ProviderData {
            provider: PROVIDER_DATA_KEY.to_owned(),
            call_id: None,
            data: serde_json::to_value(layout).ok()?,
        })
    }
}

/// The entry of one raw output item. A malformed item and a call that did not
/// complete give [`Entry::Other`].
fn entry_of(item: &Value) -> Entry {
    let item_type = item.get("type").and_then(Value::as_str);
    let entry = match item_type {
        Some("reasoning") => reasoning_entry(item),
        Some("message") => message_entry(item),
        Some("function_call") => match RawCall::deserialize(item) {
            // The arguments of such a call can be cut off, so the entry is
            // `Other`. A later `completed` entry can clear the cut. Then the
            // call runs, and the layout keeps `Other`.
            Ok(call) if !matches!(call.status.as_deref(), None | Some("completed")) => {
                Some(Entry::Other)
            }
            Ok(call) => Some(Entry::Call {
                id: call.id,
                call_id: call.call_id,
                arguments: call.arguments,
            }),
            Err(_) => None,
        },
        Some(_) => Some(Entry::Other),
        None => None,
    };
    entry.unwrap_or_else(|| {
        // The type only. The item can hold reasoning or tool arguments.
        tracing::debug!(
            target: "paigasus::openai::responses",
            item_type = SafeType::new(item_type.unwrap_or("none")).as_str(),
            "an item of a wrong shape keeps only its position in the layout"
        );
        Entry::Other
    })
}

/// A reasoning item, if it has the shape of a reasoning input item.
fn reasoning_entry(item: &Value) -> Option<Entry> {
    let mut item = item.as_object()?.clone();
    item.remove("type");
    ReasoningItem::deserialize(Value::Object(item.clone())).ok()?;
    Some(Entry::Reasoning { item })
}

/// A message with the length of its text.
fn message_entry(item: &Value) -> Option<Entry> {
    let message = RawMessage::deserialize(item).ok()?;
    let chars = message
        .content
        .iter()
        .map(|part| match part {
            RawPart::OutputText { text } => text.chars().count(),
            RawPart::Refusal { refusal } => refusal.chars().count(),
            RawPart::Unknown => 0,
        })
        .sum();
    let phase = message
        .phase
        .as_ref()
        .and_then(Value::as_str)
        .filter(|phase| PHASES.contains(phase))
        .map(str::to_owned);
    Some(Entry::Message {
        id: message.id,
        phase,
        chars,
    })
}

#[cfg(test)]
mod tests {
    use paigasus_helikon_core::{ContentPart, Item};
    use serde_json::json;

    use super::*;
    use crate::backend::test_support::assert_no_sentinel_in_logs;
    use crate::test_tracing;
    use crate::translate::request::{to_input_items, Replay};

    fn done(output_index: u64, item: Value) -> Value {
        json!({"type":"response.output_item.done","output_index":output_index,"item":item})
    }

    fn completed(output: Value) -> Value {
        json!({"type":"response.completed","response":{"output":output}})
    }

    /// Feed `events` to a capture and give the `data` of its event.
    fn capture(events: &[Value]) -> Option<Value> {
        let mut capture = Capture::new(Origin {
            provider: "openai".to_owned(),
            model: "gpt-6-luna".to_owned(),
        });
        for event in events {
            capture.observe(event);
        }
        match capture.finish()? {
            ModelEvent::ProviderData {
                provider,
                call_id,
                data,
            } => {
                assert_eq!(provider, "openai_responses");
                assert_eq!(call_id, None);
                Some(data)
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    fn layout(items: Value) -> Option<Value> {
        Some(json!({
            "v": 1,
            "origin": {"provider": "openai", "model": "gpt-6-luna"},
            "items": items
        }))
    }

    fn reasoning(id: &str) -> Value {
        json!({"type":"reasoning","id":id,"summary":[],"encrypted_content":"enc"})
    }

    fn reasoning_entry(id: &str) -> Value {
        json!({"type":"reasoning","item":{"id":id,"summary":[],"encrypted_content":"enc"}})
    }

    fn message(phase: Option<&str>, content: Value) -> Value {
        let mut item = json!({
            "type":"message","id":"msg_1","role":"assistant","status":"completed",
            "content":content
        });
        if let Some(phase) = phase {
            item["phase"] = json!(phase);
        }
        item
    }

    fn message_entry(phase: Option<&str>, chars: usize) -> Value {
        json!({"type":"message","id":"msg_1","phase":phase,"chars":chars})
    }

    fn text(text: &str) -> Value {
        json!({"type":"output_text","text":text,"annotations":[]})
    }

    fn call(arguments: &str, status: &str) -> Value {
        json!({
            "type":"function_call","id":"fc_1","call_id":"call_9","name":"n",
            "arguments":arguments,"status":status
        })
    }

    fn call_entry(arguments: &str) -> Value {
        json!({"type":"call","id":"fc_1","call_id":"call_9","arguments":arguments})
    }

    #[test]
    fn captures_the_items_in_output_index_order() {
        let got = capture(&[
            done(2, call("{}", "completed")),
            done(0, reasoning("rs_1")),
            done(1, message(Some("commentary"), json!([text("Hé")]))),
        ]);
        assert_eq!(
            got,
            layout(json!([
                reasoning_entry("rs_1"),
                message_entry(Some("commentary"), 2),
                call_entry("{}"),
            ]))
        );
    }

    #[test]
    fn chars_counts_text_and_refusal() {
        let content = json!([text("ab"), {"type":"refusal","refusal":"cde"}]);
        let got = capture(&[done(0, message(Some("final_answer"), content))]);
        assert_eq!(got, layout(json!([message_entry(Some("final_answer"), 5)])));
    }

    #[test]
    fn a_missing_done_event_comes_from_the_terminal_output() {
        for terminal in ["response.completed", "response.incomplete"] {
            let mut in_output = reasoning("rs_1");
            in_output["encrypted_content"] = json!("other value");
            let got = capture(&[
                done(0, reasoning("rs_1")),
                json!({"type":terminal,"response":{"output":[
                    in_output,
                    call("{}", "completed"),
                ]}}),
            ]);
            assert_eq!(
                got,
                layout(json!([reasoning_entry("rs_1"), call_entry("{}")])),
                "{terminal}"
            );
        }
    }

    #[test]
    fn no_reasoning_and_no_phase_gives_no_part() {
        let got = capture(&[
            done(0, message(None, json!([text("ab")]))),
            done(1, call("{}", "completed")),
            completed(json!([])),
        ]);
        assert_eq!(got, None);

        for (name, item) in [
            ("only an incomplete call", call("{\"a\":", "incomplete")),
            (
                "only a malformed item",
                json!({"type":"message","id":"msg_1","content":7}),
            ),
        ] {
            let got = capture(&[done(0, item), completed(json!([]))]);
            assert_eq!(got, None, "{name}");
        }
    }

    #[test]
    fn a_phase_without_reasoning_gives_a_part() {
        let got = capture(&[done(0, message(Some("final_answer"), json!([text("ab")])))]);
        assert_eq!(got, layout(json!([message_entry(Some("final_answer"), 2)])));
    }

    #[test]
    fn an_unknown_phase_is_no_phase() {
        let got = capture(&[
            done(0, reasoning("rs_1")),
            done(1, message(Some("draft"), json!([text("ab")]))),
        ]);
        assert_eq!(
            got,
            layout(json!([reasoning_entry("rs_1"), message_entry(None, 2)]))
        );
    }

    #[test]
    fn an_incomplete_call_is_other() {
        let got = capture(&[
            done(0, reasoning("rs_1")),
            done(1, call("{\"a\":", "incomplete")),
            completed(json!([reasoning("rs_1"), call("{}", "completed")])),
        ]);
        assert_eq!(
            got,
            layout(json!([reasoning_entry("rs_1"), {"type":"other"}]))
        );
    }

    #[test]
    fn an_unknown_item_type_is_other() {
        let got = capture(&[
            done(0, reasoning("rs_1")),
            done(1, json!({"type":"future_call","id":"x"})),
            done(2, call("{}", "completed")),
        ]);
        assert_eq!(
            got,
            layout(json!([
                reasoning_entry("rs_1"),
                {"type":"other"},
                call_entry("{}"),
            ]))
        );
    }

    #[test]
    fn a_malformed_item_is_other() {
        let bad = [
            (
                "reasoning with `summary: 7`",
                json!({"type":"reasoning","id":"SMA980_SENTINEL","summary":7,
                       "encrypted_content":"SMA980_SENTINEL"}),
            ),
            (
                "message with `content: 7`",
                json!({"type":"message","id":"SMA980_SENTINEL","content":7,
                       "phase":"SMA980_SENTINEL"}),
            ),
            (
                "call with no `call_id`",
                json!({"type":"function_call","id":"SMA980_SENTINEL",
                       "arguments":"SMA980_SENTINEL","status":"completed"}),
            ),
            (
                "item with no `type`",
                json!({"id":"SMA980_SENTINEL","encrypted_content":"SMA980_SENTINEL"}),
            ),
        ];
        for (name, item) in bad {
            test_tracing::start();
            let got = capture(&[done(0, item), done(1, reasoning("rs_2"))]);
            assert_eq!(
                got,
                layout(json!([{"type":"other"}, reasoning_entry("rs_2")])),
                "{name}"
            );
            assert!(
                test_tracing::captured_with_debug()
                    .iter()
                    .any(|(target, fields)| target == "paigasus::openai::responses"
                        && fields.contains("item of a wrong shape")),
                "{name}"
            );
            assert_no_sentinel_in_logs("SMA980_SENTINEL");
        }
    }

    /// Design 5.2: a left-out entry keeps its position, so the reasoning
    /// before it does not go to the next item.
    #[test]
    fn reasoning_before_a_malformed_item_is_not_replayed() {
        let data = capture(&[
            done(0, reasoning("rs_1")),
            done(1, json!({"type":"message","id":"msg_1","content":7})),
            done(2, call("{}", "completed")),
        ])
        .expect("a layout");
        let items = [
            Item::AssistantMessage {
                content: vec![ContentPart::ProviderData {
                    provider: PROVIDER_DATA_KEY.to_owned(),
                    call_id: None,
                    data,
                }],
                agent: None,
            },
            Item::ToolCall {
                call_id: "call_9".to_owned(),
                name: "n".to_owned(),
                args: json!({}),
            },
        ];
        let origin = Origin {
            provider: "openai".to_owned(),
            model: "gpt-6-luna".to_owned(),
        };
        let replay = Replay {
            origin: &origin,
            need_encrypted: true,
            reasoning: true,
        };
        let input = to_input_items(&items, Some(&replay)).unwrap();
        assert_eq!(
            serde_json::to_value(input).unwrap(),
            json!([{"type":"function_call","call_id":"call_9","name":"n","arguments":"{}"}])
        );
    }

    #[test]
    fn parse_reads_only_version_1_and_the_right_shape() {
        let stored = layout(json!([reasoning_entry("rs_1"), {"type":"other"}])).unwrap();
        let parsed = Layout::parse(&stored).expect("a layout of version 1");
        assert_eq!(serde_json::to_value(parsed).unwrap(), stored);

        let mut v2 = stored.clone();
        v2["v"] = json!(2);
        let mut items_7 = stored.clone();
        items_7["items"] = json!(7);
        for bad in [v2, items_7, Value::Null] {
            assert_eq!(Layout::parse(&bad), None, "{bad}");
        }
    }

    #[test]
    fn debug_shows_the_kinds_of_the_entries_only() {
        let secret = "SMA980_SENTINEL";
        let stored = json!({
            "v": 1,
            "origin": {"provider": "openai", "model": "gpt-6-luna"},
            "items": [
                {"type":"reasoning","item":{"id":secret,"summary":[],"encrypted_content":secret}},
                {"type":"message","id":secret,"phase":secret,"chars":1},
                {"type":"call","id":secret,"call_id":secret,"arguments":secret},
                {"type":"other"},
            ]
        });
        let parsed: Layout = serde_json::from_value(stored).unwrap();
        let debug = format!("{parsed:?}");
        assert!(!debug.contains(secret), "{debug}");
        assert!(
            debug.contains("items: [Reasoning, Message, Call, Other]"),
            "{debug}"
        );
    }

    #[test]
    fn arguments_stay_byte_identical() {
        let arguments = r#"{"b": 1,  "a": 2}"#;
        let got = capture(&[
            done(0, reasoning("rs_1")),
            done(1, call(arguments, "completed")),
        ]);
        assert_eq!(
            got,
            layout(json!([reasoning_entry("rs_1"), call_entry(arguments)]))
        );
    }
}
