//! `Vec<Item>` → Bedrock Converse `Message` / `SystemContentBlock` translation.
//!
//! Rules per SMA-329 spec §6 "Wire translation":
//! - `Item::System` → `SystemContentBlock::Text`; system blocks are never mixed
//!   into the `messages` slice.
//! - Blank text (empty or whitespace-only) is never sent: Converse rejects it.
//!   A dropped block leaves no placeholder. An `Item::System` with only blank
//!   text adds no system block.
//! - Adjacent same-role turns are joined into one turn.
//! - `Item::ToolCall` / `ContentPart::ToolUse` → `ContentBlock::ToolUse` on
//!   the assistant turn.
//! - `Item::ToolResult` queued pending → flushed as `ContentBlock::ToolResult`
//!   blocks prepended to the next user turn.
//! - No message with content after blank text is dropped → error.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use aws_sdk_bedrockruntime::types::{
    ContentBlock, ConversationRole, Message, SystemContentBlock, ToolResultBlock,
    ToolResultContentBlock, ToolUseBlock,
};
use paigasus_helikon_core::{ContentPart, Item, ModelError};
#[cfg(test)]
use serde_json::{json, Value};

use crate::document::value_to_document;
use crate::provider_data::{from_part, BedrockData};

/// Output of [`items_to_messages`].
#[derive(Debug)]
pub(crate) struct TranslatedMessages {
    /// System prompt blocks (`SystemContentBlock::Text`) extracted from
    /// `Item::System` entries.
    pub(crate) system: Vec<SystemContentBlock>,
    /// Conversation turns. Adjacent same-role turns are joined.
    pub(crate) messages: Vec<Message>,
}

/// Translate the conversation into Bedrock Converse `Message`s.
///
/// Returns an error when no message with content remains. Empty or
/// whitespace-only text and unsupported parts are not sent. Also returns an
/// error when the last user message had only empty or whitespace-only text and
/// the request would then end with an assistant message.
pub(crate) fn items_to_messages(items: &[Item]) -> Result<TranslatedMessages, ModelError> {
    finish_pass(translate_pass(items, false, &HashSet::new()))
}

/// Translate the conversation and send the reasoning blocks of this crate
/// back, in the order of the response that gave them.
///
/// The keep rule: the reasoning blocks of a source message stay only when
/// the same wire message holds a text or `toolUse` block of that source (a
/// `toolUse` that took a position, when the source has `toolUse` positions),
/// and that wire message is not the last message of the request.
///
/// The strip loop: when a source fails the keep rule, its parts of this
/// crate are ignored and the items are translated again. The set of ignored
/// sources only grows, so the loop ends. A source that is ignored builds as
/// [`items_to_messages`] builds it. With no valid reasoning block, the result
/// equals [`items_to_messages`].
///
/// # Errors
/// The errors of [`items_to_messages`].
pub(crate) fn items_to_messages_with_replay(
    items: &[Item],
) -> Result<TranslatedMessages, ModelError> {
    let mut stripped: HashSet<usize> = HashSet::new();
    let assistants = items
        .iter()
        .filter(|i| matches!(i, Item::AssistantMessage { .. }))
        .count();
    for _ in 0..=assistants {
        let pass = translate_pass(items, true, &stripped);
        let failed = failing_groups(&pass);
        if failed.is_empty() {
            return finish_pass(pass);
        }
        tracing::debug!(
            target: "paigasus::bedrock::translate",
            count = failed.len(),
            items = ?failed,
            "not sending the reasoning blocks of source messages that fail the keep rule",
        );
        stripped.extend(failed);
    }
    // Not reachable: each pass strips at least one more source.
    finish_pass(translate_pass(items, false, &HashSet::new()))
}

// ── Internal message list ─────────────────────────────────────────────────────

/// The sort key of a block inside its group.
#[derive(Debug, Clone, Copy)]
enum SortKey {
    /// `(index, 1)`, where `index` is the content-block index of the
    /// response. A `toolUse` block with no position has `(u64::MAX, 1)`.
    At(u64, u8),
    /// A text block of a group with no `text` position. The key becomes
    /// `(k, 0)`, where `k` is the smallest keyed `toolUse` index of the group
    /// in the same wire message, or `u64::MAX` when there is none.
    BeforeFirstToolUse,
}

impl SortKey {
    fn resolve(self, first_tool_use: u64) -> (u64, u8) {
        match self {
            Self::At(index, rank) => (index, rank),
            Self::BeforeFirstToolUse => (first_tool_use, 0),
        }
    }
}

/// The place of a block in the response order of its source message.
#[derive(Debug, Clone, Copy)]
struct Slot {
    /// The item index of the source `AssistantMessage`. Keys of different
    /// groups are never compared.
    group: usize,
    key: SortKey,
}

/// One content block of a wire message.
#[derive(Debug, Clone)]
struct WireBlock {
    block: ContentBlock,
    /// `None` for a block that does not move in the final sort.
    slot: Option<Slot>,
    /// The text pieces of a splittable text block (SMA-854), each with its
    /// own key. Empty for a block that does not split.
    pieces: Vec<(SortKey, String)>,
}

impl WireBlock {
    fn plain(block: ContentBlock) -> Self {
        Self::slotted(block, None)
    }

    fn slotted(block: ContentBlock, slot: Option<Slot>) -> Self {
        Self {
            block,
            slot,
            pieces: Vec::new(),
        }
    }

    fn is_reasoning(&self) -> bool {
        matches!(self.block, ContentBlock::ReasoningContent(_))
    }

    fn is_tool_use(&self) -> bool {
        matches!(self.block, ContentBlock::ToolUse(_))
    }

    /// `true` when the block has a key from a position of its source.
    fn took_position(&self) -> bool {
        matches!(self.slot, Some(Slot { key: SortKey::At(index, _), .. }) if index != u64::MAX)
    }
}

/// One message of the request, before it becomes an SDK `Message`.
#[derive(Debug)]
struct WireMessage {
    role: ConversationRole,
    content: Vec<WireBlock>,
}

/// The positions of one source message: an `AssistantMessage` with at least
/// one valid reasoning block of this crate.
#[derive(Debug)]
struct Source {
    /// The `toolUse` positions by call id, in the order of the parts.
    tool_positions: HashMap<String, VecDeque<u64>>,
    /// `true` when the source has at least one `toolUse` position.
    needs_tool_use: bool,
    /// The text pieces of the joined text (SMA-854). Empty when the message
    /// does not split. The text block of the message takes them.
    pieces: Vec<(SortKey, String)>,
}

impl Source {
    /// The key of the next `toolUse` block with `call_id`. Each position is
    /// used once, so a repeated id takes its positions in order.
    fn tool_key(&mut self, call_id: &str) -> SortKey {
        let index = self
            .tool_positions
            .get_mut(call_id)
            .and_then(VecDeque::pop_front);
        SortKey::At(index.unwrap_or(u64::MAX), 1)
    }
}

/// The result of one translation pass, before the guards.
#[derive(Debug)]
struct Pass {
    system: Vec<SystemContentBlock>,
    messages: Vec<WireMessage>,
    /// `true` when the latest user message had blank text and produced no
    /// block. Dropping it could leave the request ending with an assistant turn.
    last_user_dropped: bool,
    /// The sources of this pass, by item index.
    sources: HashMap<usize, Source>,
}

/// Read the source of the `AssistantMessage` at item index `group`.
///
/// Returns `None` when the message has no valid reasoning block of this
/// crate. Else returns the source, the key of its text blocks and its
/// reasoning blocks in part order.
fn read_source(group: usize, content: &[ContentPart]) -> Option<(Source, SortKey, Vec<WireBlock>)> {
    let mut has_block = false;
    let mut reasoning: Vec<WireBlock> = Vec::new();
    let mut text_index: Option<u64> = None;
    // The `(index, bytes)` of each text position in part order, and the
    // indexes of the other positions (SMA-854).
    let mut text_positions: Vec<(u32, u64)> = Vec::new();
    let mut other_indexes: Vec<u32> = Vec::new();
    // The indexes of the reasoning and redacted blocks. A blank text piece
    // does not merge across one of them.
    let mut block_indexes: Vec<u32> = Vec::new();
    let mut tool_positions: HashMap<String, VecDeque<u64>> = HashMap::new();
    for part in content {
        match from_part(part) {
            Some((BedrockData::Block { index, block }, _)) => {
                has_block = true;
                other_indexes.push(index);
                block_indexes.push(index);
                match block.to_content_block() {
                    Some(b) => reasoning.push(WireBlock::slotted(
                        b,
                        Some(Slot {
                            group,
                            key: SortKey::At(u64::from(index), 1),
                        }),
                    )),
                    None => tracing::debug!(
                        target: "paigasus::bedrock::translate",
                        index,
                        block_type = block.type_name(),
                        "skipping bedrock reasoning block that does not build",
                    ),
                }
            }
            Some((BedrockData::Text { index, bytes }, _)) => {
                text_index.get_or_insert(u64::from(index));
                text_positions.push((index, bytes));
            }
            Some((BedrockData::ToolUse { index }, Some(call_id))) => {
                other_indexes.push(index);
                tool_positions
                    .entry(call_id.to_owned())
                    .or_default()
                    .push_back(u64::from(index));
            }
            Some((BedrockData::ToolUse { index }, None)) => {
                other_indexes.push(index);
                tracing::debug!(
                    target: "paigasus::bedrock::translate",
                    index,
                    "ignoring bedrock tool-use position with no call id",
                );
            }
            None => {}
        }
    }
    if !has_block {
        return None;
    }
    let text_key = text_index.map_or(SortKey::BeforeFirstToolUse, |i| SortKey::At(i, 1));
    let needs_tool_use = !tool_positions.is_empty();
    // Split only when a reasoning block is sent. Else the message builds as
    // before SMA-854.
    let pieces = if text_positions.len() >= 2 {
        text_pieces(content, &text_positions, &other_indexes, &block_indexes).unwrap_or_default()
    } else {
        Vec::new()
    };
    Some((
        Source {
            tool_positions,
            needs_tool_use,
            pieces,
        },
        text_key,
        reasoning,
    ))
}

/// Append `content` as a `role` turn. If the last message already has that
/// role, the content is appended to it (coalescing).
fn push_turn(messages: &mut Vec<WireMessage>, role: ConversationRole, content: Vec<WireBlock>) {
    match messages.last_mut() {
        Some(last) if last.role == role => last.content.extend(content),
        _ => messages.push(WireMessage { role, content }),
    }
}

/// Flush `pending` into an assistant turn on `messages`.
fn flush_assistant(messages: &mut Vec<WireMessage>, pending: &mut Vec<WireBlock>) {
    if !pending.is_empty() {
        push_turn(
            messages,
            ConversationRole::Assistant,
            std::mem::take(pending),
        );
    }
}

/// Flush the pending tool results into a user turn on `messages`.
fn flush_user_results(messages: &mut Vec<WireMessage>, pending: &mut Vec<ContentBlock>) {
    if !pending.is_empty() {
        let content = std::mem::take(pending)
            .into_iter()
            .map(WireBlock::plain)
            .collect();
        push_turn(messages, ConversationRole::User, content);
    }
}

fn tool_use_block(call_id: &str, name: &str, args: &serde_json::Value) -> ContentBlock {
    ContentBlock::ToolUse(
        ToolUseBlock::builder()
            .tool_use_id(call_id)
            .name(name)
            .input(value_to_document(args))
            .build()
            .expect("tool_use_id + name + input always valid"),
    )
}

/// One translation pass over `items`.
///
/// With `replay`, each `AssistantMessage` whose item index is not in
/// `stripped` and that has a valid reasoning block is a source: its blocks
/// carry slots. Without `replay`, no block has a slot and the pass gives the
/// messages of `main`.
fn translate_pass(items: &[Item], replay: bool, stripped: &HashSet<usize>) -> Pass {
    let mut system: Vec<SystemContentBlock> = Vec::new();
    let mut messages: Vec<WireMessage> = Vec::new();
    let mut sources: HashMap<usize, Source> = HashMap::new();
    // The group of the latest source, for the `Item::ToolCall`s after it.
    let mut current: Option<usize> = None;

    // Pending assistant-side content blocks (ToolUse / Text for an assistant turn
    // that hasn't been flushed yet).
    let mut pending_assistant: Vec<WireBlock> = Vec::new();
    // Pending ToolResult blocks to prepend to the next user turn.
    let mut pending_tool_results: Vec<ContentBlock> = Vec::new();
    // `true` when the latest user message had blank text and produced no
    // block. Dropping it could leave the request ending with an assistant turn.
    let mut last_user_dropped = false;

    for (i, item) in items.iter().enumerate() {
        match item {
            Item::System { content } => {
                // System items are pulled out to the `system` slot; flush any
                // in-progress turns first so ordering is preserved.
                flush_assistant(&mut messages, &mut pending_assistant);
                flush_user_results(&mut messages, &mut pending_tool_results);
                let text = text_of(content);
                if !is_blank(&text) {
                    system.push(SystemContentBlock::Text(text));
                }
            }

            Item::UserMessage { content } => {
                // A user part that gives a block ends the source. A tool
                // result does not end it, and a part that gives no block
                // (blank text, an unsupported part) acts as if absent.
                if content.iter().any(user_part_ends_source) {
                    current = None;
                }
                flush_assistant(&mut messages, &mut pending_assistant);
                // Pending tool results precede any user text in this turn.
                let mut blocks: Vec<ContentBlock> = std::mem::take(&mut pending_tool_results);
                let mut had_blank_text = false;
                for part in content {
                    match part {
                        ContentPart::Text { text } => {
                            if is_blank(text) {
                                had_blank_text = true;
                            } else {
                                blocks.push(ContentBlock::Text(text.clone()));
                            }
                        }
                        ContentPart::ToolResult { call_id, content } => {
                            // Native Anthropic-shaped ToolResult inside a UserMessage.
                            let result_block = build_tool_result_block(call_id, content);
                            blocks.push(ContentBlock::ToolResult(result_block));
                        }
                        // Provider data from another provider has no Bedrock form.
                        ContentPart::ProviderData { .. } => {}
                        _ => {
                            tracing::warn!(
                                target: "paigasus::bedrock::translate",
                                "unsupported ContentPart variant in UserMessage; skipping",
                            );
                        }
                    }
                }
                last_user_dropped = had_blank_text && blocks.is_empty();
                if !blocks.is_empty() {
                    let blocks = blocks.into_iter().map(WireBlock::plain).collect();
                    push_turn(&mut messages, ConversationRole::User, blocks);
                }
            }

            Item::AssistantMessage { content, .. } => {
                let mut source = if replay && !stripped.contains(&i) {
                    read_source(i, content)
                } else {
                    None
                };
                // An assistant message with no source of its own and only
                // `ToolUse` blocks is the nested form of `Item::ToolCall`.
                // It takes its slots from the active source.
                let nested_call = source.is_none()
                    && replay
                    && !content.is_empty()
                    && content.iter().all(|p| match p {
                        ContentPart::ToolUse { .. } => true,
                        ContentPart::Text { text } => is_blank(text),
                        ContentPart::Reasoning { .. } | ContentPart::ProviderData { .. } => true,
                        // Unsupported parts are skipped below, so they do not decide the form.
                        _ => true,
                    })
                    && content
                        .iter()
                        .any(|p| matches!(p, ContentPart::ToolUse { .. }));
                // The reasoning blocks go first, so that the control flow
                // sees them; the final sort puts them in response order.
                let mut blocks: Vec<WireBlock> = Vec::new();
                let text_key = source.as_mut().map(|(_, key, reasoning)| {
                    blocks.append(reasoning);
                    *key
                });
                let text_slot = text_key.map(|key| Slot { group: i, key });
                for part in content {
                    match part {
                        ContentPart::Text { text } => {
                            if !is_blank(text) {
                                let mut block =
                                    WireBlock::slotted(ContentBlock::Text(text.clone()), text_slot);
                                // The one text block carries the pieces.
                                if let Some((s, _, _)) = source.as_mut() {
                                    block.pieces = std::mem::take(&mut s.pieces);
                                }
                                blocks.push(block);
                            }
                        }
                        ContentPart::ToolUse {
                            call_id,
                            name,
                            args,
                        } => {
                            let slot = match source.as_mut() {
                                Some((s, _, _)) => Some(Slot {
                                    group: i,
                                    key: s.tool_key(call_id),
                                }),
                                None if nested_call => current.and_then(|g| {
                                    sources.get_mut(&g).map(|s| Slot {
                                        group: g,
                                        key: s.tool_key(call_id),
                                    })
                                }),
                                None => None,
                            };
                            blocks.push(WireBlock::slotted(
                                tool_use_block(call_id, name, args),
                                slot,
                            ));
                        }
                        ContentPart::Reasoning { .. } => {
                            tracing::debug!(
                                target: "paigasus::bedrock::translate",
                                "dropping ContentPart::Reasoning — round-trip not supported on Bedrock",
                            );
                        }
                        // Provider data has no block of its own here. The
                        // reasoning blocks of this crate come from the source.
                        ContentPart::ProviderData { .. } => {}
                        _ => {
                            tracing::warn!(
                                target: "paigasus::bedrock::translate",
                                "unsupported ContentPart variant in AssistantMessage; skipping",
                            );
                        }
                    }
                }
                // An item with no source ends the source only when it gives
                // a block. An item with no blocks acts as if absent.
                match source {
                    Some((s, _, _)) => {
                        sources.insert(i, s);
                        current = Some(i);
                    }
                    None if !blocks.is_empty() && !nested_call => current = None,
                    None => {}
                }
                // An assistant item with no blocks acts as if it were absent:
                // it flushes nothing, so an open tool round stays whole.
                //
                // Any non-empty message inside an open round (results
                // pending, not all calls answered) joins that round, as a
                // call does. These are the nested form of `Item::ToolCall`
                // and a message with text (SMA-824, SMA-836). A reasoning
                // block of a joined message stays when its own block is in
                // the same wire message. On the Anthropic API, `drop_block`
                // drops only that block, because the response that made it
                // had a different prefix, and keeps the reasoning of later
                // responses made on the joined history (SMA-978 probe). The
                // SMA-846 probe saw no prefix check on Bedrock (it checked the
                // signature, not the order). The block stays on purpose: a
                // drop here loses the same block, and a model without the
                // check can still use it. The join runs
                // only where a flush would put a user turn that lacks a
                // result right after the open assistant turn. Converse
                // rejects that turn (SMA-836 probe), so no accepted request
                // changes.
                if !blocks.is_empty()
                    && !pending_tool_results.is_empty()
                    && !round_is_answered(&messages, &pending_tool_results)
                {
                    last_user_dropped = false;
                    tracing::debug!(
                        target: "paigasus::bedrock::translate",
                        item = i,
                        blocks = blocks.len(),
                        "assistant message inside an open tool round joins that round",
                    );
                    pending_assistant.extend(blocks);
                } else if !blocks.is_empty() {
                    last_user_dropped = false;
                    // Queued calls go first, then the results that answer them.
                    flush_assistant(&mut messages, &mut pending_assistant);
                    flush_user_results(&mut messages, &mut pending_tool_results);
                    push_turn(&mut messages, ConversationRole::Assistant, blocks);
                }
            }

            Item::ToolCall {
                call_id,
                name,
                args,
            } => {
                last_user_dropped = false;
                // A new call follows results already seen. Close that user
                // turn only when the last assistant round is fully answered;
                // otherwise the call joins that round.
                if !pending_tool_results.is_empty()
                    && round_is_answered(&messages, &pending_tool_results)
                {
                    flush_user_results(&mut messages, &mut pending_tool_results);
                }
                let slot = current.and_then(|g| {
                    sources.get_mut(&g).map(|s| Slot {
                        group: g,
                        key: s.tool_key(call_id),
                    })
                });
                // Queue onto the pending assistant turn (flushed when a user
                // turn / system / end-of-input is encountered).
                pending_assistant.push(WireBlock::slotted(
                    tool_use_block(call_id, name, args),
                    slot,
                ));
            }

            Item::ToolResult { call_id, content } => {
                last_user_dropped = false;
                // Flush the preceding assistant turn that requested this result.
                flush_assistant(&mut messages, &mut pending_assistant);
                // Queue onto pending user / tool-result turn.
                let result_block = build_tool_result_block(call_id, content);
                pending_tool_results.push(ContentBlock::ToolResult(result_block));
            }

            _ => {
                tracing::warn!(
                    target: "paigasus::bedrock::translate",
                    "unknown Item variant; skipping",
                );
            }
        }
    }

    // Flush any remaining pending content.
    flush_assistant(&mut messages, &mut pending_assistant);
    flush_user_results(&mut messages, &mut pending_tool_results);

    Pass {
        system,
        messages,
        last_user_dropped,
        sources,
    }
}

/// The groups whose reasoning blocks fail the keep rule, in ascending order.
///
/// A group with reasoning blocks in a wire message fails when that message
/// is the last message of the request, or when the message holds no other
/// block of the group that keeps them: a text or `toolUse` block, and only a
/// `toolUse` that took a position when the source has `toolUse` positions.
fn failing_groups(pass: &Pass) -> Vec<usize> {
    let mut failed: BTreeSet<usize> = BTreeSet::new();
    let last = pass.messages.len().saturating_sub(1);
    for (p, m) in pass.messages.iter().enumerate() {
        let groups: BTreeSet<usize> = m
            .content
            .iter()
            .filter(|b| b.is_reasoning())
            .filter_map(|b| b.slot.map(|s| s.group))
            .collect();
        for g in groups {
            let needs_tool_use = pass.sources.get(&g).is_some_and(|s| s.needs_tool_use);
            let kept = p != last
                && m.content.iter().any(|b| {
                    b.slot.is_some_and(|s| s.group == g)
                        && !b.is_reasoning()
                        && (!needs_tool_use || (b.is_tool_use() && b.took_position()))
                });
            if !kept {
                failed.insert(g);
            }
        }
    }
    failed.into_iter().collect()
}

/// Run the guards of `main` on `pass`, then build the SDK messages.
fn finish_pass(pass: Pass) -> Result<TranslatedMessages, ModelError> {
    let Pass {
        system,
        messages,
        last_user_dropped,
        ..
    } = pass;

    // Guard: nothing to send.
    if messages.is_empty() {
        return Err(ModelError::Other(anyhow::anyhow!(
            "no message with content to send (empty or whitespace-only text and unsupported parts are not sent)"
        )));
    }

    // Guard: a dropped blank user message must not leave the request ending
    // with an assistant turn. Converse would treat that as a prefill.
    if last_user_dropped
        && messages
            .last()
            .is_some_and(|m| m.role == ConversationRole::Assistant)
    {
        return Err(ModelError::Other(anyhow::anyhow!(
            "the last user message had only empty or whitespace-only text, which is not sent; the request would end with an assistant message"
        )));
    }

    let messages = messages
        .into_iter()
        .map(|m| {
            let mut content = m.content;
            clear_slots_without_reasoning(&mut content);
            expand_pieces(&mut content);
            let blocks: Vec<ContentBlock> =
                sort_groups(content).into_iter().map(|b| b.block).collect();
            Message::builder()
                .role(m.role)
                .set_content(Some(blocks))
                .build()
                .expect("role + non-empty content always valid")
        })
        .collect();

    Ok(TranslatedMessages { system, messages })
}

/// Clear the slot of each block whose group has no reasoning block in this
/// message. A `toolUse` that a split moved to another message loses its key
/// there.
fn clear_slots_without_reasoning(content: &mut [WireBlock]) {
    let groups: HashSet<usize> = content
        .iter()
        .filter(|b| b.is_reasoning())
        .filter_map(|b| b.slot.map(|s| s.group))
        .collect();
    for b in content.iter_mut() {
        if b.slot.is_some_and(|s| !groups.contains(&s.group)) {
            b.slot = None;
        }
    }
}

/// Cut the text blocks into their pieces (SMA-854). A block with no slot
/// keeps its one joined text block.
fn expand_pieces(content: &mut Vec<WireBlock>) {
    if content.iter().all(|b| b.pieces.is_empty()) {
        return;
    }
    let mut out = Vec::with_capacity(content.len());
    for mut block in content.drain(..) {
        let pieces = std::mem::take(&mut block.pieces);
        let Some(slot) = block.slot.filter(|_| !pieces.is_empty()) else {
            out.push(block);
            continue;
        };
        out.extend(pieces.into_iter().map(|(key, text)| {
            WireBlock::slotted(ContentBlock::Text(text), Some(Slot { key, ..slot }))
        }));
    }
    *content = out;
}

/// Why a message does not split into text pieces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplitRefusal {
    /// The block indexes do not strictly increase.
    NotIncreasing,
    /// A text index is also the index of a non-text block.
    IndexCollision,
    /// The byte counts do not add up to the length of the text.
    SumMismatch,
    /// A cut falls inside a multi-byte character.
    NotCharBoundary,
    /// A piece is empty or only whitespace, and it has no piece that is not
    /// blank to merge into without a reasoning block between them. Converse
    /// rejects a blank text block.
    BlankPiece,
}

/// Plans how to cut the joined text into pieces at the `Text` positions.
///
/// `positions` holds the `(index, bytes)` of each text position in part
/// order. `other_indexes` holds the indexes of the other positions of the
/// message. `block_indexes` holds the indexes of the reasoning and redacted
/// blocks (a subset of `other_indexes`).
///
/// A zero-byte position gives no piece. A blank piece is never a block of its
/// own. It merges into the next piece
/// that is not blank, when no block index lies between them. Else it merges
/// into the previous piece that is not blank, with the same condition. Else
/// the plan is refused. A merged piece keeps the index of the piece that is
/// not blank, and its range covers the merged bytes in order. The function
/// does not slice the text and does not panic.
fn split_plan(
    text: &str,
    positions: &[(u32, u64)],
    other_indexes: &[u32],
    block_indexes: &[u32],
) -> Result<Vec<(u32, std::ops::Range<usize>)>, SplitRefusal> {
    if positions.windows(2).any(|pair| pair[1].0 <= pair[0].0) {
        return Err(SplitRefusal::NotIncreasing);
    }
    if positions
        .iter()
        .any(|(index, _)| other_indexes.contains(index))
    {
        return Err(SplitRefusal::IndexCollision);
    }
    let mut cuts = Vec::with_capacity(positions.len());
    let mut start: usize = 0;
    for (index, bytes) in positions {
        let len = usize::try_from(*bytes).map_err(|_| SplitRefusal::SumMismatch)?;
        let end = start.checked_add(len).ok_or(SplitRefusal::SumMismatch)?;
        // A zero-byte position is not a piece. It gives no block and no
        // barrier.
        if len > 0 {
            cuts.push((*index, start..end));
        }
        start = end;
    }
    if start != text.len() {
        return Err(SplitRefusal::SumMismatch);
    }
    if cuts.iter().any(|(_, r)| !text.is_char_boundary(r.end)) {
        return Err(SplitRefusal::NotCharBoundary);
    }
    merge_blank_pieces(text, &cuts, block_indexes)
}

/// Merge each blank piece of `cuts` into a piece that is not blank, by the
/// rule of [`split_plan`]. Bedrock refuses a blank text block.
fn merge_blank_pieces(
    text: &str,
    cuts: &[(u32, std::ops::Range<usize>)],
    block_indexes: &[u32],
) -> Result<Vec<(u32, std::ops::Range<usize>)>, SplitRefusal> {
    let blank: Vec<bool> = cuts
        .iter()
        .map(|(_, r)| text.get(r.clone()).is_none_or(is_blank))
        .collect();
    let block_between = |a: u32, b: u32| block_indexes.iter().any(|&k| a < k && k < b);
    // `owner[i]` is the cut that piece `i` goes into. The owners do not
    // decrease: a blank piece that merges forward makes each later blank
    // piece before the same target merge forward too.
    let mut owner: Vec<usize> = Vec::with_capacity(cuts.len());
    for (i, (index, _)) in cuts.iter().enumerate() {
        if !blank[i] {
            owner.push(i);
            continue;
        }
        let next = (i + 1..cuts.len())
            .find(|&j| !blank[j])
            .filter(|&j| !block_between(*index, cuts[j].0));
        let prev = (0..i)
            .rev()
            .find(|&j| !blank[j])
            .filter(|&j| !block_between(cuts[j].0, *index));
        owner.push(next.or(prev).ok_or(SplitRefusal::BlankPiece)?);
    }
    let mut merged: Vec<(u32, std::ops::Range<usize>)> = Vec::with_capacity(cuts.len());
    for ((_, range), &o) in cuts.iter().zip(&owner) {
        let index = cuts[o].0;
        match merged.last_mut() {
            Some((last, r)) if *last == index => r.end = range.end,
            _ => merged.push((index, range.clone())),
        }
    }
    Ok(merged)
}

/// The text pieces of a splittable message, each with its own key, or `None`
/// when the message builds one joined text block (SMA-854).
///
/// The message has two or more text positions. The debug lines hold the
/// reason and the lengths only, never the text.
fn text_pieces(
    content: &[ContentPart],
    positions: &[(u32, u64)],
    other_indexes: &[u32],
    block_indexes: &[u32],
) -> Option<Vec<(SortKey, String)>> {
    let texts: Vec<&str> = content
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text { text } if !text.is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let text = match texts.as_slice() {
        [] => return None,
        [text] => *text,
        _ => {
            tracing::debug!(
                target: "paigasus::bedrock::translate",
                reason = "several text parts",
                positions = positions.len(),
                text_bytes = texts.iter().map(|t| t.len()).sum::<usize>(),
                "bedrock text does not split; one joined block",
            );
            return None;
        }
    };
    // A blank joined text has no text block, so it has no carrier.
    if is_blank(text) {
        return None;
    }
    let cuts = match split_plan(text, positions, other_indexes, block_indexes) {
        Ok(cuts) => cuts,
        Err(reason) => {
            tracing::debug!(
                target: "paigasus::bedrock::translate",
                ?reason,
                positions = positions.len(),
                text_bytes = text.len(),
                "bedrock text does not split; one joined block",
            );
            return None;
        }
    };
    // `split_plan` checked every range. If a slice still fails, the message
    // builds one joined block, so that no piece of the text is lost.
    cuts.into_iter()
        .map(|(index, range)| {
            text.get(range)
                .map(|piece| (SortKey::At(u64::from(index), 1), piece.to_owned()))
        })
        .collect()
}

/// Put the blocks of each group back in response order.
///
/// For each group, take the positions its blocks have in the message, sort
/// those blocks by key (stable), and write them back into the same
/// positions. Blocks of other groups and blocks with no slot do not move.
fn sort_groups(content: Vec<WireBlock>) -> Vec<WireBlock> {
    let mut groups: Vec<usize> = Vec::new();
    for slot in content.iter().filter_map(|b| b.slot) {
        if !groups.contains(&slot.group) {
            groups.push(slot.group);
        }
    }
    // `order[p]` is the old position of the block that goes to position `p`.
    let mut order: Vec<usize> = (0..content.len()).collect();
    for group in groups {
        let at: Vec<usize> = content
            .iter()
            .enumerate()
            .filter(|(_, b)| b.slot.is_some_and(|s| s.group == group))
            .map(|(i, _)| i)
            .collect();
        let first_tool_use = at
            .iter()
            .filter(|&&i| content[i].is_tool_use())
            .filter_map(|&i| match content[i].slot.map(|s| s.key) {
                Some(SortKey::At(index, _)) if index != u64::MAX => Some(index),
                _ => None,
            })
            .min()
            .unwrap_or(u64::MAX);
        let mut sorted = at.clone();
        sorted.sort_by_key(|&i| content[i].slot.map(|s| s.key.resolve(first_tool_use)));
        for (p, old) in at.into_iter().zip(sorted) {
            order[p] = old;
        }
    }
    let mut cells: Vec<Option<WireBlock>> = content.into_iter().map(Some).collect();
    order
        .into_iter()
        .map(|old| cells[old].take().expect("each position is used once"))
        .collect()
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// `true` when `text` is empty or only whitespace. Converse rejects such blocks.
fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// `true` when a part of a `UserMessage` gives a block that is not a tool
/// result. Only text that is not blank does: the translator drops blank
/// text, provider data and the unsupported parts.
fn user_part_ends_source(part: &ContentPart) -> bool {
    matches!(part, ContentPart::Text { text } if !is_blank(text))
}

/// `true` when every `ToolUse` id in the trailing run of assistant messages
/// has a matching `ToolResult` in `results`. Converse joins adjacent assistant
/// messages into one turn, so the whole run is one round. Also `true` when the
/// last message is not an assistant message, so the results then flush as
/// before.
fn round_is_answered(messages: &[WireMessage], results: &[ContentBlock]) -> bool {
    messages
        .iter()
        .rev()
        .take_while(|m| m.role == ConversationRole::Assistant)
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match &b.block {
            ContentBlock::ToolUse(tu) => Some(tu.tool_use_id.as_str()),
            _ => None,
        })
        .all(|id| {
            results.iter().any(|r| match r {
                ContentBlock::ToolResult(tr) => tr.tool_use_id == id,
                _ => false,
            })
        })
}

/// Extract and concatenate all text from a `Vec<ContentPart>`.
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

/// Build a `ToolResultBlock` from a call_id + content.
fn build_tool_result_block(call_id: &str, content: &[ContentPart]) -> ToolResultBlock {
    let text = text_of(content);
    ToolResultBlock::builder()
        .tool_use_id(call_id)
        .content(ToolResultContentBlock::Text(text))
        .build()
        .expect("tool_use_id + content always valid")
}

// ── Wire-projection helper (for snapshot tests) ───────────────────────────────

/// Project [`TranslatedMessages`] into a stable [`serde_json::Value`] for
/// snapshot tests. The projection is independent of SDK `Debug` output.
#[cfg(test)]
pub(crate) fn messages_to_wire_json(tm: &TranslatedMessages) -> Value {
    let system: Vec<Value> = tm
        .system
        .iter()
        .map(|s| match s {
            SystemContentBlock::Text(t) => json!({"type": "text", "text": t}),
            _ => json!({"type": "unknown"}),
        })
        .collect();

    let messages: Vec<Value> = tm
        .messages
        .iter()
        .map(|m| {
            let role = match m.role {
                ConversationRole::User => "user",
                ConversationRole::Assistant => "assistant",
                _ => "unknown",
            };
            let content: Vec<Value> = m
                .content
                .iter()
                .map(|b| match b {
                    ContentBlock::Text(t) => json!({"type": "text", "text": t}),
                    ContentBlock::ToolUse(tu) => json!({
                        "type": "tool_use",
                        "toolUseId": tu.tool_use_id,
                        "name": tu.name,
                    }),
                    ContentBlock::ToolResult(tr) => {
                        let result_text = tr
                            .content
                            .iter()
                            .find_map(|c| {
                                if let ToolResultContentBlock::Text(t) = c {
                                    Some(t.as_str())
                                } else {
                                    None
                                }
                            })
                            .unwrap_or("");
                        json!({
                            "type": "tool_result",
                            "toolUseId": tr.tool_use_id,
                            "content": result_text,
                        })
                    }
                    ContentBlock::ReasoningContent(rc) => {
                        use aws_sdk_bedrockruntime::types::ReasoningContentBlock;
                        use base64::Engine as _;
                        match rc {
                            ReasoningContentBlock::ReasoningText(t) => json!({
                                "type": "reasoning_text",
                                "text": t.text(),
                                "signature": t.signature(),
                            }),
                            ReasoningContentBlock::RedactedContent(b) => json!({
                                "type": "redacted",
                                "data": base64::engine::general_purpose::STANDARD.encode(b.as_ref()),
                            }),
                            _ => json!({"type": "unknown"}),
                        }
                    }
                    _ => json!({"type": "unknown"}),
                })
                .collect();
            json!({"role": role, "content": content})
        })
        .collect();

    json!({"system": system, "messages": messages})
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use paigasus_helikon_core::ContentPart;
    use serde_json::json;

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

    fn system(t: &str) -> Item {
        Item::System {
            content: vec![text(t)],
        }
    }

    // Helper: parse the wire projection for assertions.
    fn wire(items: &[Item]) -> Result<Value, ModelError> {
        let tm = items_to_messages(items)?;
        Ok(messages_to_wire_json(&tm))
    }

    #[test]
    fn empty_conversation_returns_error() {
        let err = items_to_messages(&[]).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn system_only_returns_error() {
        // System items don't count as messages.
        let items = vec![system("be helpful")];
        let err = items_to_messages(&items).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
    }

    #[test]
    fn system_item_goes_to_system_slot() {
        let items = vec![system("be helpful"), user(vec![text("hi")])];
        let tm = items_to_messages(&items).unwrap();
        assert_eq!(tm.system.len(), 1);
        assert!(matches!(&tm.system[0], SystemContentBlock::Text(t) if t == "be helpful"));
        assert_eq!(tm.messages.len(), 1);
    }

    #[test]
    fn single_user_message_emits_one_user_turn() {
        let items = vec![user(vec![text("hello")])];
        let w = wire(&items).unwrap();
        assert_eq!(w["messages"].as_array().unwrap().len(), 1);
        assert_eq!(w["messages"][0]["role"], "user");
        assert_eq!(w["messages"][0]["content"][0]["type"], "text");
        assert_eq!(w["messages"][0]["content"][0]["text"], "hello");
    }

    #[test]
    fn assistant_first_is_sent_without_placeholder() {
        let items = vec![assistant(vec![text("done")])];
        let w = wire(&items).unwrap();
        assert_eq!(
            w["messages"],
            json!([{"role": "assistant", "content": [{"type": "text", "text": "done"}]}])
        );
    }

    #[test]
    fn tool_call_item_queues_onto_assistant_turn() {
        let items = vec![Item::ToolCall {
            call_id: "tu_1".to_owned(),
            name: "ping".to_owned(),
            args: json!({"host": "example.com"}),
        }];
        let w = wire(&items).unwrap();
        let msgs = w["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["role"], "assistant");
        assert_eq!(msgs[0]["content"][0]["type"], "tool_use");
        assert_eq!(msgs[0]["content"][0]["toolUseId"], "tu_1");
    }

    #[test]
    fn tool_result_item_queues_onto_user_turn() {
        let items = vec![
            user(vec![text("call ping")]),
            assistant(vec![ContentPart::ToolUse {
                call_id: "tu_1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            }]),
            Item::ToolResult {
                call_id: "tu_1".to_owned(),
                content: vec![text("pong")],
            },
        ];
        let tm = items_to_messages(&items).unwrap();
        assert_eq!(tm.messages.len(), 3);
        assert_eq!(tm.messages[0].role, ConversationRole::User);
        assert_eq!(tm.messages[1].role, ConversationRole::Assistant);
        assert_eq!(tm.messages[2].role, ConversationRole::User);
        let user_content = &tm.messages[2].content;
        assert_eq!(user_content.len(), 1);
        assert!(matches!(&user_content[0], ContentBlock::ToolResult(_)));
    }

    #[test]
    fn tool_result_followed_by_user_message_merges_into_one_user_turn() {
        let items = vec![
            user(vec![text("call ping")]),
            assistant(vec![ContentPart::ToolUse {
                call_id: "tu_1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            }]),
            Item::ToolResult {
                call_id: "tu_1".to_owned(),
                content: vec![text("pong")],
            },
            user(vec![text("now what?")]),
        ];
        let w = wire(&items).unwrap();
        let msgs = w["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3, "must not produce consecutive user turns");
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        let user_msg = &msgs[2];
        assert_eq!(user_msg["role"], "user");
        let content = user_msg["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "tool_result");
        assert_eq!(content[1]["type"], "text");
    }

    /// SMA-804: a checkpoint `Inject` leaves a tool result directly followed
    /// by a user message. Bedrock merges both into one user turn.
    #[test]
    fn tool_result_then_user_message_request_shape() {
        let items = vec![
            user(vec![text("start")]),
            assistant(vec![text("calling")]),
            Item::ToolCall {
                call_id: "tu_1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            },
            Item::ToolResult {
                call_id: "tu_1".to_owned(),
                content: vec![text("pong")],
            },
            user(vec![text("news")]),
        ];
        let w = wire(&items).unwrap();
        assert_eq!(
            w["messages"],
            json!([
                {"role": "user", "content": [{"type": "text", "text": "start"}]},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "calling"},
                    {"type": "tool_use", "toolUseId": "tu_1", "name": "ping"},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "toolUseId": "tu_1", "content": "pong"},
                    {"type": "text", "text": "news"},
                ]},
            ])
        );
    }

    #[test]
    fn multiple_system_items_all_go_to_system_slot() {
        let items = vec![system("rule 1"), system("rule 2"), user(vec![text("hi")])];
        let tm = items_to_messages(&items).unwrap();
        assert_eq!(tm.system.len(), 2);
        assert_eq!(tm.messages.len(), 1);
    }

    #[test]
    fn assistant_message_with_tool_use_part_emits_tool_use_block() {
        let items = vec![
            user(vec![text("do it")]),
            assistant(vec![
                text("ok"),
                ContentPart::ToolUse {
                    call_id: "tu_x".to_owned(),
                    name: "search".to_owned(),
                    args: json!({"q": "rust"}),
                },
            ]),
        ];
        let w = wire(&items).unwrap();
        let content = &w["messages"][1]["content"];
        assert_eq!(content.as_array().unwrap().len(), 2);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "tool_use");
        assert_eq!(content[1]["name"], "search");
    }

    // ── Fix C tests: coalesce adjacent same-role turns ────────────────────────

    #[test]
    fn adjacent_user_messages_coalesce_into_one_turn() {
        let items = vec![user(vec![text("first")]), user(vec![text("second")])];
        let w = wire(&items).unwrap();
        let msgs = w["messages"].as_array().unwrap();
        assert_eq!(
            msgs.len(),
            1,
            "two adjacent user messages must merge into one turn"
        );
        assert_eq!(msgs[0]["role"], "user");
        let content = msgs[0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["text"], "first");
        assert_eq!(content[1]["text"], "second");
    }

    #[test]
    fn assistant_message_followed_by_tool_call_stays_on_same_assistant_turn() {
        // Item::AssistantMessage + Item::ToolCall → single assistant message with both blocks.
        // AssistantMessage is pushed as an assistant turn, then ToolCall queues to
        // pending_assistant, which at end-of-input is flushed and coalesced into the
        // existing assistant turn.
        let items = vec![
            user(vec![text("do it")]),
            assistant(vec![text("ok, calling tool")]),
            Item::ToolCall {
                call_id: "tu_1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            },
        ];
        let w = wire(&items).unwrap();
        let msgs = w["messages"].as_array().unwrap();
        // user + one assistant turn (text + tool_use coalesced)
        assert_eq!(
            msgs.len(),
            2,
            "assistant text + tool_call must be one assistant turn"
        );
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        let content = msgs[1]["content"].as_array().unwrap();
        assert_eq!(
            content.len(),
            2,
            "assistant turn has text block + tool_use block"
        );
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "tool_use");
    }

    #[test]
    fn adjacent_tool_results_coalesce_into_one_user_turn() {
        let items = vec![
            user(vec![text("do both")]),
            assistant(vec![
                ContentPart::ToolUse {
                    call_id: "tu_a".to_owned(),
                    name: "a".to_owned(),
                    args: json!({}),
                },
                ContentPart::ToolUse {
                    call_id: "tu_b".to_owned(),
                    name: "b".to_owned(),
                    args: json!({}),
                },
            ]),
            Item::ToolResult {
                call_id: "tu_a".to_owned(),
                content: vec![text("A!")],
            },
            Item::ToolResult {
                call_id: "tu_b".to_owned(),
                content: vec![text("B!")],
            },
        ];
        let tm = items_to_messages(&items).unwrap();
        assert_eq!(tm.messages.len(), 3);
        assert_eq!(tm.messages[2].role, ConversationRole::User);
        assert_eq!(tm.messages[2].content.len(), 2);
    }

    // ── SMA-824: blank text is never sent ─────────────────────────────────────

    const NO_CONTENT: &str = "no message with content to send";

    fn t(role: &str, s: &str) -> Value {
        json!({"role": role, "content": [{"type": "text", "text": s}]})
    }

    fn tool_use_item(id: &str) -> ContentPart {
        ContentPart::ToolUse {
            call_id: id.to_owned(),
            name: "ping".to_owned(),
            args: json!({}),
        }
    }

    fn result_item(id: &str, s: &str) -> Item {
        Item::ToolResult {
            call_id: id.to_owned(),
            content: vec![text(s)],
        }
    }

    fn blank_between(blank: &str) -> Vec<Item> {
        vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            user(vec![text(blank)]),
            user(vec![text("r")]),
        ]
    }

    #[test]
    fn empty_text_part_is_dropped() {
        let w = wire(&blank_between("")).unwrap();
        assert_eq!(
            w["messages"],
            json!([t("user", "q"), t("assistant", "a"), t("user", "r")])
        );
    }

    #[test]
    fn whitespace_only_text_part_is_dropped() {
        let w = wire(&blank_between("  \n\t")).unwrap();
        assert_eq!(
            w["messages"],
            json!([t("user", "q"), t("assistant", "a"), t("user", "r")])
        );
    }

    #[test]
    fn unicode_whitespace_text_part_is_dropped() {
        let w = wire(&blank_between("\u{00A0}\u{2003}")).unwrap();
        assert_eq!(
            w["messages"],
            json!([t("user", "q"), t("assistant", "a"), t("user", "r")])
        );
    }

    #[test]
    fn blank_text_is_dropped_but_real_text_kept_verbatim() {
        let w = wire(&[user(vec![text(""), text("  hi  ")])]).unwrap();
        assert_eq!(w["messages"], json!([t("user", "  hi  ")]));
    }

    #[test]
    fn blank_user_text_keeps_pending_tool_results() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_item("tu_1")]),
            result_item("tu_1", "pong"),
            user(vec![text("")]),
        ];
        let w = wire(&items).unwrap();
        assert_eq!(
            w["messages"],
            json!([
                t("user", "q"),
                {"role": "assistant", "content": [{"type": "tool_use", "toolUseId": "tu_1", "name": "ping"}]},
                {"role": "user", "content": [{"type": "tool_result", "toolUseId": "tu_1", "content": "pong"}]},
            ])
        );
    }

    #[test]
    fn blank_assistant_text_is_dropped() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![text("  "), text("a")]),
        ];
        let w = wire(&items).unwrap();
        assert_eq!(w["messages"], json!([t("user", "q"), t("assistant", "a")]));
    }

    #[test]
    fn assistant_with_no_blocks_is_not_sent() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![text("")]),
            user(vec![text("r")]),
        ];
        let w = wire(&items).unwrap();
        assert_eq!(
            w["messages"],
            json!([{"role": "user", "content": [
                {"type": "text", "text": "q"},
                {"type": "text", "text": "r"},
            ]}])
        );
    }

    #[test]
    fn replayed_blank_user_between_real_turns_is_dropped() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            user(vec![text("")]),
            user(vec![text("r")]),
            assistant(vec![text("b")]),
        ];
        let w = wire(&items).unwrap();
        assert_eq!(
            w["messages"],
            json!([
                t("user", "q"),
                t("assistant", "a"),
                t("user", "r"),
                t("assistant", "b")
            ])
        );
    }

    #[test]
    fn blank_first_user_gives_assistant_first() {
        let items = vec![
            user(vec![text("")]),
            assistant(vec![text("a")]),
            user(vec![text("b")]),
        ];
        let w = wire(&items).unwrap();
        assert_eq!(w["messages"], json!([t("assistant", "a"), t("user", "b")]));
    }

    #[test]
    fn whitespace_only_system_is_absent() {
        let tm = items_to_messages(&[system("  \n"), user(vec![text("hi")])]).unwrap();
        assert!(tm.system.is_empty());
        for items in [vec![system("")], vec![system("  "), user(vec![text("")])]] {
            let err = items_to_messages(&items).unwrap_err();
            assert!(matches!(err, ModelError::Other(_)));
            assert!(err.to_string().contains(NO_CONTENT), "{err}");
        }
    }

    #[test]
    fn blank_system_inside_open_round_still_flushes() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_item("t1"), tool_use_item("t2")]),
            res("t1"),
            system(" "),
            call_item("t3"),
        ];
        let tm = items_to_messages(&items).unwrap();
        assert!(tm.system.is_empty());
        assert_eq!(
            messages_to_wire_json(&tm)["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tu("t1"), tu("t2")]),
                msg("user", vec![tr("t1")]),
                msg("assistant", vec![tu("t3")]),
            ])
        );
    }

    #[test]
    fn only_blank_user_returns_error() {
        let err = items_to_messages(&[user(vec![text("")])]).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
        assert!(err.to_string().contains(NO_CONTENT), "{err}");
    }

    // ── Tool rounds keep item order (SMA-824) ─────────────────────────────

    fn call_item(id: &str) -> Item {
        Item::ToolCall {
            call_id: id.to_owned(),
            name: "ping".to_owned(),
            args: json!({}),
        }
    }

    fn tu(id: &str) -> Value {
        json!({"type": "tool_use", "toolUseId": id, "name": "ping"})
    }

    fn tr(id: &str) -> Value {
        json!({"type": "tool_result", "toolUseId": id, "content": id.replace('t', "r")})
    }

    fn tx(s: &str) -> Value {
        json!({"type": "text", "text": s})
    }

    fn msg(role: &str, content: Vec<Value>) -> Value {
        json!({"role": role, "content": content})
    }

    /// `r1` answers `t1`, and so on.
    fn res(id: &str) -> Item {
        result_item(id, &id.replace('t', "r"))
    }

    fn two_rounds() -> Vec<Item> {
        vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            call_item("t1"),
            res("t1"),
            call_item("t2"),
        ]
    }

    fn two_rounds_expected() -> Vec<Value> {
        vec![
            msg("user", vec![tx("q")]),
            msg("assistant", vec![tx("a"), tu("t1")]),
            msg("user", vec![tr("t1")]),
            msg("assistant", vec![tu("t2")]),
        ]
    }

    #[test]
    fn tool_call_after_pending_result_does_not_fold_into_earlier_assistant() {
        let mut items = two_rounds();
        items.push(res("t2"));
        let mut exp = two_rounds_expected();
        exp.push(msg("user", vec![tr("t2")]));
        assert_eq!(wire(&items).unwrap()["messages"], json!(exp));
    }

    #[test]
    fn orphan_result_before_tool_call_flushes_as_before() {
        let items = vec![
            user(vec![text("q")]),
            result_item("rX", "x"),
            call_item("t1"),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg(
                    "user",
                    vec![
                        tx("q"),
                        json!({"type": "tool_result", "toolUseId": "rX", "content": "x"})
                    ]
                ),
                msg("assistant", vec![tu("t1")]),
            ])
        );
    }

    #[test]
    fn tool_call_after_pending_result_at_end_of_input() {
        assert_eq!(
            wire(&two_rounds()).unwrap()["messages"],
            json!(two_rounds_expected())
        );
    }

    #[test]
    fn tool_call_after_pending_result_at_system() {
        let mut items = two_rounds();
        items.push(system("s"));
        let tm = items_to_messages(&items).unwrap();
        assert_eq!(
            messages_to_wire_json(&tm)["messages"],
            json!(two_rounds_expected())
        );
        assert_eq!(tm.system.len(), 1);
        assert!(matches!(&tm.system[0], SystemContentBlock::Text(t) if t == "s"));
    }

    #[test]
    fn tool_call_after_pending_result_at_user_message() {
        let mut items = two_rounds();
        items.push(user(vec![text("x")]));
        let mut exp = two_rounds_expected();
        exp.push(msg("user", vec![tx("x")]));
        assert_eq!(wire(&items).unwrap()["messages"], json!(exp));
    }

    fn alternating_expected() -> Value {
        json!([
            msg("user", vec![tx("q")]),
            msg("assistant", vec![tu("t1")]),
            msg("user", vec![tr("t1")]),
            msg("assistant", vec![tu("t2")]),
            msg("user", vec![tr("t2")]),
            msg("assistant", vec![tx("done")]),
        ])
    }

    #[test]
    fn multi_round_tool_loop_without_assistant_text_alternates() {
        let items = vec![
            user(vec![text("q")]),
            call_item("t1"),
            res("t1"),
            call_item("t2"),
            res("t2"),
            assistant(vec![text("done")]),
        ];
        assert_eq!(wire(&items).unwrap()["messages"], alternating_expected());
    }

    #[test]
    fn reasoning_only_multi_round_loop_alternates() {
        let reasoning = || {
            assistant(vec![ContentPart::Reasoning {
                text: "thinking".to_owned(),
            }])
        };
        let items = vec![
            user(vec![text("q")]),
            reasoning(),
            call_item("t1"),
            res("t1"),
            reasoning(),
            call_item("t2"),
            res("t2"),
            assistant(vec![text("done")]),
        ];
        assert_eq!(wire(&items).unwrap()["messages"], alternating_expected());
    }

    #[test]
    fn whitespace_assistant_before_tool_call_keeps_order() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![text("  ")]),
            call_item("t1"),
            res("t1"),
            assistant(vec![text("done")]),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tu("t1")]),
                msg("user", vec![tr("t1")]),
                msg("assistant", vec![tx("done")]),
            ])
        );
    }

    #[test]
    fn interleaved_parallel_round_is_not_split() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_item("t1"), tool_use_item("t2")]),
            res("t1"),
            call_item("t3"),
            res("t2"),
            res("t3"),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tu("t1"), tu("t2"), tu("t3")]),
                msg("user", vec![tr("t1"), tr("t2"), tr("t3")]),
            ])
        );
    }

    #[test]
    fn out_of_order_results_keep_one_round() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_item("t1"), tool_use_item("t2")]),
            res("t2"),
            res("t1"),
            assistant(vec![text("done")]),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tu("t1"), tu("t2")]),
                msg("user", vec![tr("t2"), tr("t1")]),
                msg("assistant", vec![tx("done")]),
            ])
        );
    }

    #[test]
    fn dropped_assistant_inside_open_round_does_not_split_it() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_item("t1"), tool_use_item("t2")]),
            res("t1"),
            assistant(vec![text("")]),
            res("t2"),
            assistant(vec![text("done")]),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tu("t1"), tu("t2")]),
                msg("user", vec![tr("t1"), tr("t2")]),
                msg("assistant", vec![tx("done")]),
            ])
        );
    }

    #[test]
    fn dropped_assistant_between_result_and_user_keeps_one_user_turn() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_item("t1")]),
            res("t1"),
            assistant(vec![ContentPart::Reasoning {
                text: "thinking".to_owned(),
            }]),
            user(vec![text("next")]),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tu("t1")]),
                msg("user", vec![tr("t1"), tx("next")]),
            ])
        );
    }

    #[test]
    fn text_assistant_inside_open_round_joins_it() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            call_item("t1"),
            call_item("t2"),
            res("t1"),
            call_item("t3"),
            assistant(vec![text("b")]),
            res("t2"),
            res("t3"),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg(
                    "assistant",
                    vec![tx("a"), tu("t1"), tu("t2"), tu("t3"), tx("b")]
                ),
                msg("user", vec![tr("t1"), tr("t2"), tr("t3")]),
            ])
        );
    }

    #[test]
    fn mixed_assistant_inside_open_round_matches_top_level_form() {
        let head = vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_item("t1"), tool_use_item("t2")]),
            res("t1"),
        ];
        let tail = vec![res("t2"), res("t3")];
        let mut nested_form = head.clone();
        nested_form.push(assistant(vec![text("b"), tool_use_item("t3")]));
        nested_form.extend(tail.clone());
        let mut top_level = head;
        top_level.push(assistant(vec![text("b")]));
        top_level.push(call_item("t3"));
        top_level.extend(tail);
        let expected = json!([
            msg("user", vec![tx("q")]),
            msg("assistant", vec![tu("t1"), tu("t2"), tx("b"), tu("t3")]),
            msg("user", vec![tr("t1"), tr("t2"), tr("t3")]),
        ]);
        assert_eq!(wire(&nested_form).unwrap()["messages"], expected);
        assert_eq!(wire(&top_level).unwrap()["messages"], expected);
    }

    #[test]
    fn text_inside_open_round_then_blank_user() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_item("t1"), tool_use_item("t2")]),
            res("t1"),
            assistant(vec![text("b")]),
            user(vec![text("")]),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tu("t1"), tu("t2"), tx("b")]),
                msg("user", vec![tr("t1")]),
            ])
        );
    }

    #[test]
    fn nested_tool_use_inside_open_round_joins_it() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_item("t1"), tool_use_item("t2")]),
            res("t1"),
            assistant(vec![tool_use_item("t3")]),
            res("t2"),
            res("t3"),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tu("t1"), tu("t2"), tu("t3")]),
                msg("user", vec![tr("t1"), tr("t2"), tr("t3")]),
            ])
        );
    }

    #[test]
    fn nested_tool_use_after_answered_round_starts_new_round() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![tool_use_item("t1")]),
            res("t1"),
            assistant(vec![tool_use_item("t2")]),
            res("t2"),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tu("t1")]),
                msg("user", vec![tr("t1")]),
                msg("assistant", vec![tu("t2")]),
                msg("user", vec![tr("t2")]),
            ])
        );
    }

    // ── Drop-induced final assistant message ──────────────────────────────

    fn assert_ends_with_assistant_error(items: &[Item]) {
        let err = items_to_messages(items).unwrap_err();
        assert!(matches!(err, ModelError::Other(_)));
        assert!(
            err.to_string()
                .contains("would end with an assistant message"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn trailing_blank_user_after_assistant_is_error() {
        assert_ends_with_assistant_error(&[
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            user(vec![text("")]),
        ]);
    }

    #[test]
    fn trailing_blank_user_then_blank_assistant_is_error() {
        assert_ends_with_assistant_error(&[
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            user(vec![text("")]),
            assistant(vec![text("")]),
        ]);
    }

    #[test]
    fn trailing_blank_user_then_reasoning_assistant_is_error() {
        assert_ends_with_assistant_error(&[
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            user(vec![text("")]),
            assistant(vec![ContentPart::Reasoning {
                text: "think".to_owned(),
            }]),
        ]);
    }

    #[test]
    fn system_after_dropped_user_keeps_flag() {
        assert_ends_with_assistant_error(&[
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            user(vec![text("")]),
            system("s"),
        ]);
    }

    #[test]
    fn blank_user_then_kept_assistant_is_sent() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            user(vec![text("")]),
            assistant(vec![text("b")]),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tx("a"), tx("b")]),
            ])
        );
    }

    #[test]
    fn trailing_blank_user_after_tool_result_is_sent() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            call_item("t1"),
            res("t1"),
            user(vec![text("")]),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tx("a"), tu("t1")]),
                msg("user", vec![tr("t1")]),
            ])
        );
    }

    #[test]
    fn caller_prefill_is_sent() {
        let items = vec![user(vec![text("q")]), assistant(vec![text("a")])];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([msg("user", vec![tx("q")]), msg("assistant", vec![tx("a")])])
        );
    }

    #[test]
    fn caller_prefill_keeps_trailing_whitespace() {
        let items = vec![user(vec![text("q")]), assistant(vec![text("Sure.\n")])];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([
                msg("user", vec![tx("q")]),
                msg("assistant", vec![tx("Sure.\n")])
            ])
        );
    }

    #[test]
    fn trailing_blank_assistant_without_dropped_user_is_sent() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            assistant(vec![text("")]),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([msg("user", vec![tx("q")]), msg("assistant", vec![tx("a")])])
        );
    }

    #[test]
    fn trailing_reasoning_assistant_without_dropped_user_is_sent() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![text("a")]),
            assistant(vec![ContentPart::Reasoning {
                text: "think".to_owned(),
            }]),
        ];
        assert_eq!(
            wire(&items).unwrap()["messages"],
            json!([msg("user", vec![tx("q")]), msg("assistant", vec![tx("a")])])
        );
    }

    #[test]
    fn trailing_empty_or_image_user_keeps_main_behavior() {
        let image = ContentPart::Image {
            source: paigasus_helikon_core::MediaSource::Url {
                url: "https://example.com/a.png".to_owned(),
            },
        };
        for last in [user(vec![]), user(vec![image])] {
            let items = vec![user(vec![text("q")]), assistant(vec![text("a")]), last];
            assert_eq!(
                wire(&items).unwrap()["messages"],
                json!([msg("user", vec![tx("q")]), msg("assistant", vec![tx("a")])])
            );
        }
    }

    #[test]
    fn blank_user_with_nested_tool_result_is_sent() {
        let items = vec![
            user(vec![text("q")]),
            assistant(vec![ContentPart::ToolUse {
                call_id: "t1".to_owned(),
                name: "ping".to_owned(),
                args: json!({}),
            }]),
            user(vec![
                ContentPart::ToolResult {
                    call_id: "t1".to_owned(),
                    content: vec![text("r1")],
                },
                text(""),
            ]),
        ];
        let w = wire(&items).unwrap();
        let msgs = w["messages"].as_array().unwrap();
        assert_eq!(msgs.last().unwrap(), &msg("user", vec![tr("t1")]));
    }

    #[test]
    fn provider_data_dropped_without_warning() {
        // This crate has no tracing capture helper, so the test asserts on
        // the output only: the request equals the one without the parts.
        let pd = || ContentPart::ProviderData {
            provider: "gemini".to_owned(),
            call_id: None,
            data: json!({"sig": "SIG_A"}),
        };
        let with = vec![
            user(vec![text("q"), pd()]),
            assistant(vec![pd()]),
            assistant(vec![text("a"), pd()]),
        ];
        let without = vec![user(vec![text("q")]), assistant(vec![text("a")])];
        let out = wire(&with).unwrap();
        assert_eq!(out, wire(&without).unwrap());
        assert!(!out.to_string().contains("SIG_A"));
    }

    // ── split_plan (SMA-854) ──────────────────────────────────────────────

    #[test]
    fn split_plan_cuts_by_the_byte_counts() {
        let plan = split_plan("A{}B", &[(0, 3), (2, 1)], &[1], &[1]).unwrap();
        assert_eq!(plan, vec![(0, 0..3), (2, 3..4)]);
    }

    #[test]
    fn split_plan_refuses_indexes_that_do_not_increase() {
        assert_eq!(
            split_plan("AB", &[(2, 1), (1, 1)], &[], &[]),
            Err(SplitRefusal::NotIncreasing)
        );
    }

    #[test]
    fn split_plan_refuses_a_text_index_that_is_a_block_index() {
        assert_eq!(
            split_plan("AB", &[(0, 1), (1, 1)], &[1], &[1]),
            Err(SplitRefusal::IndexCollision)
        );
    }

    #[test]
    fn split_plan_refuses_a_byte_sum_that_differs() {
        assert_eq!(
            split_plan("A{}B", &[(0, 2), (2, 1)], &[1], &[1]),
            Err(SplitRefusal::SumMismatch)
        );
    }

    #[test]
    fn split_plan_refuses_a_cut_inside_a_char() {
        assert_eq!(
            split_plan("\u{e4}", &[(0, 1), (2, 1)], &[1], &[1]),
            Err(SplitRefusal::NotCharBoundary)
        );
    }

    #[test]
    fn split_plan_merges_a_blank_piece_into_the_next_piece() {
        // Text "A" (0), block (1), "\n\n" (2), "B" (3), toolUse (4).
        let plan = split_plan("A\n\nB", &[(0, 1), (2, 2), (3, 1)], &[1, 4], &[1]).unwrap();
        assert_eq!(plan, vec![(0, 0..1), (3, 1..4)]);
    }

    #[test]
    fn split_plan_merges_a_blank_piece_into_the_previous_piece() {
        // Text "A" (0), block (1), "B" (2), " " (3), toolUse (4).
        let plan = split_plan("AB ", &[(0, 1), (2, 1), (3, 1)], &[1, 4], &[1]).unwrap();
        assert_eq!(plan, vec![(0, 0..1), (2, 1..3)]);
    }

    #[test]
    fn split_plan_merges_across_a_tool_use_index() {
        // Text "A" (0), toolUse (1), " " (2), block (3), "B" (4).
        let plan = split_plan("A B", &[(0, 1), (2, 1), (4, 1)], &[1, 3], &[3]).unwrap();
        assert_eq!(plan, vec![(0, 0..2), (4, 2..3)]);
    }

    #[test]
    fn split_plan_merges_several_blank_pieces() {
        // " " (0), "" (2), "A" (3), block (4), "B" (5), "\n" (6).
        let plan = split_plan(
            " AB\n",
            &[(0, 1), (2, 0), (3, 1), (5, 1), (6, 1)],
            &[4],
            &[4],
        )
        .unwrap();
        assert_eq!(plan, vec![(3, 0..2), (5, 2..4)]);
    }

    #[test]
    fn split_plan_skips_a_zero_byte_position() {
        assert_eq!(
            split_plan("Hi", &[(0, 0), (2, 2)], &[1], &[1]),
            Ok(vec![(2, 0..2)])
        );
    }

    #[test]
    fn split_plan_refuses_a_blank_piece() {
        assert_eq!(
            split_plan("Hi\n\n", &[(0, 2), (2, 2)], &[1], &[1]),
            Err(SplitRefusal::BlankPiece)
        );
        // A blank piece between a block and a toolUse, with no later text.
        assert_eq!(
            split_plan("A ", &[(0, 1), (2, 1)], &[1, 3], &[1]),
            Err(SplitRefusal::BlankPiece)
        );
        // Only blank pieces.
        assert_eq!(
            split_plan("  ", &[(0, 1), (2, 1)], &[1], &[1]),
            Err(SplitRefusal::BlankPiece)
        );
    }
}
