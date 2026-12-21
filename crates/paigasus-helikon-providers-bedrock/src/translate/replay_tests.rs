//! Tests of the reasoning-block replay (SMA-846): the keep rule, the
//! strip-and-translate-again loop and the sort by response order.

use insta::assert_json_snapshot;
use paigasus_helikon_core::{ContentPart, Item, ModelRequest, ToolChoice, ToolDef};
use serde_json::{json, Value};

use super::request::{
    items_to_messages, items_to_messages_with_replay, messages_to_wire_json, TranslatedMessages,
};
use super::{build_request, strip_bedrock_parts, to_wire_json};
use crate::builder::Config;
use crate::policy::OutputPath;
use crate::provider_data::{part, BedrockData, ReasoningBlock};
use crate::settings::ExtendedThinking;
use paigasus_helikon_core::ModelError;

// ── Part helpers ──────────────────────────────────────────────────────────────

fn block(index: u32, sig: &str) -> ContentPart {
    part(
        BedrockData::Block {
            index,
            block: ReasoningBlock::ReasoningText {
                text: String::new(),
                signature: sig.to_owned(),
            },
        },
        None,
    )
}

fn redacted(index: u32, bytes: &[u8]) -> ContentPart {
    part(
        BedrockData::Block {
            index,
            block: ReasoningBlock::redacted(bytes),
        },
        None,
    )
}

fn text_pos(index: u32, bytes: u64) -> ContentPart {
    part(BedrockData::Text { index, bytes }, None)
}

fn tool_pos(index: u32, call_id: &str) -> ContentPart {
    part(BedrockData::ToolUse { index }, Some(call_id))
}

// ── Item helpers (as in the `request.rs` tests) ──────────────────────────────

fn text(t: &str) -> ContentPart {
    ContentPart::Text { text: t.to_owned() }
}

fn user(content: Vec<ContentPart>) -> Item {
    Item::UserMessage { content }
}

fn assistant(content: Vec<ContentPart>) -> Item {
    Item::AssistantMessage {
        content,
        agent: None,
    }
}

fn tool_use_part(id: &str) -> ContentPart {
    ContentPart::ToolUse {
        call_id: id.to_owned(),
        name: "ping".to_owned(),
        args: json!({}),
    }
}

fn named_call(id: &str, name: &str) -> Item {
    Item::ToolCall {
        call_id: id.to_owned(),
        name: name.to_owned(),
        args: json!({}),
    }
}

fn call_item(id: &str) -> Item {
    named_call(id, "ping")
}

/// `r1` answers `t1`, and so on.
fn res(id: &str) -> Item {
    Item::ToolResult {
        call_id: id.to_owned(),
        content: vec![text(&id.replace('t', "r"))],
    }
}

// ── Projection helpers ───────────────────────────────────────────────────────

fn tu(id: &str) -> Value {
    json!({"type": "tool_use", "toolUseId": id, "name": "ping"})
}

fn tu_named(id: &str, name: &str) -> Value {
    json!({"type": "tool_use", "toolUseId": id, "name": name})
}

fn tr(id: &str) -> Value {
    json!({"type": "tool_result", "toolUseId": id, "content": id.replace('t', "r")})
}

fn tx(s: &str) -> Value {
    json!({"type": "text", "text": s})
}

fn rs(sig: &str) -> Value {
    json!({"type": "reasoning_text", "text": "", "signature": sig})
}

fn msg(role: &str, content: Vec<Value>) -> Value {
    json!({"role": role, "content": content})
}

fn outcome(r: Result<TranslatedMessages, ModelError>) -> Result<Value, String> {
    r.map(|tm| messages_to_wire_json(&tm)["messages"].clone())
        .map_err(|e| e.to_string())
}

/// The messages of the replay translator.
fn replay(items: &[Item]) -> Result<Value, String> {
    outcome(items_to_messages_with_replay(items))
}

/// The messages that `main` gives: no part of this crate.
fn main_of(items: &[Item]) -> Result<Value, String> {
    outcome(items_to_messages(&strip_bedrock_parts(items)))
}

fn thinking_cfg(id: &str) -> Config {
    let mut cfg = crate::builder::offline_config(id);
    cfg.reasoning.thinking = ExtendedThinking::Adaptive;
    cfg
}

// ── Histories ─────────────────────────────────────────────────────────────────

/// `[user, assistant[Text "Hi", block 0, text 1, tool_use 2 (t1)], t1, r1, user]`.
fn response_order_history(first: ContentPart) -> Vec<Item> {
    vec![
        user(vec![text("q")]),
        assistant(vec![text("Hi"), first, text_pos(1, 2), tool_pos(2, "t1")]),
        call_item("t1"),
        res("t1"),
        user(vec![text("next")]),
    ]
}

/// Histories of the `request.rs` tests, with no part of this crate.
fn main_histories() -> Vec<Vec<Item>> {
    vec![
        // two_rounds
        vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            call_item("t1"),
            res("t1"),
            call_item("t2"),
        ],
        // blank text between real turns
        vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            user(vec![text("  ")]),
            user(vec![text("r")]),
        ],
        // multi_round_tool_loop_without_assistant_text_alternates
        vec![
            user(vec![text("q")]),
            call_item("t1"),
            res("t1"),
            call_item("t2"),
            res("t2"),
            assistant(vec![text("done")]),
        ],
        // reasoning_only_multi_round_loop_alternates
        vec![
            user(vec![text("q")]),
            assistant(vec![ContentPart::Reasoning {
                text: "thinking".to_owned(),
            }]),
            call_item("t1"),
            res("t1"),
            call_item("t2"),
            res("t2"),
            assistant(vec![text("done")]),
        ],
        // interleaved_parallel_round_is_not_split
        vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_part("t1"), tool_use_part("t2")]),
            res("t1"),
            call_item("t3"),
            res("t2"),
            res("t3"),
        ],
        // out_of_order_results_keep_one_round
        vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_part("t1"), tool_use_part("t2")]),
            res("t2"),
            res("t1"),
            assistant(vec![text("done")]),
        ],
        // dropped_assistant_inside_open_round_does_not_split_it
        vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_part("t1"), tool_use_part("t2")]),
            res("t1"),
            assistant(vec![text("")]),
            res("t2"),
            assistant(vec![text("done")]),
        ],
        // dropped_assistant_between_result_and_user_keeps_one_user_turn
        vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_part("t1")]),
            res("t1"),
            assistant(vec![ContentPart::Reasoning {
                text: "thinking".to_owned(),
            }]),
            user(vec![text("next")]),
        ],
        // text_assistant_inside_open_round_joins_it
        vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            call_item("t1"),
            call_item("t2"),
            res("t1"),
            call_item("t3"),
            assistant(vec![text("b")]),
            res("t2"),
            res("t3"),
        ],
        // nested_tool_use_inside_open_round_joins_it
        vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_part("t1"), tool_use_part("t2")]),
            res("t1"),
            assistant(vec![tool_use_part("t3")]),
            res("t2"),
            res("t3"),
        ],
        // nested_tool_use_after_answered_round_starts_new_round
        vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_part("t1")]),
            res("t1"),
            assistant(vec![tool_use_part("t2")]),
            res("t2"),
        ],
        // trailing_blank_user_after_assistant_is_error
        vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            user(vec![text("")]),
        ],
        // only_blank_user_returns_error
        vec![user(vec![text("")])],
        // caller_prefill_is_sent
        vec![user(vec![text("q")]), assistant(vec![text("a")])],
    ]
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[test]
fn no_bedrock_data_gives_main_messages() {
    for items in main_histories() {
        let out = replay(&items);
        assert_eq!(out, main_of(&items));
        assert_eq!(out, outcome(items_to_messages(&items)));
    }
}

#[test]
fn blocks_go_back_in_response_order() {
    let items = response_order_history(block(0, "SIG_FAKE_1"));
    assert_eq!(
        replay(&items).unwrap(),
        json!([
            msg("user", vec![tx("q")]),
            msg("assistant", vec![rs("SIG_FAKE_1"), tx("Hi"), tu("t1")]),
            msg("user", vec![tr("t1"), tx("next")]),
        ])
    );
}

#[test]
fn foreign_provider_data_is_ignored() {
    // This crate has no tracing capture helper, so the test asserts on the
    // output only (the `provider_data_dropped_without_warning` pattern).
    let foreign = |data: Value| ContentPart::ProviderData {
        provider: "anthropic".to_owned(),
        call_id: None,
        data,
    };
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![
            text("a"),
            foreign(
                json!({"kind":"block","index":0,"block":{"type":"thinking","thinking":"t","signature":"SIG_FAKE_1"}}),
            ),
            foreign(
                json!({"kind":"block","index":0,"block":{"type":"reasoning_text","text":"","signature":"SIG_FAKE_2"}}),
            ),
        ]),
        user(vec![text("next")]),
    ];
    let out = replay(&items);
    assert_eq!(out, main_of(&items));
    let s = out.unwrap().to_string();
    assert!(!s.contains("SIG_FAKE_1") && !s.contains("SIG_FAKE_2"));
}

#[test]
fn malformed_part_and_failed_check_are_skipped() {
    let malformed = ContentPart::ProviderData {
        provider: crate::PROVIDER_DATA_KEY.to_owned(),
        call_id: None,
        data: json!({"kind": "block"}),
    };
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![text("a"), malformed, block(0, ""), text_pos(1, 1)]),
        user(vec![text("next")]),
    ];
    assert_eq!(replay(&items), main_of(&items));
}

#[test]
fn repeated_tool_use_id_takes_positions_in_order() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![
            block(3, "SIG_FAKE_1"),
            tool_pos(2, "t1"),
            tool_pos(4, "t1"),
        ]),
        named_call("t1", "first"),
        named_call("t1", "second"),
        res("t1"),
        user(vec![text("next")]),
    ];
    assert_eq!(
        replay(&items).unwrap(),
        json!([
            msg("user", vec![tx("q")]),
            msg(
                "assistant",
                vec![
                    tu_named("t1", "first"),
                    rs("SIG_FAKE_1"),
                    tu_named("t1", "second")
                ]
            ),
            msg("user", vec![tr("t1"), tx("next")]),
        ])
    );
}

#[test]
fn orphan_position_is_ignored() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![
            block(0, "SIG_FAKE_1"),
            tool_pos(5, "gone"),
            tool_pos(2, "t1"),
        ]),
        call_item("t1"),
        res("t1"),
        user(vec![text("next")]),
    ];
    assert_eq!(
        replay(&items).unwrap(),
        json!([
            msg("user", vec![tx("q")]),
            msg("assistant", vec![rs("SIG_FAKE_1"), tu("t1")]),
            msg("user", vec![tr("t1"), tx("next")]),
        ])
    );
}

#[test]
fn source_with_only_positions_builds_as_main() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![text("Hi"), text_pos(0, 2), tool_pos(1, "t1")]),
        call_item("t1"),
        res("t1"),
        user(vec![text("next")]),
    ];
    assert_eq!(replay(&items), main_of(&items));
}

fn join_history(nested: bool) -> Vec<Item> {
    let mut source = vec![block(0, "SIG_FAKE_1"), tool_pos(1, "t3")];
    if nested {
        source.push(tool_use_part("t3"));
    }
    let mut items = vec![
        user(vec![text("q")]),
        call_item("t1"),
        call_item("t2"),
        res("t1"),
        assistant(source),
    ];
    if !nested {
        items.push(call_item("t3"));
    }
    items.extend([res("t2"), res("t3"), user(vec![text("next")])]);
    items
}

fn join_expected() -> Value {
    json!([
        msg("user", vec![tx("q")]),
        msg(
            "assistant",
            vec![tu("t1"), tu("t2"), rs("SIG_FAKE_1"), tu("t3")]
        ),
        msg("user", vec![tr("t1"), tr("t2"), tr("t3"), tx("next")]),
    ])
}

#[test]
fn join_with_reasoning_item_form() {
    assert_eq!(replay(&join_history(false)).unwrap(), join_expected());
}

#[test]
fn join_with_reasoning_tool_use_part_form() {
    assert_eq!(replay(&join_history(true)).unwrap(), join_expected());
}

#[test]
fn nested_tool_use_takes_slots_like_a_standalone_call() {
    let nested = vec![
        user(vec![text("q")]),
        assistant(vec![block(0, "SIG_FAKE_1"), tool_pos(1, "t1")]),
        assistant(vec![tool_use_part("t1")]),
        res("t1"),
        user(vec![text("next")]),
    ];
    let standalone = vec![
        user(vec![text("q")]),
        assistant(vec![block(0, "SIG_FAKE_1"), tool_pos(1, "t1")]),
        call_item("t1"),
        res("t1"),
        user(vec![text("next")]),
    ];
    let out = replay(&nested).unwrap();
    assert_eq!(out, replay(&standalone).unwrap());
    assert!(out.to_string().contains("SIG_FAKE_1"));
}

#[test]
fn nested_tool_use_with_an_unsupported_part_takes_slots() {
    let plain = vec![
        user(vec![text("q")]),
        assistant(vec![block(0, "SIG_FAKE_1"), tool_pos(1, "t1")]),
        assistant(vec![tool_use_part("t1")]),
        res("t1"),
        user(vec![text("next")]),
    ];
    let with_image = vec![
        user(vec![text("q")]),
        assistant(vec![block(0, "SIG_FAKE_1"), tool_pos(1, "t1")]),
        assistant(vec![
            tool_use_part("t1"),
            ContentPart::Image {
                source: paigasus_helikon_core::MediaSource::Url {
                    url: "https://example.invalid/fake.png".to_owned(),
                },
            },
        ]),
        res("t1"),
        user(vec![text("next")]),
    ];
    let out = replay(&with_image).unwrap();
    assert_eq!(out, replay(&plain).unwrap());
    assert!(out.to_string().contains("SIG_FAKE_1"));
}

#[test]
fn nested_tool_use_after_a_new_user_turn_takes_no_old_position() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![block(0, "SIG_FAKE_1"), tool_pos(1, "t1")]),
        call_item("t1"),
        res("t1"),
        user(vec![text("again")]),
        assistant(vec![tool_use_part("t1")]),
        res("t1"),
        user(vec![text("next")]),
    ];
    let out = replay(&items).unwrap().to_string();
    assert_eq!(out.matches("SIG_FAKE_1").count(), 1);
}

#[test]
fn hand_off_transcript_with_reasoning_only_item() {
    let items = vec![
        user(vec![text("q")]),
        Item::AssistantMessage {
            content: vec![text("handing off")],
            agent: Some("triage".to_owned()),
        },
        Item::AssistantMessage {
            content: vec![block(0, "SIG_FAKE_1")],
            agent: Some("billing".to_owned()),
        },
        user(vec![text("next")]),
    ];
    assert_eq!(replay(&items), main_of(&items));
}

#[test]
fn last_assistant_message_keeps_no_reasoning() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![
            text("partial"),
            block(0, "SIG_FAKE_1"),
            text_pos(1, 7),
        ]),
    ];
    assert_eq!(replay(&items), main_of(&items));
}

/// SMA-956: the finalizing request ends with a user message, so the answer
/// is not the last message and keeps its reasoning block.
#[test]
fn finalizing_shape_sends_the_reasoning_of_the_answer() {
    let finalizing = "Give your final answer as a JSON value that matches the `Answer` schema. Reply with ONLY the JSON value — no prose, no code fences.";
    let items = vec![
        user(vec![text("q")]),
        call_item("t1"),
        res("t1"),
        assistant(vec![text("a"), block(0, "S1"), text_pos(1, 1)]),
        user(vec![text(finalizing)]),
    ];
    assert_eq!(
        replay(&items),
        Ok(json!([
            msg("user", vec![tx("q")]),
            msg("assistant", vec![tu("t1")]),
            msg("user", vec![tr("t1")]),
            msg("assistant", vec![rs("S1"), tx("a")]),
            msg("user", vec![tx(finalizing)]),
        ]))
    );
}

#[test]
fn dropped_assistant_between_result_and_user_keeps_one_user_turn_with_reasoning() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![tool_use_part("t1")]),
        res("t1"),
        assistant(vec![
            ContentPart::Reasoning {
                text: "thinking".to_owned(),
            },
            block(0, "SIG_FAKE_1"),
        ]),
        user(vec![text("next")]),
    ];
    assert_eq!(replay(&items), main_of(&items));
}

#[test]
fn dropped_assistant_inside_open_round_with_reasoning_builds_as_main() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![tool_use_part("t1"), tool_use_part("t2")]),
        res("t1"),
        assistant(vec![text(""), block(0, "SIG_FAKE_1")]),
        res("t2"),
        assistant(vec![text("done")]),
    ];
    assert_eq!(replay(&items), main_of(&items));
}

#[test]
fn sma824_shapes_keep_reasoning_beside_their_tool_use() {
    // text_assistant_inside_open_round_joins_it: the calls are items
    // after `a`. The text has no position, so it goes just before the first
    // keyed call; the reasoning block (index 0) goes before both. The text
    // `b` now joins the open round.
    let text_joins = vec![
        user(vec![text("q")]),
        assistant(vec![text("a"), block(0, "SIG_FAKE_1"), tool_pos(1, "t1")]),
        call_item("t1"),
        call_item("t2"),
        res("t1"),
        call_item("t3"),
        assistant(vec![text("b")]),
        res("t2"),
        res("t3"),
    ];
    assert_eq!(
        replay(&text_joins).unwrap(),
        json!([
            msg("user", vec![tx("q")]),
            msg(
                "assistant",
                vec![
                    rs("SIG_FAKE_1"),
                    tx("a"),
                    tu("t1"),
                    tu("t2"),
                    tu("t3"),
                    tx("b")
                ]
            ),
            msg("user", vec![tr("t1"), tr("t2"), tr("t3")]),
        ])
    );

    // nested_tool_use_inside_open_round_joins_it
    let joins = vec![
        user(vec![text("q")]),
        assistant(vec![tool_use_part("t1"), tool_use_part("t2")]),
        res("t1"),
        assistant(vec![
            tool_use_part("t3"),
            block(0, "SIG_FAKE_1"),
            tool_pos(1, "t3"),
        ]),
        res("t2"),
        res("t3"),
    ];
    assert_eq!(
        replay(&joins).unwrap(),
        json!([
            msg("user", vec![tx("q")]),
            msg(
                "assistant",
                vec![tu("t1"), tu("t2"), rs("SIG_FAKE_1"), tu("t3")]
            ),
            msg("user", vec![tr("t1"), tr("t2"), tr("t3")]),
        ])
    );

    // nested_tool_use_after_answered_round_starts_new_round
    let new_round = vec![
        user(vec![text("q")]),
        assistant(vec![tool_use_part("t1")]),
        res("t1"),
        assistant(vec![
            tool_use_part("t2"),
            block(0, "SIG_FAKE_1"),
            tool_pos(1, "t2"),
        ]),
        res("t2"),
    ];
    assert_eq!(
        replay(&new_round).unwrap(),
        json!([
            msg("user", vec![tx("q")]),
            msg("assistant", vec![tu("t1")]),
            msg("user", vec![tr("t1")]),
            msg("assistant", vec![rs("SIG_FAKE_1"), tu("t2")]),
            msg("user", vec![tr("t2")]),
        ])
    );
}

/// `[user, assistant[block 0, tool_use 1 (t1)], <between>, t1, r1, user]`.
fn source_then_call_history(between: Option<Item>) -> Vec<Item> {
    let mut items = vec![
        user(vec![text("q")]),
        assistant(vec![block(0, "SIG_FAKE_1"), tool_pos(1, "t1")]),
    ];
    items.extend(between);
    items.extend([call_item("t1"), res("t1"), user(vec![text("next")])]);
    items
}

fn source_then_call_expected() -> Value {
    json!([
        msg("user", vec![tx("q")]),
        msg("assistant", vec![rs("SIG_FAKE_1"), tu("t1")]),
        msg("user", vec![tr("t1"), tx("next")]),
    ])
}

#[test]
fn call_after_source_keeps_reasoning() {
    let items = source_then_call_history(None);
    assert_eq!(replay(&items).unwrap(), source_then_call_expected());
}

#[test]
fn blank_user_message_does_not_end_the_source() {
    // `main` drops the blank user message, so the call joins the wire
    // message of the source.
    let items = source_then_call_history(Some(user(vec![text("  ")])));
    assert_eq!(replay(&items).unwrap(), source_then_call_expected());
    assert_eq!(
        main_of(&items).unwrap(),
        main_of(&source_then_call_history(None)).unwrap()
    );
}

#[test]
fn blank_assistant_item_does_not_end_the_source() {
    let items = source_then_call_history(Some(assistant(vec![text(" \n")])));
    assert_eq!(replay(&items).unwrap(), source_then_call_expected());
    assert_eq!(
        main_of(&items).unwrap(),
        main_of(&source_then_call_history(None)).unwrap()
    );
}

#[test]
fn group_without_own_calls_in_joined_message_is_stripped() {
    let a = assistant(vec![block(0, "SIG_FAKE_1"), tool_pos(1, "t1")]);
    let b = assistant(vec![text("answer")]);
    let items = vec![user(vec![text("q")]), a.clone(), b.clone()];
    assert_eq!(replay(&items), main_of(&items));
    assert_eq!(
        replay(&items).unwrap(),
        json!([
            msg("user", vec![tx("q")]),
            msg("assistant", vec![tx("answer")])
        ])
    );
    // Not the last message: the keep rule alone strips the group.
    let items = vec![user(vec![text("q")]), a, b, user(vec![text("next")])];
    assert_eq!(replay(&items), main_of(&items));
}

#[test]
fn strip_loop_over_two_failing_sources() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![block(0, "SIG_FAKE_1")]),
        user(vec![text("u1")]),
        assistant(vec![block(0, "SIG_FAKE_2"), tool_pos(1, "t1")]),
        call_item("t1"),
        res("t1"),
        assistant(vec![redacted(0, b"FAKE_REDACTED_1")]),
        user(vec![text("next")]),
    ];
    assert_eq!(
        replay(&items).unwrap(),
        json!([
            msg("user", vec![tx("q"), tx("u1")]),
            msg("assistant", vec![rs("SIG_FAKE_2"), tu("t1")]),
            msg("user", vec![tr("t1"), tx("next")]),
        ])
    );
}

#[test]
fn two_groups_in_one_wire_message_keep_their_own_order() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![
            text("a"),
            block(0, "SIG_FAKE_1"),
            text_pos(1, 1),
            tool_pos(2, "t1"),
        ]),
        call_item("t1"),
        assistant(vec![
            text("b"),
            block(0, "SIG_FAKE_2"),
            text_pos(1, 1),
            tool_pos(2, "t2"),
        ]),
        call_item("t2"),
        res("t1"),
        res("t2"),
        user(vec![text("next")]),
    ];
    assert_eq!(
        replay(&items).unwrap(),
        json!([
            msg("user", vec![tx("q")]),
            msg(
                "assistant",
                vec![
                    rs("SIG_FAKE_1"),
                    tx("a"),
                    tu("t1"),
                    rs("SIG_FAKE_2"),
                    tx("b"),
                    tu("t2")
                ]
            ),
            msg("user", vec![tr("t1"), tr("t2"), tx("next")]),
        ])
    );
}

fn ping_tool() -> ToolDef {
    ToolDef::new("ping", "Ping", json!({"type": "object"}))
}

fn request_of(items: Vec<Item>) -> ModelRequest {
    let mut req = ModelRequest::new();
    req.messages = items;
    req.tools = vec![ping_tool()];
    req
}

#[test]
fn tool_choice_none_after_tool_round_keeps_blocks_and_keys() {
    let cfg = thinking_cfg("global.anthropic.claude-sonnet-5-5");
    let mut req = request_of(response_order_history(block(0, "SIG_FAKE_1")));
    req.model_settings.tool_choice = Some(ToolChoice::None);
    let w = to_wire_json(&build_request(&cfg, &req, OutputPath::Native).unwrap());
    let content = &w["messages"][1]["content"];
    assert_eq!(
        content[0],
        json!({"reasoningContent": {"reasoningText": {"text": "", "signature": "SIG_FAKE_1"}}})
    );
    assert_eq!(content[1], json!({"text": "Hi"}));
    assert_eq!(content[2]["toolUse"]["toolUseId"], "t1");
    let fields = &w["additionalModelRequestFields"];
    assert_eq!(fields["tool_choice"], json!({"type": "none"}));
    assert!(fields.get("thinking").is_some());
}

#[test]
fn snap_replayed_reasoning_blocks() {
    let cfg = thinking_cfg("global.anthropic.claude-sonnet-5-5");
    let req = request_of(vec![
        user(vec![text("q")]),
        assistant(vec![
            text("Hi"),
            block(0, "SIG_FAKE_1"),
            text_pos(1, 2),
            block(2, "SIG_FAKE_2"),
            tool_pos(3, "t1"),
        ]),
        call_item("t1"),
        res("t1"),
        user(vec![text("next")]),
    ]);
    let p = build_request(&cfg, &req, OutputPath::Native).unwrap();
    assert_json_snapshot!(to_wire_json(&p));
}

#[test]
fn snap_replayed_redacted_blocks() {
    let cfg = thinking_cfg("global.anthropic.claude-sonnet-5-5");
    let req = request_of(vec![
        user(vec![text("q")]),
        assistant(vec![
            redacted(0, b"FAKE_REDACTED_1"),
            redacted(1, b"FAKE_REDACTED_2"),
            tool_pos(2, "t1"),
        ]),
        call_item("t1"),
        res("t1"),
        user(vec![text("next")]),
    ]);
    let p = build_request(&cfg, &req, OutputPath::Native).unwrap();
    assert_json_snapshot!(to_wire_json(&p));
}

// ── Text pieces (SMA-854) ────────────────────────────────────────────────────

#[test]
fn two_text_blocks_split_around_reasoning() {
    let items = [
        user(vec![text("q")]),
        assistant(vec![
            text("A{}B"),
            text_pos(0, 3),
            block(1, "SIG_FAKE_1"),
            text_pos(2, 1),
        ]),
        user(vec![text("next")]),
    ];
    let out = replay(&items).unwrap();
    assert_eq!(
        out[1],
        msg("assistant", vec![tx("A{}"), rs("SIG_FAKE_1"), tx("B")])
    );
}

#[test]
fn sum_mismatch_sends_one_joined_block() {
    let items = [
        user(vec![text("q")]),
        assistant(vec![
            text("A{}B"),
            text_pos(0, 2),
            block(1, "SIG_FAKE_1"),
            text_pos(2, 1),
        ]),
        user(vec![text("next")]),
    ];
    let out = replay(&items).unwrap();
    assert_eq!(out[1], msg("assistant", vec![tx("A{}B"), rs("SIG_FAKE_1")]));
}

#[test]
fn cut_inside_a_char_sends_one_joined_block() {
    let items = [
        user(vec![text("q")]),
        assistant(vec![
            text("\u{e4}"),
            text_pos(0, 1),
            block(1, "SIG_FAKE_1"),
            text_pos(2, 1),
        ]),
        user(vec![text("next")]),
    ];
    let out = replay(&items).unwrap();
    assert_eq!(
        out[1],
        msg("assistant", vec![tx("\u{e4}"), rs("SIG_FAKE_1")])
    );
}

#[test]
fn blank_piece_sends_one_joined_block() {
    // The blank piece (2) has no later text, and the block (1) lies
    // between it and "Hi" (0). The merge is refused.
    let items = [
        user(vec![text("q")]),
        assistant(vec![
            text("Hi\n\n"),
            text_pos(0, 2),
            block(1, "SIG_FAKE_1"),
            text_pos(2, 2),
        ]),
        user(vec![text("next")]),
    ];
    let out = replay(&items).unwrap();
    assert_eq!(
        out[1],
        msg("assistant", vec![tx("Hi\n\n"), rs("SIG_FAKE_1")])
    );
}

#[test]
fn empty_piece_is_skipped() {
    // The zero-byte position (0) is not a piece. The block (1) comes
    // before "Hi" (2).
    let items = [
        user(vec![text("q")]),
        assistant(vec![
            text("Hi"),
            text_pos(0, 0),
            block(1, "SIG_FAKE_1"),
            text_pos(2, 2),
        ]),
        user(vec![text("next")]),
    ];
    let out = replay(&items).unwrap();
    assert_eq!(out[1], msg("assistant", vec![rs("SIG_FAKE_1"), tx("Hi")]));
}

#[test]
fn blank_piece_merges_into_the_next_text_piece() {
    // Text "A" (0), block (1), "\n\n" (2), "B" (3), toolUse (4). One joined
    // block keyed at 0 would put "B" before the reasoning block.
    let items = [
        user(vec![text("q")]),
        assistant(vec![
            text("A\n\nB"),
            text_pos(0, 1),
            block(1, "SIG_FAKE_1"),
            text_pos(2, 2),
            text_pos(3, 1),
            tool_pos(4, "t1"),
        ]),
        call_item("t1"),
        res("t1"),
        user(vec![text("next")]),
    ];
    let out = replay(&items).unwrap();
    assert_eq!(
        out[1],
        msg(
            "assistant",
            vec![tx("A"), rs("SIG_FAKE_1"), tx("\n\nB"), tu("t1")]
        )
    );
}

#[test]
fn blank_piece_between_block_and_tool_use_sends_one_joined_block() {
    // Text "A" (0), block (1), " " (2), toolUse (3): the blank piece has no
    // later text, and the block lies between it and "A".
    let items = [
        user(vec![text("q")]),
        assistant(vec![
            text("A "),
            text_pos(0, 1),
            block(1, "SIG_FAKE_1"),
            text_pos(2, 1),
            tool_pos(3, "t1"),
        ]),
        call_item("t1"),
        res("t1"),
        user(vec![text("next")]),
    ];
    let out = replay(&items).unwrap();
    assert_eq!(
        out[1],
        msg("assistant", vec![tx("A "), rs("SIG_FAKE_1"), tu("t1")])
    );
}

#[test]
fn whitespace_text_between_reasoning_and_tool_use_is_not_sent() {
    let items = [
        user(vec![text("q")]),
        assistant(vec![
            text("\n\n"),
            block(0, "SIG_FAKE_1"),
            text_pos(1, 2),
            tool_pos(2, "t1"),
        ]),
        call_item("t1"),
        res("t1"),
        user(vec![text("next")]),
    ];
    let out = replay(&items).unwrap();
    assert_eq!(out[1], msg("assistant", vec![rs("SIG_FAKE_1"), tu("t1")]));
}

#[test]
fn split_needs_one_text_part() {
    let items = [
        user(vec![text("q")]),
        assistant(vec![
            text("A"),
            text("B"),
            text_pos(0, 1),
            block(1, "SIG_FAKE_1"),
            text_pos(2, 1),
        ]),
        user(vec![text("next")]),
    ];
    let out = replay(&items).unwrap();
    assert_eq!(
        out[1],
        msg("assistant", vec![tx("A"), tx("B"), rs("SIG_FAKE_1")])
    );
}

#[test]
fn no_block_no_split() {
    let items = [
        user(vec![text("q")]),
        assistant(vec![text("A{}B"), text_pos(0, 3), text_pos(2, 1)]),
        user(vec![text("next")]),
    ];
    assert_eq!(replay(&items), main_of(&items));
}

// ── Round trip: stream, accumulator, request (SMA-846) ───────────────────────

mod round_trip {
    use aws_sdk_bedrockruntime::types::{
        ContentBlockDelta, ContentBlockDeltaEvent, ContentBlockStart, ContentBlockStartEvent,
        ContentBlockStopEvent, ConverseStreamMetadataEvent, ConverseStreamOutput, MessageStopEvent,
        ReasoningContentBlockDelta, StopReason, TokenUsage, ToolUseBlockDelta, ToolUseBlockStart,
    };
    use paigasus_helikon_core::{
        AgentEvent, ContentPart, Item, ModelEvent, ModelRequest, ModelTurnAccumulator,
        SessionRecorder, ToolDef,
    };
    use serde_json::{json, Value};

    use super::{main_of, replay, strip_bedrock_parts, text, thinking_cfg, user, OutputPath};
    use crate::stream::StreamTranslator;
    use crate::translate::{build_request, to_wire_json};

    const MODEL: &str = "us.anthropic.claude-sonnet-5-5";

    // SDK event builders (as in the `stream.rs` tests).

    fn text_delta(idx: i32, t: &str) -> ConverseStreamOutput {
        ConverseStreamOutput::ContentBlockDelta(
            ContentBlockDeltaEvent::builder()
                .delta(ContentBlockDelta::Text(t.to_owned()))
                .content_block_index(idx)
                .build()
                .unwrap(),
        )
    }

    fn tool_use_start(idx: i32, id: &str, name: &str) -> ConverseStreamOutput {
        let start = ToolUseBlockStart::builder()
            .tool_use_id(id)
            .name(name)
            .build()
            .unwrap();
        ConverseStreamOutput::ContentBlockStart(
            ContentBlockStartEvent::builder()
                .start(ContentBlockStart::ToolUse(start))
                .content_block_index(idx)
                .build()
                .unwrap(),
        )
    }

    fn tool_delta(idx: i32, partial: &str) -> ConverseStreamOutput {
        ConverseStreamOutput::ContentBlockDelta(
            ContentBlockDeltaEvent::builder()
                .delta(ContentBlockDelta::ToolUse(
                    ToolUseBlockDelta::builder().input(partial).build().unwrap(),
                ))
                .content_block_index(idx)
                .build()
                .unwrap(),
        )
    }

    fn reasoning_delta(idx: i32, t: &str) -> ConverseStreamOutput {
        reasoning(idx, ReasoningContentBlockDelta::Text(t.to_owned()))
    }

    fn reasoning_signature(idx: i32, sig: &str) -> ConverseStreamOutput {
        reasoning(idx, ReasoningContentBlockDelta::Signature(sig.to_owned()))
    }

    fn reasoning_redacted(idx: i32, bytes: &[u8]) -> ConverseStreamOutput {
        reasoning(
            idx,
            ReasoningContentBlockDelta::RedactedContent(aws_smithy_types::Blob::new(
                bytes.to_vec(),
            )),
        )
    }

    fn reasoning(idx: i32, delta: ReasoningContentBlockDelta) -> ConverseStreamOutput {
        ConverseStreamOutput::ContentBlockDelta(
            ContentBlockDeltaEvent::builder()
                .delta(ContentBlockDelta::ReasoningContent(delta))
                .content_block_index(idx)
                .build()
                .unwrap(),
        )
    }

    fn content_block_stop(idx: i32) -> ConverseStreamOutput {
        ConverseStreamOutput::ContentBlockStop(
            ContentBlockStopEvent::builder()
                .content_block_index(idx)
                .build()
                .unwrap(),
        )
    }

    fn message_stop(reason: StopReason) -> ConverseStreamOutput {
        ConverseStreamOutput::MessageStop(
            MessageStopEvent::builder()
                .stop_reason(reason)
                .build()
                .unwrap(),
        )
    }

    fn metadata() -> ConverseStreamOutput {
        let usage = TokenUsage::builder()
            .input_tokens(5)
            .output_tokens(3)
            .total_tokens(8)
            .build()
            .unwrap();
        ConverseStreamOutput::Metadata(ConverseStreamMetadataEvent::builder().usage(usage).build())
    }

    // Pipeline helpers.

    fn events_of(sdk: Vec<ConverseStreamOutput>) -> Vec<ModelEvent> {
        let mut t = StreamTranslator::new(false).keep_reasoning(true);
        let mut out = Vec::new();
        for ev in sdk {
            for e in t.consume(ev) {
                out.push(e.unwrap());
            }
        }
        for e in t.finish() {
            out.push(e.unwrap());
        }
        out
    }

    fn items_of(events: &[ModelEvent]) -> Vec<Item> {
        let mut acc = ModelTurnAccumulator::new("root");
        for e in events {
            acc.observe(e);
        }
        acc.finish().unwrap().items
    }

    fn user_q() -> Item {
        user(vec![text("q")])
    }

    /// `[user q] + items + one result per call + user "next"`.
    fn turn2_items(items: &[Item]) -> Vec<Item> {
        let mut all = vec![user_q()];
        all.extend(items.iter().cloned());
        for i in items {
            if let Item::ToolCall { call_id, .. } = i {
                all.push(Item::ToolResult {
                    call_id: call_id.clone(),
                    content: vec![text("ok")],
                });
            }
        }
        all.push(user(vec![text("next")]));
        all
    }

    fn request_for(items: Vec<Item>) -> ModelRequest {
        let mut req = ModelRequest::new();
        req.messages = items;
        req.tools = vec![ToolDef::new("lookup", "Lookup", json!({"type": "object"}))];
        req
    }

    fn turn2_wire(items: &[Item]) -> Value {
        let cfg = thinking_cfg(MODEL);
        let req = request_for(turn2_items(items));
        to_wire_json(&build_request(&cfg, &req, OutputPath::Native).unwrap())
    }

    /// The content of the first assistant message of the wire body.
    fn assistant_content(wire: &Value) -> Value {
        let msgs = wire["messages"].as_array().unwrap();
        let m = msgs.iter().find(|m| m["role"] == "assistant").unwrap();
        m["content"].clone()
    }

    fn rsn(t: &str, sig: &str) -> Value {
        json!({"reasoningContent": {"reasoningText": {"text": t, "signature": sig}}})
    }

    fn red(b64: &str) -> Value {
        json!({"reasoningContent": {"redactedContent": b64}})
    }

    fn tx(s: &str) -> Value {
        json!({"text": s})
    }

    fn tool_use(id: &str) -> Value {
        json!({"toolUse": {"toolUseId": id, "name": "lookup"}})
    }

    // Stream shapes.

    fn sonnet_shape() -> Vec<ConverseStreamOutput> {
        vec![
            reasoning_delta(0, ""),
            reasoning_signature(0, "SIG_FAKE_1"),
            content_block_stop(0),
            text_delta(1, "Hi"),
            content_block_stop(1),
            tool_use_start(2, "t1", "lookup"),
            tool_delta(2, "{}"),
            content_block_stop(2),
            message_stop(StopReason::ToolUse),
            metadata(),
        ]
    }

    fn interleaved_shape() -> Vec<ConverseStreamOutput> {
        vec![
            reasoning_delta(0, "a"),
            reasoning_signature(0, "SIG_FAKE_1"),
            content_block_stop(0),
            tool_use_start(1, "t1", "lookup"),
            tool_delta(1, "{}"),
            content_block_stop(1),
            reasoning_delta(2, "b"),
            reasoning_signature(2, "SIG_FAKE_2"),
            content_block_stop(2),
            tool_use_start(3, "t2", "lookup"),
            tool_delta(3, "{}"),
            content_block_stop(3),
            message_stop(StopReason::ToolUse),
            metadata(),
        ]
    }

    fn two_text_shape() -> Vec<ConverseStreamOutput> {
        vec![
            text_delta(0, "A{}"),
            content_block_stop(0),
            reasoning_delta(1, "r"),
            reasoning_signature(1, "SIG_FAKE_1"),
            content_block_stop(1),
            text_delta(2, "B"),
            content_block_stop(2),
            tool_use_start(3, "t1", "lookup"),
            tool_delta(3, "{}"),
            content_block_stop(3),
            message_stop(StopReason::ToolUse),
            metadata(),
        ]
    }

    #[test]
    fn sonnet_shape_round_trip() {
        let items = items_of(&events_of(sonnet_shape()));
        assert_eq!(
            assistant_content(&turn2_wire(&items)),
            json!([rsn("", "SIG_FAKE_1"), tx("Hi"), tool_use("t1")])
        );
    }

    #[test]
    fn haiku_shape_round_trip() {
        let mut sdk: Vec<_> = (0..25).map(|_| reasoning_delta(0, "ab")).collect();
        sdk.extend([
            reasoning_signature(0, "SIG_FAKE_1"),
            content_block_stop(0),
            text_delta(1, "Hi"),
            content_block_stop(1),
            tool_use_start(2, "t1", "lookup"),
            tool_delta(2, "{}"),
            content_block_stop(2),
            message_stop(StopReason::ToolUse),
            metadata(),
        ]);
        let items = items_of(&events_of(sdk));
        assert_eq!(
            assistant_content(&turn2_wire(&items)),
            json!([
                rsn(&"ab".repeat(25), "SIG_FAKE_1"),
                tx("Hi"),
                tool_use("t1")
            ])
        );
    }

    #[test]
    fn redacted_round_trip() {
        let mut sdk = Vec::new();
        for i in 0..3 {
            sdk.push(reasoning_redacted(i, b"FAKE_REDACTED_1"));
            sdk.push(content_block_stop(i));
        }
        sdk.extend([
            tool_use_start(3, "t1", "lookup"),
            tool_delta(3, "{}"),
            content_block_stop(3),
            message_stop(StopReason::ToolUse),
            metadata(),
        ]);
        let items = items_of(&events_of(sdk));
        let r = "RkFLRV9SRURBQ1RFRF8x";
        assert_eq!(
            assistant_content(&turn2_wire(&items)),
            json!([red(r), red(r), red(r), tool_use("t1")])
        );
    }

    #[test]
    fn interleaved_round_trip() {
        let items = items_of(&events_of(interleaved_shape()));
        assert_eq!(
            assistant_content(&turn2_wire(&items)),
            json!([
                rsn("a", "SIG_FAKE_1"),
                tool_use("t1"),
                rsn("b", "SIG_FAKE_2"),
                tool_use("t2")
            ])
        );
    }

    #[test]
    fn two_text_blocks_round_trip() {
        let items = items_of(&events_of(two_text_shape()));
        assert_eq!(
            assistant_content(&turn2_wire(&items)),
            json!([tx("A{}"), rsn("r", "SIG_FAKE_1"), tx("B"), tool_use("t1")])
        );
    }

    #[test]
    fn length_finish_after_reasoning_builds_as_main() {
        let sdk = vec![
            reasoning_delta(0, ""),
            reasoning_signature(0, "SIG_FAKE_1"),
            content_block_stop(0),
            message_stop(StopReason::MaxTokens),
            metadata(),
        ];
        let items = items_of(&events_of(sdk));
        assert_eq!(items.len(), 1);
        match &items[0] {
            Item::AssistantMessage { content, .. } => assert!(content
                .iter()
                .all(|p| matches!(p, ContentPart::ProviderData { .. }))),
            _ => panic!("expected one assistant message"),
        }
        let turn2 = vec![user_q(), items[0].clone(), user(vec![text("go on")])];
        let cfg = thinking_cfg(MODEL);
        let w = to_wire_json(
            &build_request(&cfg, &request_for(turn2.clone()), OutputPath::Native).unwrap(),
        );
        // The request builder and the `main` translator give the same turns.
        assert_eq!(
            w["messages"],
            json!([{"role": "user", "content": [tx("q"), tx("go on")]}])
        );
        assert_eq!(
            main_of(&turn2),
            Ok(json!([super::msg(
                "user",
                vec![super::tx("q"), super::tx("go on")]
            )]))
        );
        assert_eq!(replay(&turn2), main_of(&turn2));
    }

    #[test]
    fn disabled_handle_round_trip_equals_main() {
        let items = turn2_items(&items_of(&events_of(sonnet_shape())));
        let cfg = crate::builder::offline_config(MODEL);
        let wire = |items: Vec<Item>| {
            to_wire_json(&build_request(&cfg, &request_for(items), OutputPath::Native).unwrap())
        };
        let kept = wire(items.clone());
        assert_eq!(kept, wire(strip_bedrock_parts(&items)));
        assert!(!assistant_content(&kept)
            .to_string()
            .contains("reasoningContent"));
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
        for item in turn2_items(items) {
            if let Item::ToolResult { .. } = item {
                recorder.observe(&AgentEvent::ToolOutputItem { item });
            }
        }
        paigasus_helikon_core::project(&recorder.drain()).messages
    }

    #[test]
    fn session_projection_round_trip() {
        let wire_of = |items: Vec<Item>| {
            let cfg = thinking_cfg(MODEL);
            to_wire_json(&build_request(&cfg, &request_for(items), OutputPath::Native).unwrap())
        };
        for sdk in [sonnet_shape(), interleaved_shape(), two_text_shape()] {
            let items = items_of(&events_of(sdk));
            let direct_items = turn2_items(&items);
            // The projection holds the user input, the items and the results.
            // Only the new user input goes after it.
            let mut projected = session_messages(&items);
            projected.push(user(vec![text("next")]));
            let calls = direct_items
                .iter()
                .filter(|i| matches!(i, Item::ToolCall { .. }))
                .count();
            let results = |items: &[Item]| {
                items
                    .iter()
                    .filter(|i| matches!(i, Item::ToolResult { .. }))
                    .count()
            };
            assert_eq!(results(&projected), calls);
            let direct = wire_of(direct_items);
            let through = wire_of(projected);
            assert_eq!(through["messages"], direct["messages"]);
            assert!(assistant_content(&through)
                .to_string()
                .contains("reasoningContent"));
        }
    }
}

#[test]
fn joined_text_keeps_its_reasoning_block() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![tool_use_part("t1"), tool_use_part("t2")]),
        res("t1"),
        assistant(vec![block(0, "SIG_FAKE_1"), text("b"), text_pos(1, 1)]),
        res("t2"),
    ];
    assert_eq!(
        replay(&items).unwrap(),
        json!([
            msg("user", vec![tx("q")]),
            msg(
                "assistant",
                vec![tu("t1"), tu("t2"), rs("SIG_FAKE_1"), tx("b")]
            ),
            msg("user", vec![tr("t1"), tr("t2")]),
        ])
    );
}

#[test]
fn joined_text_whose_call_lands_after_the_round_drops_reasoning() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![tool_use_part("t1"), tool_use_part("t2")]),
        res("t1"),
        assistant(vec![
            block(0, "SIG_FAKE_1"),
            text("b"),
            text_pos(1, 1),
            tool_pos(2, "t3"),
        ]),
        res("t2"),
        call_item("t3"),
        res("t3"),
    ];
    let out = replay(&items).unwrap();
    assert_eq!(out, main_of(&items).unwrap());
    assert_eq!(
        out,
        json!([
            msg("user", vec![tx("q")]),
            msg("assistant", vec![tu("t1"), tu("t2"), tx("b")]),
            msg("user", vec![tr("t1"), tr("t2")]),
            msg("assistant", vec![tu("t3")]),
            msg("user", vec![tr("t3")]),
        ])
    );
}
