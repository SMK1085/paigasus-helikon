//! `cache_control` marker placement: the instance [`CacheStrategy`], or the
//! per-request [`CacheHint`] that replaces it for one request.
//!
//! Anthropic accepts up to 4 cache breakpoints per request. Our placements
//! top out at 3 (system or tools, the end of the stored history, and the
//! last turn).

use paigasus_helikon_core::{CacheHint, CacheTtl};
use serde_json::{json, Value};

use super::request::{is_thinking_block, BlockRef};
use crate::settings::CacheStrategy;

/// The most `cache_control` markers that Anthropic accepts in one request.
const MAX_MARKERS: usize = 4;

/// The `cache_control` value for `ttl`. A request uses one TTL for every
/// marker, so the rule "a longer TTL comes first" always holds.
fn marker(ttl: CacheTtl) -> Value {
    match ttl {
        CacheTtl::OneHour => json!({"type": "ephemeral", "ttl": "1h"}),
        // `FiveMinutes`, and any later variant, use the default TTL.
        _ => json!({"type": "ephemeral"}),
    }
}

fn set_marker(block: &mut Value, marker: &Value) {
    if let Some(obj) = block.as_object_mut() {
        obj.insert("cache_control".to_owned(), marker.clone());
    }
}

/// `false` for a `thinking` or `redacted_thinking` block: a thinking block
/// must not carry a cache breakpoint.
pub(crate) fn can_carry_breakpoint(block: &Value) -> bool {
    !is_thinking_block(block)
}

/// The last block of `blocks` that can carry a breakpoint (see
/// [`can_carry_breakpoint`]), or `None` when there is no such block.
pub(crate) fn last_breakpoint_block(blocks: &mut [Value]) -> Option<&mut Value> {
    blocks.iter_mut().rev().find(|b| can_carry_breakpoint(b))
}

/// Put the system prompt in block-array form and mark its last block.
/// Anthropic accepts a string or an array; a marker needs the array form.
fn mark_system(system: Value, marker: &Value) -> Value {
    let mut blocks = match system {
        Value::String(text) => vec![json!({"type": "text", "text": text})],
        Value::Array(arr) => arr,
        other => return other,
    };
    if let Some(last) = blocks.last_mut() {
        set_marker(last, marker);
    }
    Value::Array(blocks)
}

/// Mark the last tool. Returns `false` when there is no tool.
fn mark_last_tool(tools: &mut Value, marker: &Value) -> bool {
    match tools.as_array_mut().and_then(|arr| arr.last_mut()) {
        Some(last) => {
            set_marker(last, marker);
            true
        }
        None => false,
    }
}

/// Mark the last block of the last message that can carry a breakpoint.
fn mark_last_message(messages: &mut Value, marker: &Value) {
    let blocks = messages
        .as_array_mut()
        .and_then(|arr| arr.last_mut())
        .and_then(|m| m["content"].as_array_mut());
    if let Some(target) = blocks.and_then(|b| last_breakpoint_block(b)) {
        set_marker(target, marker);
    }
}

/// Apply the cache strategy to the request body in-place.
///
/// `system` is normalized into block-array form when a system marker is
/// requested (Anthropic accepts a string OR an array; markers need the
/// array form). Returns the (possibly converted) system value.
pub(crate) fn apply_cache_strategy(
    strategy: CacheStrategy,
    system: Option<Value>,
    tools: &mut Value,
    messages: &mut Value,
) -> Option<Value> {
    let mark = marker(CacheTtl::FiveMinutes);
    let system = match strategy {
        CacheStrategy::System | CacheStrategy::SystemAndTools => {
            system.map(|s| mark_system(s, &mark))
        }
        _ => system,
    };

    if matches!(
        strategy,
        CacheStrategy::Tools | CacheStrategy::SystemAndTools
    ) {
        mark_last_tool(tools, &mark);
    }

    if matches!(strategy, CacheStrategy::LastTurn) {
        mark_last_message(messages, &mark);
    }

    system
}

/// Apply the per-request cache hint to the request body in-place. The
/// instance [`CacheStrategy`] is not applied for this request.
///
/// - `system`: mark the last system block. With no system text, mark the
///   last tool (the tools come first in the cache prefix). With neither,
///   set nothing.
/// - `after_message = Some(i)`: mark the block `prefix_ends[i]`, the end of
///   the wire form of `ModelRequest.messages[0..=i]`. An index out of range,
///   or an entry with no block, sets no marker.
/// - `last_message`: mark the last block of the last message.
///
/// Two rules that hit the same block give one marker. Every marker has the
/// TTL of the hint. Returns the (possibly converted) system value.
pub(crate) fn apply_cache_hint(
    hint: &CacheHint,
    system: Option<Value>,
    tools: &mut Value,
    messages: &mut Value,
    prefix_ends: &[Option<BlockRef>],
) -> Option<Value> {
    let mark = marker(hint.ttl);
    let breakpoints = &hint.breakpoints;
    let system = match system {
        Some(s) if breakpoints.system => Some(mark_system(s, &mark)),
        None if breakpoints.system => {
            mark_last_tool(tools, &mark);
            None
        }
        other => other,
    };

    if let Some(i) = breakpoints.after_message {
        match prefix_ends.get(i).copied().flatten() {
            Some(BlockRef { message, block }) => {
                let target = messages
                    .get_mut(message)
                    .and_then(|m| m.get_mut("content"))
                    .and_then(|c| c.get_mut(block));
                debug_assert!(
                    target.as_deref().is_some_and(can_carry_breakpoint),
                    "prefix_ends points at a block that can carry a breakpoint"
                );
                if let Some(target) = target {
                    set_marker(target, &mark);
                }
            }
            None => tracing::debug!(
                target: "paigasus::anthropic::translate",
                after_message = i,
                items = prefix_ends.len(),
                "cache hint after_message has no wire block; no breakpoint set",
            ),
        }
    }

    if breakpoints.last_message {
        mark_last_message(messages, &mark);
    }

    debug_assert!(
        count_markers(system.as_ref(), tools, messages) <= MAX_MARKERS,
        "at most {MAX_MARKERS} cache_control markers per request"
    );
    system
}

/// The number of `cache_control` keys on the system blocks, the tools, and
/// the message blocks. A key inside a tool schema or a tool input is not a
/// marker and does not count.
fn count_markers(system: Option<&Value>, tools: &Value, messages: &Value) -> usize {
    let marked = |blocks: Option<&Vec<Value>>| {
        blocks.map_or(0, |b| {
            b.iter()
                .filter(|v| v.get("cache_control").is_some())
                .count()
        })
    };
    let message_markers: usize = messages.as_array().map_or(0, |arr| {
        arr.iter().map(|m| marked(m["content"].as_array())).sum()
    });
    marked(system.and_then(Value::as_array)) + marked(tools.as_array()) + message_markers
}

#[cfg(test)]
mod tests {
    use super::*;
    use paigasus_helikon_core::{CacheBreakpoints, CacheHint, CacheTtl};

    fn mark() -> Value {
        json!({"type": "ephemeral"})
    }

    #[test]
    fn none_strategy_leaves_body_untouched() {
        let mut tools = json!([{"name": "t1"}]);
        let mut messages = json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]}]);
        let system = apply_cache_strategy(
            CacheStrategy::None,
            Some(Value::String("S".to_owned())),
            &mut tools,
            &mut messages,
        );
        assert_eq!(system, Some(Value::String("S".to_owned())));
        assert!(tools[0].get("cache_control").is_none());
        assert!(messages[0]["content"][0].get("cache_control").is_none());
    }

    #[test]
    fn system_strategy_converts_string_to_array_and_marks_last_block() {
        let mut tools = json!([]);
        let mut messages = json!([]);
        let system = apply_cache_strategy(
            CacheStrategy::System,
            Some(Value::String("S".to_owned())),
            &mut tools,
            &mut messages,
        );
        let arr = system.unwrap();
        assert_eq!(arr[0]["type"], "text");
        assert_eq!(arr[0]["text"], "S");
        assert_eq!(arr[0]["cache_control"], mark());
    }

    #[test]
    fn tools_strategy_marks_last_tool() {
        let mut tools = json!([{"name": "a"}, {"name": "b"}]);
        let mut messages = json!([]);
        apply_cache_strategy(CacheStrategy::Tools, None, &mut tools, &mut messages);
        assert!(tools[0].get("cache_control").is_none());
        assert_eq!(tools[1]["cache_control"], mark());
    }

    #[test]
    fn system_and_tools_marks_both() {
        let mut tools = json!([{"name": "a"}]);
        let mut messages = json!([]);
        let system = apply_cache_strategy(
            CacheStrategy::SystemAndTools,
            Some(Value::String("S".to_owned())),
            &mut tools,
            &mut messages,
        );
        assert_eq!(system.unwrap()[0]["cache_control"], mark());
        assert_eq!(tools[0]["cache_control"], mark());
    }

    #[test]
    fn empty_system_and_tools_inserts_nothing() {
        let mut tools = json!([]);
        let mut messages = json!([]);
        let system = apply_cache_strategy(
            CacheStrategy::SystemAndTools,
            None,
            &mut tools,
            &mut messages,
        );
        assert!(system.is_none());
        assert_eq!(tools, json!([]));
    }

    #[test]
    fn last_turn_marks_final_block_of_final_message() {
        let mut tools = json!([]);
        let mut messages = json!([
            {"role": "user", "content": [{"type": "text", "text": "first"}]},
            {"role": "user", "content": [{"type": "text", "text": "second"}]},
        ]);
        apply_cache_strategy(CacheStrategy::LastTurn, None, &mut tools, &mut messages);
        assert!(messages[0]["content"][0].get("cache_control").is_none());
        assert_eq!(messages[1]["content"][0]["cache_control"], mark());
    }

    #[test]
    fn last_turn_skips_trailing_thinking_block() {
        let mut tools = json!([]);
        let mut messages = json!([{"role": "assistant", "content": [
            {"type": "text", "text": "a"},
            {"type": "thinking", "thinking": "t", "signature": "SIG_FAKE_1"},
        ]}]);
        apply_cache_strategy(CacheStrategy::LastTurn, None, &mut tools, &mut messages);
        assert_eq!(messages[0]["content"][0]["cache_control"], mark());
        assert!(messages[0]["content"][1].get("cache_control").is_none());
    }

    #[test]
    fn last_turn_skips_trailing_redacted_block() {
        let mut tools = json!([]);
        let mut messages = json!([{"role": "assistant", "content": [
            {"type": "tool_use", "id": "t1", "name": "n", "input": {}},
            {"type": "redacted_thinking", "data": "REDACTED_FAKE_1"},
        ]}]);
        apply_cache_strategy(CacheStrategy::LastTurn, None, &mut tools, &mut messages);
        assert_eq!(messages[0]["content"][0]["cache_control"], mark());
        assert!(messages[0]["content"][1].get("cache_control").is_none());
    }

    fn hint(breakpoints: CacheBreakpoints, ttl: CacheTtl) -> CacheHint {
        CacheHint::new(breakpoints, ttl)
    }

    fn one_hour() -> Value {
        json!({"type": "ephemeral", "ttl": "1h"})
    }

    /// The `cache_control` count of the three request parts.
    fn count(system: &Option<Value>, tools: &Value, messages: &Value) -> usize {
        let all = json!([system, tools, messages]).to_string();
        all.matches("\"cache_control\"").count()
    }

    #[test]
    fn hint_one_hour_writes_ttl_on_every_marker() {
        let mut tools = json!([{"name": "a"}, {"name": "b"}]);
        let mut messages = json!([
            {"role": "user", "content": [{"type": "text", "text": "q"}]},
            {"role": "assistant", "content": [{"type": "text", "text": "a"}]},
            {"role": "user", "content": [{"type": "text", "text": "new"}]},
        ]);
        let prefix_ends = [
            Some(BlockRef {
                message: 0,
                block: 0,
            }),
            Some(BlockRef {
                message: 1,
                block: 0,
            }),
            Some(BlockRef {
                message: 2,
                block: 0,
            }),
        ];
        let all = CacheBreakpoints::none()
            .with_system()
            .with_last_message()
            .with_after_message(1);
        let system = apply_cache_hint(
            &hint(all, CacheTtl::OneHour),
            Some(Value::String("S".to_owned())),
            &mut tools,
            &mut messages,
            &prefix_ends,
        );
        assert_eq!(count(&system, &tools, &messages), 3);
        assert_eq!(system.as_ref().unwrap()[0]["cache_control"], one_hour());
        assert_eq!(messages[1]["content"][0]["cache_control"], one_hour());
        assert_eq!(messages[2]["content"][0]["cache_control"], one_hour());
        assert!(tools[1].get("cache_control").is_none());
    }

    #[test]
    fn system_breakpoint_without_system_marks_last_tool() {
        let mut tools = json!([{"name": "a"}, {"name": "b"}]);
        let mut messages = json!([{"role": "user", "content": [{"type": "text", "text": "q"}]}]);
        let system = apply_cache_hint(
            &hint(
                CacheBreakpoints::none().with_system(),
                CacheTtl::FiveMinutes,
            ),
            None,
            &mut tools,
            &mut messages,
            &[Some(BlockRef {
                message: 0,
                block: 0,
            })],
        );
        assert!(system.is_none());
        assert!(tools[0].get("cache_control").is_none());
        assert_eq!(tools[1]["cache_control"], mark());
        assert_eq!(count(&system, &tools, &messages), 1);
    }

    #[test]
    fn system_breakpoint_without_system_or_tools_sets_nothing() {
        let mut tools = json!([]);
        let mut messages = json!([{"role": "user", "content": [{"type": "text", "text": "q"}]}]);
        let system = apply_cache_hint(
            &hint(
                CacheBreakpoints::none().with_system(),
                CacheTtl::FiveMinutes,
            ),
            None,
            &mut tools,
            &mut messages,
            &[None],
        );
        assert!(system.is_none());
        assert_eq!(count(&system, &tools, &messages), 0);
    }

    #[test]
    fn after_message_out_of_range_sets_no_breakpoint() {
        let mut tools = json!([]);
        let mut messages = json!([
            {"role": "user", "content": [{"type": "text", "text": "q"}]},
            {"role": "assistant", "content": [{"type": "text", "text": "a"}]},
        ]);
        let prefix_ends = [
            Some(BlockRef {
                message: 0,
                block: 0,
            }),
            Some(BlockRef {
                message: 1,
                block: 0,
            }),
        ];
        let system = apply_cache_hint(
            &hint(
                CacheBreakpoints::none().with_after_message(5),
                CacheTtl::FiveMinutes,
            ),
            None,
            &mut tools,
            &mut messages,
            &prefix_ends,
        );
        assert_eq!(count(&system, &tools, &messages), 0);
    }

    #[test]
    fn after_message_with_no_block_sets_no_breakpoint() {
        let mut tools = json!([]);
        let mut messages = json!([{"role": "user", "content": [{"type": "text", "text": "q"}]}]);
        let system = apply_cache_hint(
            &hint(
                CacheBreakpoints::none().with_after_message(0),
                CacheTtl::FiveMinutes,
            ),
            None,
            &mut tools,
            &mut messages,
            &[None, None],
        );
        assert_eq!(count(&system, &tools, &messages), 0);
    }

    #[test]
    fn last_breakpoint_block_skips_thinking_blocks() {
        let mut blocks = vec![
            json!({"type": "text", "text": "a"}),
            json!({"type": "thinking", "thinking": "t", "signature": "SIG_FAKE_1"}),
            json!({"type": "redacted_thinking", "data": "REDACTED_FAKE_1"}),
        ];
        let found = last_breakpoint_block(&mut blocks).unwrap();
        assert_eq!(found["text"], "a");
        assert!(can_carry_breakpoint(&json!({"type": "tool_result"})));
        assert!(!can_carry_breakpoint(&json!({"type": "thinking"})));
        assert!(!can_carry_breakpoint(&json!({"type": "redacted_thinking"})));
    }

    #[test]
    fn last_turn_with_only_thinking_blocks_sets_no_breakpoint() {
        let mut tools = json!([]);
        let mut messages = json!([{"role": "assistant", "content": [
            {"type": "thinking", "thinking": "t", "signature": "SIG_FAKE_1"},
            {"type": "redacted_thinking", "data": "REDACTED_FAKE_1"},
        ]}]);
        apply_cache_strategy(CacheStrategy::LastTurn, None, &mut tools, &mut messages);
        assert!(messages[0]["content"][0].get("cache_control").is_none());
        assert!(messages[0]["content"][1].get("cache_control").is_none());
    }
}
