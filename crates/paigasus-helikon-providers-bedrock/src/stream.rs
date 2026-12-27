//! `StreamTranslator` — Bedrock `ConverseStreamOutput` events → `ModelEvent`.
//!
//! ## Usage / Finish ordering
//!
//! The Bedrock Converse API emits events in this order:
//!
//! ```text
//! MessageStart
//! ContentBlockStart | ContentBlockDelta | ContentBlockStop  (interleaved)
//! MessageStop         ← stop_reason lives here
//! Metadata            ← usage lives here (AFTER MessageStop)
//! ```
//!
//! Per the `paigasus_helikon_core::Model::invoke` ordering contract,
//! `ModelEvent::Finish` is terminal and `ModelEvent::Usage` may appear
//! anywhere in the stream — most providers emit one immediately before
//! `Finish`. Because Bedrock emits `Metadata` (where usage lives) **after**
//! `MessageStop` (where the stop reason lives), this translator buffers the
//! stop reason when `MessageStop` arrives and emits nothing until `Metadata`
//! arrives. At that point it emits `Usage`, then any safety-net
//! `ToolCallDelta`s for tool blocks that never got a name, when the terminal
//! is `Finish(ToolCalls)`, then `Finish`.
//! The core contract allows `Usage` anywhere and only requires `Finish` to be
//! terminal, so the deltas between `Usage` and `Finish` are valid.
//! A closed synthesized block with blank input, in a turn with no other
//! text and no real tool call, gives the text `{}` directly before `Finish(Stop)`.
//! This applies only when the stop reason is `ToolUse` or `EndTurn`.
//! A `StopSequence` gives no `{}` (SMA-865).
//!
//! If (contrary to the typical wire order) `Metadata` arrives **before**
//! `MessageStop`, `Usage` is emitted immediately on `Metadata` and `Finish`
//! is emitted immediately on `MessageStop`, which also satisfies the contract.
//!
//! After the terminal event (`Finish` or an `Err`) the translator gives no
//! item. The one exception is a `Usage` from a `Metadata` event that follows an
//! `Err`, because the core contract lets `Usage` follow an `Err`.

use std::collections::{HashMap, HashSet};

use aws_sdk_bedrockruntime::types::{
    ContentBlockDelta, ContentBlockStart, ConverseStreamOutput, ReasoningContentBlockDelta,
    StopReason, TokenUsage,
};
use paigasus_helikon_core::{FinishReason, ModelError, ModelEvent};

use crate::provider_data::{BedrockData, ReasoningBlock};
use crate::translate::tool_names::NameRestore;
use crate::translate::tools::SYNTHESIZED_TOOL_NAME;

// ── internal block state ──────────────────────────────────────────────────────

/// Per-content-block state keyed by `content_block_index`.
///
/// Reasoning content blocks are identified purely by the
/// `ContentBlockDelta::ReasoningContent` delta variant; no separate block-state
/// entry is needed for them.
#[derive(Debug)]
enum BlockState {
    Text,
    ToolUse {
        call_id: String,
        name: String,
        /// `true` after the first `ToolCallDelta` has been emitted (name
        /// appears only in that first delta; subsequent deltas set it to
        /// `None`).
        name_emitted: bool,
        /// `true` for the structured-output anchor block. It never emits a
        /// `ToolCallDelta`; its input is remapped to `TokenDelta`s.
        synthesized: bool,
        /// The held input of a tool with an argument-name map (Nova 1).
        /// `None` when the input goes out at once.
        held: Option<Held>,
    },
}

/// The input of one tool block that waits for its argument-name restore.
#[derive(Debug, Default)]
struct Held {
    /// The input deltas, joined.
    buf: String,
    /// `true` after the first input delta, also an empty one.
    got_delta: bool,
    /// `true` after the input went out. A later delta then goes out at once.
    flushed: bool,
}

/// The parts of one reasoning block, gathered from its deltas.
#[derive(Debug, Default)]
struct ReasoningState {
    text: String,
    signature: String,
    redacted: Vec<u8>,
    /// A `Text` or `Signature` delta came, also an empty one.
    saw_text: bool,
    /// A `RedactedContent` delta came.
    saw_redacted: bool,
}

// ── public translator ─────────────────────────────────────────────────────────

/// The rules of a translator, for the wiring test in `model.rs`.
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TranslatorRules {
    /// The `synthesizing` rule.
    pub(crate) synthesizing: bool,
    /// The `anchor_tool_choice_none` rule.
    pub(crate) anchor_tool_choice_none: bool,
    /// The `forbid_tool_calls` rule.
    pub(crate) forbid_tool_calls: bool,
    /// The `keep_reasoning` rule.
    pub(crate) keep_reasoning: bool,
}

/// State machine that maps Bedrock `ConverseStreamOutput` events to
/// `paigasus_helikon_core::ModelEvent`s.
///
/// Call [`StreamTranslator::consume`] once per SDK event.  The translator is
/// pure (no I/O) and is intended to be driven from an `async_stream!` wrapper
/// that feeds it chunks from `converse_stream`.
///
/// ## Synthesizing mode
///
/// When `synthesizing = true` the model was asked to fill a JSON schema via a
/// forced-tool call (`paigasus_structured_output`).  In that mode the
/// synthesized tool's input deltas are re-emitted as `TokenDelta`s and the
/// terminal `tool_use` stop reason is rewritten to `Stop`.  In this mode
/// `end_turn` also stays `Stop`, and a real tool call then reaches the core.
/// On a finalizing turn, the core sends one repair turn.  If a *real* tool
/// fires alongside the synthesized one, `ModelError::Other` is returned
/// (protocol violation).
/// A closed synthesized block with blank input, in a turn with no other text
/// and no real tool call, gives the text `{}` directly before `Finish(Stop)`.
/// This applies only when the stop reason is `ToolUse` or `EndTurn`. A
/// `StopSequence` gives no `{}` (SMA-865).
///
/// ## Anchor with tool_choice none
///
/// The native `JsonSchema` anchor request sets `tool_choice: none`, so a tool
/// call from the model is a protocol violation (SMA-847). The translator then
/// emits no `ToolCallDelta` and no text from the call, and drops text that
/// comes after the call. The turn ends with
/// `Finish(MalformedOutput("tool_use of '<name>' under tool_choice none"))`
/// after `Usage`, and this rule wins over the `forbid_tool_calls` rule.
/// Reasoning deltas after the call still go out, because they are
/// display-only.
///
/// ## Placeholder call
///
/// A request with tool blocks in the history and only typed tools gets a
/// placeholder tool with the name `paigasus_structured_output`. The model must
/// not call it (SMA-960). A tool call is a placeholder call when its name,
/// after the name restore, is that name. The anchor rule, the synthesizing
/// mode and the `forbid_tool_calls` rule come before this rule. A call to the
/// name is a placeholder call also when the request sent no placeholder.
///
/// The translator emits no `ToolCallDelta` for a placeholder call. It drops
/// text and tool calls that start after it. Output that went out before it
/// stays out, and an earlier tool block keeps its later deltas. Reasoning
/// deltas and reasoning records still go out. The turn ends with
/// `Finish(MalformedOutput("tool_use of the placeholder
/// 'paigasus_structured_output'"))` after `Usage`, for every stop reason.
/// At that `Finish`, the translator drops a tool block that sent no name yet,
/// and it drops held Nova input.
///
/// ## After the terminal event
///
/// This translator follows the core `Model::invoke` contract: nothing follows
/// `Finish`, and after an `Err` only `Usage` may follow. This differs on
/// purpose from the Anthropic translator, which drops `Usage` after its `Err`
/// too and does not guard content deltas. A change to match Anthropic needs a
/// new decision.
///
/// A [`NameRestore`] map turns a tool name that Nova 1 returned without its
/// leading underscores back into the declared name. It also turns the
/// top-level argument names back into the declared names. A call to a tool
/// with such a map, and structured output with such a map, then arrives as
/// one delta at the block stop and not as one delta per input chunk.
#[derive(Debug, Default)]
pub struct StreamTranslator {
    /// `content_block_index` → per-block state.
    blocks: HashMap<i32, BlockState>,
    /// Whether we are in structured-output synthesis mode.
    synthesizing: bool,
    /// Whether the request set `tool_choice` to `None`. A tool call is then an error.
    forbid_tool_calls: bool,
    /// Whether the request was the native `JsonSchema` anchor request with
    /// `tool_choice: none`. A tool call then ends the turn as `MalformedOutput`.
    anchor_tool_choice_none: bool,
    /// The full raw reason of `MalformedOutput`. The anchor rule or the
    /// placeholder rule sets it at the first tool call that breaks the rule.
    violation: Option<String>,
    /// Whether the translator logged the first text delta that it dropped
    /// after a violation.
    violation_text_drop_logged: bool,
    /// Maps a returned tool name back to the declared name.
    tool_names: NameRestore,
    /// `true` once a refused tool call produced its error.
    refused_tool_call: bool,
    /// The content-block index of the synthesized tool's block (if any).
    synthesized_block_index: Option<i32>,
    /// The most recent synthesized block got its block stop before the
    /// terminal event. A new synthesized block resets it to `false`.
    synthesized_closed: bool,
    /// A `TokenDelta` with non-blank text has been sent.
    text_sent: bool,
    /// `true` if at least one *real* (non-synthesized) tool block started.
    real_tool_fired: bool,
    /// The name of the first real tool block that started (if any).
    first_real_tool_name: Option<String>,
    /// Buffered stop reason from `MessageStop`; held until `Metadata` arrives
    /// so that `Usage` can be emitted first.
    pending_stop_reason: Option<StopReason>,
    /// `true` once a `Metadata` event has been processed.
    metadata_seen: bool,
    /// `true` once a terminal event (`Finish` or an `Err`) was produced.
    terminal_emitted: bool,
    /// `true` once `Finish` was produced. It stays `false` after an `Err`,
    /// so a later `Metadata` can still give its `Usage`.
    finish_emitted: bool,
    /// Whether to write `ProviderData` events for the round trip (Claude family).
    keep_reasoning: bool,
    /// `content_block_index` → reasoning block under construction.
    reasoning: HashMap<i32, ReasoningState>,
    /// `content_block_index` → UTF-8 bytes of the text block.
    text_bytes: HashMap<i32, u64>,
    /// Indexes of `toolUse` blocks that already have a position record.
    positioned: HashSet<i32>,
    /// Position records that wait for the first reasoning `block` record.
    waiting: Vec<ModelEvent>,
    /// `true` once a reasoning `block` record went out.
    block_emitted: bool,
}

impl StreamTranslator {
    /// Create a new translator.
    ///
    /// Set `synthesizing` to `true` when the request was built with
    /// structured-output synthesis (forced `paigasus_structured_output`
    /// tool call).
    pub fn new(synthesizing: bool) -> Self {
        Self {
            synthesizing,
            ..Default::default()
        }
    }

    /// Tell the translator that the request set `tool_choice` to `None`.
    /// A tool call from the model then becomes an error.
    pub(crate) fn forbid_tool_calls(mut self, forbid: bool) -> Self {
        self.forbid_tool_calls = forbid;
        self
    }

    /// Tell the translator that the request was the native `JsonSchema`
    /// anchor request with `tool_choice: none`. A tool call is then a
    /// protocol violation, and the turn ends with `MalformedOutput`.
    pub(crate) fn anchor_tool_choice_none(mut self, on: bool) -> Self {
        self.anchor_tool_choice_none = on;
        self
    }

    /// Return the rules that the builder methods set.
    #[cfg(test)]
    pub(crate) fn rules(&self) -> TranslatorRules {
        TranslatorRules {
            synthesizing: self.synthesizing,
            anchor_tool_choice_none: self.anchor_tool_choice_none,
            forbid_tool_calls: self.forbid_tool_calls,
            keep_reasoning: self.keep_reasoning,
        }
    }

    /// Tell the translator to keep the reasoning blocks of the response as
    /// `ProviderData` events. Only the Claude family needs this.
    pub(crate) fn keep_reasoning(mut self, keep: bool) -> Self {
        self.keep_reasoning = keep;
        self
    }

    /// Give the translator the map from returned tool names to declared names.
    /// Nova 1 returns some names without their leading underscores.
    pub(crate) fn tool_names(mut self, map: NameRestore) -> Self {
        self.tool_names = map;
        self
    }

    /// Consume one `ConverseStreamOutput` event and return zero or more
    /// `ModelEvent`s (or `ModelError`s) produced by it.
    ///
    /// One gate at the top handles every event that follows the terminal
    /// event. After an `Err`, a `Metadata` event gives only its `Usage`. After
    /// `Finish`, and for every other event after an `Err`, the gate gives no
    /// item.
    pub fn consume(&mut self, ev: ConverseStreamOutput) -> Vec<Result<ModelEvent, ModelError>> {
        debug_assert!(!self.finish_emitted || self.terminal_emitted);
        let mut out: Vec<Result<ModelEvent, ModelError>> = Vec::new();

        if self.terminal_emitted {
            match &ev {
                ConverseStreamOutput::Metadata(e) if !self.finish_emitted => {
                    // After an `Err` only `Usage` may follow. Leave
                    // `pending_stop_reason` alone.
                    if let Some(usage) = e.usage() {
                        out.push(Ok(Self::usage_event(usage)));
                    }
                }
                ConverseStreamOutput::Metadata(e) => {
                    tracing::debug!(
                        target: "paigasus::bedrock::stream",
                        input_tokens = e.usage().map(|u| u.input_tokens()),
                        output_tokens = e.usage().map(|u| u.output_tokens()),
                        "metadata after Finish; usage dropped",
                    );
                }
                ConverseStreamOutput::MessageStop(e) => {
                    if self.refused_tool_call {
                        tracing::debug!(
                            target: "paigasus::bedrock::stream",
                            stop_reason = e.stop_reason().as_str(),
                            "stop after a refused tool call",
                        );
                    } else {
                        tracing::debug!(
                            target: "paigasus::bedrock::stream",
                            stop_reason = e.stop_reason().as_str(),
                            "message stop after the terminal event",
                        );
                    }
                }
                ConverseStreamOutput::ContentBlockStart(e) => {
                    if self.refused_tool_call {
                        tracing::debug!(
                            target: "paigasus::bedrock::stream",
                            index = e.content_block_index(),
                            "content block start after a refused tool call",
                        );
                    } else {
                        tracing::debug!(
                            target: "paigasus::bedrock::stream",
                            index = e.content_block_index(),
                            "content block start after the terminal event",
                        );
                    }
                }
                _ => {}
            }
            return out;
        }

        match ev {
            // ── events that produce no output ─────────────────────────────────
            ConverseStreamOutput::MessageStart(_) => {}

            // ── content block stop ────────────────────────────────────────────
            ConverseStreamOutput::ContentBlockStop(e) => {
                let idx = e.content_block_index();
                if Some(idx) == self.synthesized_block_index {
                    self.synthesized_closed = true;
                }
                if self.is_held(idx) {
                    if let Some(event) = self.flush_held(idx) {
                        out.push(Ok(event));
                    }
                } else if let Some(event) = self.emit_unnamed(idx) {
                    if let ModelEvent::ToolCallDelta { call_id, .. } = &event {
                        tracing::debug!(
                            target: "paigasus::bedrock::stream",
                            index = idx,
                            %call_id,
                            "toolUse block closed with no input delta; emitting its name",
                        );
                    }
                    out.push(Ok(event));
                }
                if self.keep_reasoning {
                    self.close_block(idx, &mut out);
                }
            }

            // ── content block start ───────────────────────────────────────────
            ConverseStreamOutput::ContentBlockStart(e) => {
                let idx = e.content_block_index();
                match e.start() {
                    Some(ContentBlockStart::ToolUse(tu)) => {
                        let call_id = tu.tool_use_id().to_owned();
                        let mut name = tu.name().to_owned();

                        if self.violation.is_some() {
                            // Drop the call. Remove the old entry of a reused
                            // index, so its input does not go out under the
                            // call ID of an earlier block.
                            self.blocks.remove(&idx);
                            return out;
                        }

                        if self.anchor_tool_choice_none {
                            // Record no block: its deltas and its block stop
                            // then emit nothing. `finish_events` ends the turn.
                            tracing::debug!(
                                target: "paigasus::bedrock::stream",
                                tool = %name,
                                "tool call under tool_choice none on the native anchor request; the turn ends as MalformedOutput",
                            );
                            self.blocks.remove(&idx);
                            self.violation =
                                Some(format!("tool_use of '{name}' under tool_choice none"));
                            return out;
                        }

                        let synthesized = self.synthesizing && name == SYNTHESIZED_TOOL_NAME;
                        if !synthesized {
                            if let Some(declared) = self.tool_names.restore_tool(&name) {
                                tracing::debug!(
                                    target: "paigasus::bedrock::stream",
                                    returned = %name,
                                    declared = %declared,
                                    "restored a tool name that the model returned without its leading underscores",
                                );
                                name = declared.to_owned();
                            }
                        }
                        if synthesized {
                            self.synthesized_block_index = Some(idx);
                            self.synthesized_closed = false;
                        } else if self.forbid_tool_calls {
                            // Record no block: its deltas then emit nothing.
                            // The terminal gate in `consume()` drops a later
                            // refused block, so the error is emitted once per
                            // stream. The `!self.refused_tool_call` check
                            // stays as defence in depth.
                            if !self.refused_tool_call {
                                self.refused_tool_call = true;
                                self.mark_terminal(false);
                                out.push(Err(ModelError::Other(anyhow::anyhow!(
                                    "the model called a tool, but tool_choice is None"
                                ))));
                            }
                            return out;
                        } else if name == SYNTHESIZED_TOOL_NAME {
                            // The call to the placeholder never reaches the
                            // core (SMA-960).
                            tracing::debug!(
                                target: "paigasus::bedrock::stream",
                                "call to the placeholder tool; the turn ends as MalformedOutput",
                            );
                            self.blocks.remove(&idx);
                            self.violation = Some(format!(
                                "tool_use of the placeholder '{SYNTHESIZED_TOOL_NAME}'"
                            ));
                            return out;
                        } else {
                            self.real_tool_fired = true;
                            if self.first_real_tool_name.is_none() {
                                self.first_real_tool_name = Some(name.clone());
                            }
                            // The name goes out with the first input delta,
                            // or at the block stop when no delta came
                            // (SMA-863). Nothing is emitted at the start, so
                            // the call_id→state map stays consistent.
                        }
                        let map_key = if synthesized {
                            SYNTHESIZED_TOOL_NAME
                        } else {
                            name.as_str()
                        };
                        let held = self.tool_names.args_for(map_key).map(|_| Held::default());
                        self.blocks.insert(
                            idx,
                            BlockState::ToolUse {
                                call_id,
                                name,
                                name_emitted: false,
                                synthesized,
                                held,
                            },
                        );
                    }
                    Some(ContentBlockStart::Image(_) | ContentBlockStart::ToolResult(_)) => {
                        // Not a tool we translate; record nothing.
                    }
                    Some(_) | None => {
                        // Text or unknown start: record as text block.
                        self.blocks.insert(idx, BlockState::Text);
                        if self.keep_reasoning {
                            self.text_bytes.entry(idx).or_insert(0);
                        }
                    }
                }
            }

            // ── content block delta ───────────────────────────────────────────
            ConverseStreamOutput::ContentBlockDelta(e) => {
                let idx = e.content_block_index();
                match e.delta() {
                    Some(ContentBlockDelta::Text(text)) => {
                        if self.violation.is_some() {
                            if !self.violation_text_drop_logged {
                                self.violation_text_drop_logged = true;
                                tracing::debug!(
                                    target: "paigasus::bedrock::stream",
                                    index = idx,
                                    "text after a tool call that ends the turn as MalformedOutput; dropped",
                                );
                            }
                            return out;
                        }
                        if !text.trim().is_empty() {
                            self.text_sent = true;
                        }
                        out.push(Ok(ModelEvent::TokenDelta { text: text.clone() }));
                        if self.keep_reasoning {
                            *self.text_bytes.entry(idx).or_insert(0) += text.len() as u64;
                        }
                    }
                    Some(ContentBlockDelta::ToolUse(tu_delta)) => {
                        let input = tu_delta.input().to_owned();
                        let is_synth = Some(idx) == self.synthesized_block_index;

                        if let Some(BlockState::ToolUse {
                            held: Some(held), ..
                        }) = self.blocks.get_mut(&idx)
                        {
                            if !held.flushed {
                                // Hold the input until the block stop.
                                held.buf.push_str(&input);
                                held.got_delta = true;
                                return out;
                            }
                        }
                        if is_synth {
                            // Remap synthesized tool input to TokenDelta.
                            if !input.trim().is_empty() {
                                self.text_sent = true;
                            }
                            out.push(Ok(ModelEvent::TokenDelta { text: input }));
                        } else if let Some(BlockState::ToolUse {
                            call_id,
                            name,
                            name_emitted,
                            ..
                        }) = self.blocks.get_mut(&idx)
                        {
                            let emit_name = if *name_emitted {
                                None
                            } else {
                                *name_emitted = true;
                                Some(name.clone())
                            };
                            out.push(Ok(ModelEvent::ToolCallDelta {
                                call_id: call_id.clone(),
                                name: emit_name,
                                args_delta: input,
                            }));
                        }
                        // If no block state (shouldn't happen for well-formed
                        // streams), silently drop rather than panic.
                    }
                    Some(ContentBlockDelta::ReasoningContent(rc)) => match rc {
                        ReasoningContentBlockDelta::Text(text) => {
                            out.push(Ok(ModelEvent::ReasoningDelta { text: text.clone() }));
                            if self.keep_reasoning {
                                let state = self.reasoning.entry(idx).or_default();
                                state.text.push_str(text);
                                state.saw_text = true;
                            }
                        }
                        ReasoningContentBlockDelta::Signature(sig) => {
                            if self.keep_reasoning {
                                let state = self.reasoning.entry(idx).or_default();
                                state.signature.push_str(sig);
                                state.saw_text = true;
                            } else {
                                tracing::debug!(
                                    target: "paigasus::bedrock::stream",
                                    "reasoning signature delta dropped (not the Claude family)",
                                );
                            }
                        }
                        ReasoningContentBlockDelta::RedactedContent(bytes) => {
                            if self.keep_reasoning {
                                let state = self.reasoning.entry(idx).or_default();
                                state.redacted.extend_from_slice(bytes.as_ref());
                                state.saw_redacted = true;
                            } else {
                                tracing::debug!(
                                    target: "paigasus::bedrock::stream",
                                    "reasoning redacted-content delta dropped (not the Claude family)",
                                );
                            }
                        }
                        _ => {
                            // Forward-compat: ignore unknown reasoning variants.
                        }
                    },
                    // Image, ToolResult, Citation, Unknown deltas — drop.
                    Some(_) | None => {}
                }
            }

            // ── message stop (stop_reason) ────────────────────────────────────
            ConverseStreamOutput::MessageStop(e) => {
                let stop_reason = e.stop_reason().clone();
                if self.metadata_seen {
                    // Metadata already arrived; emit Finish now.
                    out.extend(self.finish_events(stop_reason));
                } else {
                    // Buffer; Metadata will trigger Usage + Finish.
                    self.pending_stop_reason = Some(stop_reason);
                }
            }

            // ── metadata (usage) ──────────────────────────────────────────────
            ConverseStreamOutput::Metadata(e) => {
                self.metadata_seen = true;
                if let Some(usage) = e.usage() {
                    out.push(Ok(Self::usage_event(usage)));
                }
                // If a buffered stop reason is waiting, emit Finish now.
                if let Some(reason) = self.pending_stop_reason.take() {
                    out.extend(self.finish_events(reason));
                }
            }

            // Forward-compat catch-all: Unknown and any future enum variants
            // added by the SDK are silently ignored.
            _ => {}
        }

        out
    }

    /// Flush any buffered stop reason when the Bedrock stream ends normally
    /// (EOF) without having emitted a `Metadata` event.
    ///
    /// Returns the terminal `Finish` event (or a `ModelError::Other` for the
    /// both-tools-fired error condition) if a stop reason is still pending.
    /// Returns an empty `Vec` if the stream already emitted its terminal event
    /// through the normal `Metadata`→`Finish` path.
    ///
    /// It can also return safety-net `ToolCallDelta`s, ahead of the terminal
    /// event, that name a tool block left open when the stream ended. It
    /// returns an empty `Vec` after a refused tool call, and after any other
    /// terminal event.
    ///
    /// When no stop reason is pending and no terminal event went out, it
    /// returns the held input of the open blocks, and no terminal event.
    ///
    /// Returns `Result`s because the flush can fail: a both-tools or
    /// wrong-tool violation in synthesized-output mode gives `Err(Other)`.
    /// When an item is `Err`, it is the only item. The driver does not stop
    /// at an `Err`: it yields every item unless the stream is cancelled, so
    /// this keeps core's rule that only `Usage` follows an `Err`. (SMA-564.)
    ///
    /// **Call this only on the EOF path, not on the cancellation path.**
    /// Cancellation must end the stream without emitting `Finish`.
    pub(crate) fn finish(&mut self) -> Vec<Result<ModelEvent, ModelError>> {
        debug_assert!(!self.finish_emitted || self.terminal_emitted);
        if self.terminal_emitted {
            return Vec::new();
        }
        match self.pending_stop_reason.take() {
            Some(reason) => self.finish_events(reason),
            None => {
                // EOF with no `MessageStop`: send the held input, but no
                // `Finish`. The core then reports the missing finish event.
                let mut out = Vec::new();
                self.flush_all_held(&mut out);
                out
            }
        }
    }

    /// Gate a stream error against the terminal event.
    ///
    /// Returns `Some(e)` and marks the stream terminal when no terminal event
    /// was emitted yet. Returns `None` when one was, so the caller yields
    /// nothing after the terminal event. It never flushes a pending stop
    /// reason: only [`Self::finish`] does that, on the clean-EOF path.
    pub(crate) fn gate_stream_error(&mut self, e: ModelError) -> Option<ModelError> {
        debug_assert!(!self.finish_emitted || self.terminal_emitted);
        if self.terminal_emitted {
            let kind = error_kind(&e);
            tracing::debug!(
                target: "paigasus::bedrock::stream",
                kind,
                len = e.to_string().len(),
                "stream error after the terminal event",
            );
            return None;
        }
        self.mark_terminal(false);
        Some(e)
    }

    // ── private helpers ───────────────────────────────────────────────────────

    /// Record the terminal event. `finished` is `true` for `Finish` and `false`
    /// for an `Err`; only `Finish` sets `finish_emitted`.
    fn mark_terminal(&mut self, finished: bool) {
        self.terminal_emitted = true;
        if finished {
            self.finish_emitted = true;
        }
    }

    /// Build the `Usage` event of a Bedrock token-usage record.
    fn usage_event(usage: &TokenUsage) -> ModelEvent {
        // Bedrock `inputTokens` excludes cache reads and cache writes.
        // The core contract says `input_tokens` includes both.
        let uncached = usage.input_tokens().max(0) as u32;
        let read = usage.cache_read_input_tokens().map(|n| n.max(0) as u32);
        let write = usage.cache_write_input_tokens().map(|n| n.max(0) as u32);
        let input_tokens = uncached
            .saturating_add(read.unwrap_or(0))
            .saturating_add(write.unwrap_or(0));
        ModelEvent::Usage {
            input_tokens,
            output_tokens: usage.output_tokens().max(0) as u32,
            cached_input_tokens: read,
            cache_creation_input_tokens: write,
            reasoning_tokens: None,
        }
    }

    /// Handle a content-block stop for the round trip: write the reasoning
    /// block, the text position and the tool-use position of block `idx`.
    ///
    /// A position record waits in `waiting` until the first reasoning `block`
    /// record went out, so that no position record comes before it.
    fn close_block(&mut self, idx: i32, out: &mut Vec<Result<ModelEvent, ModelError>>) {
        let Ok(index) = u32::try_from(idx) else {
            tracing::debug!(
                target: "paigasus::bedrock::stream",
                index = idx,
                "negative content block index; nothing recorded",
            );
            return;
        };
        if let Some(state) = self.reasoning.remove(&idx) {
            if state.saw_text && state.saw_redacted {
                tracing::debug!(
                    target: "paigasus::bedrock::stream",
                    index = idx,
                    "reasoning block with text and redacted parts; not kept",
                );
            } else {
                let block = if state.saw_redacted {
                    ReasoningBlock::redacted(&state.redacted)
                } else {
                    ReasoningBlock::ReasoningText {
                        text: state.text,
                        signature: state.signature,
                    }
                };
                if block.is_valid() {
                    out.push(Ok(BedrockData::Block { index, block }.into_event(None)));
                    self.block_emitted = true;
                    out.extend(self.waiting.drain(..).map(Ok));
                } else {
                    tracing::debug!(
                        target: "paigasus::bedrock::stream",
                        index = idx,
                        block_type = block.type_name(),
                        "reasoning block is not valid; not kept",
                    );
                }
            }
        }
        if let Some(bytes) = self.text_bytes.remove(&idx) {
            self.record(BedrockData::Text { index, bytes }.into_event(None), out);
        }
        let call_id = match self.blocks.get(&idx) {
            Some(BlockState::ToolUse {
                call_id,
                name_emitted: true,
                synthesized: false,
                ..
            }) => Some(call_id.clone()),
            _ => None,
        };
        if let Some(call_id) = call_id {
            if self.positioned.insert(idx) {
                self.record(
                    BedrockData::ToolUse { index }.into_event(Some(call_id)),
                    out,
                );
            }
        }
    }

    /// Push a position record, or hold it until a reasoning `block` went out.
    fn record(&mut self, event: ModelEvent, out: &mut Vec<Result<ModelEvent, ModelError>>) {
        if self.block_emitted {
            out.push(Ok(event));
        } else {
            self.waiting.push(event);
        }
    }

    /// Build the zero-delta `ToolCallDelta` for the tool block at `idx`.
    ///
    /// Returns `Some` only when the block is a non-synthesized `ToolUse` whose
    /// name has not gone out yet, and then sets `name_emitted`. The block stays
    /// in the map so a late delta still finds it.
    fn emit_unnamed(&mut self, idx: i32) -> Option<ModelEvent> {
        match self.blocks.get_mut(&idx) {
            Some(BlockState::ToolUse {
                call_id,
                name,
                name_emitted,
                synthesized,
                ..
            }) if !*name_emitted && !*synthesized => {
                *name_emitted = true;
                Some(ModelEvent::ToolCallDelta {
                    call_id: call_id.clone(),
                    name: Some(name.clone()),
                    args_delta: String::new(),
                })
            }
            _ => None,
        }
    }

    /// Return `true` when the tool block at `idx` holds its input.
    fn is_held(&self, idx: i32) -> bool {
        matches!(
            self.blocks.get(&idx),
            Some(BlockState::ToolUse { held: Some(_), .. })
        )
    }

    /// Send the held input of the tool block at `idx` and mark it flushed.
    ///
    /// For a real block it returns one `ToolCallDelta` with the name (if not
    /// sent yet) and the restored input, or the original input when no key
    /// changed. An empty input gives the name with empty args. For a
    /// synthesized block it returns one `TokenDelta`, or nothing when the
    /// input is empty. An empty input can still give `{}` at the terminal
    /// event (SMA-865). It returns nothing for a block that is not held or is
    /// already flushed.
    fn flush_held(&mut self, idx: i32) -> Option<ModelEvent> {
        let Some(BlockState::ToolUse {
            call_id,
            name,
            name_emitted,
            synthesized,
            held: Some(held),
        }) = self.blocks.get_mut(&idx)
        else {
            return None;
        };
        if held.flushed {
            return None;
        }
        held.flushed = true;
        let buf = std::mem::take(&mut held.buf);
        let map_key = if *synthesized {
            SYNTHESIZED_TOOL_NAME
        } else {
            name.as_str()
        };
        let restored = self
            .tool_names
            .args_for(map_key)
            .and_then(|map| map.restore(&buf));
        if restored.is_some() {
            tracing::debug!(
                target: "paigasus::bedrock::stream",
                tool = %map_key,
                "restored top-level argument names that the model returned without their leading underscores",
            );
        }
        let text = restored.unwrap_or(buf);
        if *synthesized {
            if !text.trim().is_empty() {
                self.text_sent = true;
            }
            return (!text.is_empty()).then_some(ModelEvent::TokenDelta { text });
        }
        let emit_name = if *name_emitted {
            None
        } else {
            *name_emitted = true;
            Some(name.clone())
        };
        Some(ModelEvent::ToolCallDelta {
            call_id: call_id.clone(),
            name: emit_name,
            args_delta: text,
        })
    }

    /// Send the held input of each open block that got at least one delta,
    /// in index order.
    fn flush_all_held(&mut self, out: &mut Vec<Result<ModelEvent, ModelError>>) {
        let mut open: Vec<i32> = self
            .blocks
            .iter()
            .filter_map(|(idx, block)| match block {
                BlockState::ToolUse {
                    held:
                        Some(Held {
                            got_delta: true,
                            flushed: false,
                            ..
                        }),
                    ..
                } => Some(*idx),
                _ => None,
            })
            .collect();
        open.sort_unstable();
        for idx in open {
            if let Some(event) = self.flush_held(idx) {
                out.push(Ok(event));
            }
        }
    }

    /// Translate a `StopReason` into the terminal event(s).
    ///
    /// Returns a single `Ok(Finish{..})` in normal cases, or a single
    /// `Err(ModelError::Other)` when both a real and the synthesized tool
    /// fired in synthesis mode. `Finish(ToolCalls)` also comes from `end_turn`
    /// after a real tool block outside synthesis (SMA-878). When the terminal
    /// is `Finish(ToolCalls)`, it first returns one zero-delta `ToolCallDelta`
    /// for each tool block that has no name sent (the safety net), in index
    /// order. Before any `Finish`, it first sends the held input of each open
    /// block that got a delta, in index order. It calls `mark_terminal` when
    /// it returns a non-empty `Vec`. A closed synthesized block with blank
    /// input, in a turn with no other text and no real tool call, and a
    /// `Finish(Stop)` from
    /// `tool_use` or `end_turn`, gives `TokenDelta("{}")` directly before
    /// `Finish` (SMA-865). A tool call under the anchor rule (SMA-847) or a
    /// call to the placeholder (SMA-960) gives only `Finish(MalformedOutput)`,
    /// for every stop reason.
    fn finish_events(&mut self, reason: StopReason) -> Vec<Result<ModelEvent, ModelError>> {
        // A refused tool call already ended the stream with an error. As on the
        // both-tools-fired path, the error replaces the terminal `Finish`.
        // Unreachable today: both callers are gated on `terminal_emitted`.
        // Kept as defence in depth (SMA-866).
        if self.refused_tool_call {
            return Vec::new();
        }
        // A violation ends the turn as `MalformedOutput` for every stop
        // reason. No safety net, no held input and no `{}` (SMA-847, SMA-960).
        if let Some(raw) = &self.violation {
            let finish = ModelEvent::Finish {
                reason: FinishReason::MalformedOutput(raw.clone()),
            };
            self.mark_terminal(true);
            return vec![Ok(finish)];
        }
        let raw_reason = reason.as_str().to_owned();
        let braces_reason = matches!(reason, StopReason::ToolUse | StopReason::EndTurn);
        // Devstral 2 ends a forced tool call with `end_turn` (SMA-878). Outside
        // synthesis, `end_turn` after a real tool block takes the `tool_use`
        // result. `stop_sequence` stays `Stop`: it may cut a block open.
        let end_turn_after_tool =
            reason == StopReason::EndTurn && !self.synthesizing && self.real_tool_fired;
        if end_turn_after_tool {
            tracing::debug!(
                target: "paigasus::bedrock::stream",
                stop_reason = reason.as_str(),
                "stop after a real tool block; reporting tool_calls (SMA-878)",
            );
        }
        let finish = match reason {
            StopReason::EndTurn | StopReason::StopSequence if !end_turn_after_tool => {
                Ok(ModelEvent::Finish {
                    reason: FinishReason::Stop,
                })
            }
            StopReason::EndTurn | StopReason::ToolUse => {
                if self.synthesizing {
                    if self.real_tool_fired {
                        // Protocol violation. Without a synthesized block, the
                        // model called a different tool (SMA-876).
                        let msg = match (&self.first_real_tool_name, self.synthesized_block_index) {
                            (Some(name), None) => format!(
                                "bedrock stream: structured-output synthesis: the model \
                                 called tool '{name}' instead of the structured-output \
                                 tool '{SYNTHESIZED_TOOL_NAME}'"
                            ),
                            _ => format!(
                                "bedrock stream: structured-output synthesis: model fired \
                                 both a real tool and the synthesized output tool \
                                 '{SYNTHESIZED_TOOL_NAME}'"
                            ),
                        };
                        Err(ModelError::Other(anyhow::anyhow!(msg)))
                    } else {
                        // Only synthesized tool fired — rewrite to Stop.
                        Ok(ModelEvent::Finish {
                            reason: FinishReason::Stop,
                        })
                    }
                } else {
                    Ok(ModelEvent::Finish {
                        reason: FinishReason::ToolCalls,
                    })
                }
            }
            // The context window limit cuts the output like `max_tokens`
            // (SMA-864).
            StopReason::MaxTokens | StopReason::ModelContextWindowExceeded => {
                Ok(ModelEvent::Finish {
                    reason: FinishReason::Length,
                })
            }
            StopReason::GuardrailIntervened | StopReason::ContentFiltered => {
                Ok(ModelEvent::Finish {
                    reason: FinishReason::ContentFilter,
                })
            }
            // The model ended the turn with output that is not valid. Keep the
            // raw value. SMA-870, spec section 6.
            StopReason::MalformedToolUse | StopReason::MalformedModelOutput => {
                Ok(ModelEvent::Finish {
                    reason: FinishReason::MalformedOutput(reason.as_str().to_owned()),
                })
            }
            other => Ok(ModelEvent::Finish {
                reason: FinishReason::Other(other.as_str().to_owned()),
            }),
        };
        let mut out = Vec::new();
        if !self.reasoning.is_empty() {
            let mut indexes: Vec<i32> = self.reasoning.keys().copied().collect();
            indexes.sort_unstable();
            tracing::debug!(
                target: "paigasus::bedrock::stream",
                count = indexes.len(),
                ?indexes,
                "reasoning block with no stop; not kept",
            );
        }
        // A held block that never got its block stop still has its input.
        // Send it before any `Finish`. An error terminal drops it.
        if finish.is_ok() {
            self.flush_all_held(&mut out);
        }
        // Safety net: a tool block that never got its block stop still has no
        // name on the wire. Name it before the terminal `Finish(ToolCalls)`.
        if matches!(
            &finish,
            Ok(ModelEvent::Finish {
                reason: FinishReason::ToolCalls
            })
        ) {
            let mut unnamed: Vec<i32> = self
                .blocks
                .iter()
                .filter_map(|(idx, block)| match block {
                    BlockState::ToolUse {
                        name_emitted: false,
                        synthesized: false,
                        ..
                    } => Some(*idx),
                    _ => None,
                })
                .collect();
            unnamed.sort_unstable();
            for idx in unnamed {
                if let Some(delta) = self.emit_unnamed(idx) {
                    if let ModelEvent::ToolCallDelta { call_id, .. } = &delta {
                        tracing::warn!(
                            target: "paigasus::bedrock::stream",
                            index = idx,
                            %call_id,
                            stop_reason = %raw_reason,
                            "terminal stop with an unclosed tool block that sent no name; emitting its name",
                        );
                    }
                    out.push(Ok(delta));
                }
            }
            // A real tool call that never got its block stop still needs its
            // position record. It goes out once, after its name.
            if self.keep_reasoning {
                let mut open: Vec<(i32, String)> = self
                    .blocks
                    .iter()
                    .filter_map(|(idx, block)| match block {
                        BlockState::ToolUse {
                            call_id,
                            name_emitted: true,
                            synthesized: false,
                            ..
                        } if !self.positioned.contains(idx) => Some((*idx, call_id.clone())),
                        _ => None,
                    })
                    .collect();
                open.sort_unstable();
                for (idx, call_id) in open {
                    let Ok(index) = u32::try_from(idx) else {
                        continue;
                    };
                    self.positioned.insert(idx);
                    self.record(
                        BedrockData::ToolUse { index }.into_event(Some(call_id)),
                        &mut out,
                    );
                }
            }
        }
        if self.synthesized_closed
            && !self.text_sent
            && !self.real_tool_fired
            && braces_reason
            && matches!(
                finish,
                Ok(ModelEvent::Finish {
                    reason: FinishReason::Stop
                })
            )
        {
            tracing::debug!(
                target: "paigasus::bedrock::stream",
                "synthesized block closed with blank input; emitting {{}} (SMA-865)",
            );
            out.push(Ok(ModelEvent::TokenDelta {
                text: "{}".to_owned(),
            }));
        }
        self.mark_terminal(finish.is_ok());
        out.push(finish);
        out
    }
}

// ── unit tests ────────────────────────────────────────────────────────────────

/// Name the kind of a model error for a log line.
fn error_kind(e: &ModelError) -> &'static str {
    match e {
        ModelError::Unavailable => "unavailable",
        ModelError::RateLimited { .. } => "rate_limited",
        ModelError::QuotaExceeded { .. } => "quota_exceeded",
        ModelError::ContextLengthExceeded => "context_length_exceeded",
        ModelError::Refused { .. } => "refused",
        ModelError::Rejected { .. } => "rejected",
        ModelError::Transport(_) => "transport",
        ModelError::Other(_) => "other",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use aws_sdk_bedrockruntime::types::{
        ContentBlockDelta, ContentBlockDeltaEvent, ContentBlockStart, ContentBlockStartEvent,
        ContentBlockStopEvent, ConversationRole, ConverseStreamMetadataEvent, ConverseStreamOutput,
        MessageStartEvent, MessageStopEvent, ReasoningContentBlockDelta, StopReason, TokenUsage,
        ToolUseBlockDelta, ToolUseBlockStart,
    };
    use paigasus_helikon_core::{FinishReason, ModelError, ModelEvent};

    use super::{error_kind, StreamTranslator};
    use crate::provider_data::{BedrockData, ReasoningBlock};
    use crate::test_tracing;
    use crate::translate::tool_names::{ArgNameRestore, NameRestore};
    use crate::translate::tools::{LEGACY_SYNTHESIZED_TOOL_NAME, SYNTHESIZED_TOOL_NAME};

    #[test]
    fn error_kind_names_quota_exceeded() {
        assert_eq!(
            error_kind(&ModelError::QuotaExceeded {
                message: "m".to_owned()
            }),
            "quota_exceeded"
        );
        assert_eq!(error_kind(&ModelError::Unavailable), "unavailable");
    }

    // ── helpers ───────────────────────────────────────────────────────────────

    fn text_delta(idx: i32, text: &str) -> ConverseStreamOutput {
        ConverseStreamOutput::ContentBlockDelta(
            ContentBlockDeltaEvent::builder()
                .delta(ContentBlockDelta::Text(text.to_owned()))
                .content_block_index(idx)
                .build()
                .unwrap(),
        )
    }

    fn tool_use_start(idx: i32, id: &str, name: &str) -> ConverseStreamOutput {
        let tu_start = ToolUseBlockStart::builder()
            .tool_use_id(id)
            .name(name)
            .build()
            .unwrap();
        ConverseStreamOutput::ContentBlockStart(
            ContentBlockStartEvent::builder()
                .start(ContentBlockStart::ToolUse(tu_start))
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

    fn reasoning_delta(idx: i32, text: &str) -> ConverseStreamOutput {
        ConverseStreamOutput::ContentBlockDelta(
            ContentBlockDeltaEvent::builder()
                .delta(ContentBlockDelta::ReasoningContent(
                    ReasoningContentBlockDelta::Text(text.to_owned()),
                ))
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

    fn metadata(input: i32, output: i32, cached: Option<i32>) -> ConverseStreamOutput {
        metadata_rw(input, output, cached, None)
    }

    fn metadata_rw(
        input: i32,
        output: i32,
        read: Option<i32>,
        write: Option<i32>,
    ) -> ConverseStreamOutput {
        let mut b = TokenUsage::builder()
            .input_tokens(input)
            .output_tokens(output)
            .total_tokens(input.saturating_add(output));
        if let Some(c) = read {
            b = b.cache_read_input_tokens(c);
        }
        if let Some(w) = write {
            b = b.cache_write_input_tokens(w);
        }
        let usage = b.build().unwrap();
        ConverseStreamOutput::Metadata(ConverseStreamMetadataEvent::builder().usage(usage).build())
    }

    fn content_block_stop(idx: i32) -> ConverseStreamOutput {
        ConverseStreamOutput::ContentBlockStop(
            ContentBlockStopEvent::builder()
                .content_block_index(idx)
                .build()
                .unwrap(),
        )
    }

    fn message_start() -> ConverseStreamOutput {
        ConverseStreamOutput::MessageStart(
            MessageStartEvent::builder()
                .role(ConversationRole::Assistant)
                .build()
                .unwrap(),
        )
    }

    /// Drive the translator through a sequence, collect all output events in order.
    fn run(
        synthesizing: bool,
        events: Vec<ConverseStreamOutput>,
    ) -> Vec<Result<ModelEvent, ModelError>> {
        let mut t = StreamTranslator::new(synthesizing);
        let mut out = Vec::new();
        for ev in events {
            out.extend(t.consume(ev));
        }
        out
    }

    fn reasoning_signature(idx: i32, sig: &str) -> ConverseStreamOutput {
        ConverseStreamOutput::ContentBlockDelta(
            ContentBlockDeltaEvent::builder()
                .delta(ContentBlockDelta::ReasoningContent(
                    ReasoningContentBlockDelta::Signature(sig.to_owned()),
                ))
                .content_block_index(idx)
                .build()
                .unwrap(),
        )
    }

    fn reasoning_redacted(idx: i32, bytes: &[u8]) -> ConverseStreamOutput {
        ConverseStreamOutput::ContentBlockDelta(
            ContentBlockDeltaEvent::builder()
                .delta(ContentBlockDelta::ReasoningContent(
                    ReasoningContentBlockDelta::RedactedContent(aws_smithy_types::Blob::new(
                        bytes.to_vec(),
                    )),
                ))
                .content_block_index(idx)
                .build()
                .unwrap(),
        )
    }

    /// Drive a translator with `keep_reasoning` on (the Claude family).
    fn run_claude(events: Vec<ConverseStreamOutput>) -> Vec<Result<ModelEvent, ModelError>> {
        run_claude_with(StreamTranslator::new(false).keep_reasoning(true), events)
    }

    fn run_claude_with(
        mut t: StreamTranslator,
        events: Vec<ConverseStreamOutput>,
    ) -> Vec<Result<ModelEvent, ModelError>> {
        let mut out = Vec::new();
        for ev in events {
            out.extend(t.consume(ev));
        }
        out
    }

    /// Parse each bedrock `ProviderData` event. Never assert on `{:?}` of SDK types.
    fn data_of(out: &[Result<ModelEvent, ModelError>]) -> Vec<(BedrockData, Option<String>)> {
        out.iter()
            .filter_map(|e| match e {
                Ok(ModelEvent::ProviderData {
                    provider,
                    call_id,
                    data,
                }) if provider == "bedrock" => Some((
                    serde_json::from_value::<BedrockData>(data.clone()).unwrap(),
                    call_id.clone(),
                )),
                _ => None,
            })
            .collect()
    }

    // ── tests ─────────────────────────────────────────────────────────────────

    /// Text-only turn: Bedrock order is ...deltas... MessageStop Metadata.
    /// Translator buffers the stop reason on MessageStop, then emits Usage+Finish
    /// when Metadata arrives — Finish stays terminal even though Bedrock's own
    /// wire order puts usage after the stop reason.
    #[test]
    fn text_only_emits_token_deltas_then_usage_then_finish() {
        let events = vec![
            message_start(),
            text_delta(0, "Hel"),
            text_delta(0, "lo"),
            content_block_stop(0),
            message_stop(StopReason::EndTurn),
            metadata(10, 5, None),
        ];
        let out = run(false, events);

        // Expect: TokenDelta "Hel", TokenDelta "lo", Usage, Finish(Stop)
        assert_eq!(out.len(), 4, "expected 4 events, got {:?}", out);

        match out[0].as_ref().unwrap() {
            ModelEvent::TokenDelta { text } => assert_eq!(text, "Hel"),
            other => panic!("event[0]: expected TokenDelta, got {other:?}"),
        }
        match out[1].as_ref().unwrap() {
            ModelEvent::TokenDelta { text } => assert_eq!(text, "lo"),
            other => panic!("event[1]: expected TokenDelta, got {other:?}"),
        }
        match out[2].as_ref().unwrap() {
            ModelEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
                ..
            } => {
                assert_eq!(*input_tokens, 10);
                assert_eq!(*output_tokens, 5);
                assert_eq!(*cached_input_tokens, None);
            }
            other => panic!("event[2]: expected Usage, got {other:?}"),
        }
        match out[3].as_ref().unwrap() {
            ModelEvent::Finish { reason } => assert_eq!(*reason, FinishReason::Stop),
            other => panic!("event[3]: expected Finish(Stop), got {other:?}"),
        }
    }

    /// Runs one Metadata event and returns (input, cached, creation).
    fn usage_of(md: ConverseStreamOutput) -> (u32, Option<u32>, Option<u32>) {
        let out = run(false, vec![message_stop(StopReason::EndTurn), md]);
        match out[0].as_ref().unwrap() {
            ModelEvent::Usage {
                input_tokens,
                cached_input_tokens,
                cache_creation_input_tokens,
                ..
            } => (
                *input_tokens,
                *cached_input_tokens,
                *cache_creation_input_tokens,
            ),
            other => panic!("expected Usage, got {other:?}"),
        }
    }

    /// Write only: `inputTokens` 5 plus write 7 gives 12.
    #[test]
    fn usage_cache_write_only_counts_in_input() {
        assert_eq!(
            usage_of(metadata_rw(5, 1, None, Some(7))),
            (12, None, Some(7))
        );
    }

    /// Read and write: 5 + 10 + 7 = 22.
    #[test]
    fn usage_cache_read_and_write_count_in_input() {
        assert_eq!(
            usage_of(metadata_rw(5, 1, Some(10), Some(7))),
            (22, Some(10), Some(7))
        );
    }

    /// No cache fields: numbers unchanged and both cache fields `None`.
    #[test]
    fn usage_without_cache_fields_is_unchanged() {
        assert_eq!(usage_of(metadata_rw(9, 1, None, None)), (9, None, None));
    }

    /// The sum clamps at `u32::MAX` and does not wrap.
    #[test]
    fn usage_input_sum_saturates_at_u32_max() {
        let (input, read, write) =
            usage_of(metadata_rw(i32::MAX, 1, Some(i32::MAX), Some(i32::MAX)));
        assert_eq!(input, u32::MAX);
        assert_eq!(read, Some(i32::MAX as u32));
        assert_eq!(write, Some(i32::MAX as u32));
    }

    /// Cached tokens round-trip through Usage; reads count in the input total.
    #[test]
    fn metadata_with_cache_sets_cached_input_tokens() {
        let events = vec![message_stop(StopReason::EndTurn), metadata(5, 8, Some(15))];
        let out = run(false, events);
        assert_eq!(out.len(), 2);
        match out[0].as_ref().unwrap() {
            ModelEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
                ..
            } => {
                assert_eq!(*input_tokens, 20);
                assert_eq!(*output_tokens, 8);
                assert_eq!(*cached_input_tokens, Some(15));
            }
            other => panic!("expected Usage, got {other:?}"),
        }
        match out[1].as_ref().unwrap() {
            ModelEvent::Finish { reason } => assert_eq!(*reason, FinishReason::Stop),
            other => panic!("expected Finish, got {other:?}"),
        }
    }

    /// Metadata before MessageStop: emit Usage immediately, Finish on MessageStop.
    #[test]
    fn metadata_before_message_stop_emits_usage_immediately_then_finish() {
        let events = vec![
            text_delta(0, "hi"),
            metadata(5, 2, None),
            message_stop(StopReason::EndTurn),
        ];
        let out = run(false, events);
        assert_eq!(out.len(), 3);
        assert!(matches!(
            out[0].as_ref().unwrap(),
            ModelEvent::TokenDelta { .. }
        ));
        assert!(matches!(out[1].as_ref().unwrap(), ModelEvent::Usage { .. }));
        assert!(
            matches!(out[2].as_ref().unwrap(), ModelEvent::Finish { reason } if *reason == FinishReason::Stop)
        );
    }

    /// StopSequence maps to Stop.
    #[test]
    fn stop_sequence_maps_to_finish_stop() {
        let events = vec![message_stop(StopReason::StopSequence), metadata(1, 1, None)];
        let out = run(false, events);
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::Stop
        ));
    }

    /// Parallel tool calls: two ToolUse starts at different content-block indices,
    /// followed by interleaved input deltas.  Correct call_ids must be emitted.
    #[test]
    fn parallel_tool_calls_emit_correct_call_ids() {
        let events = vec![
            tool_use_start(0, "call_a", "search"),
            tool_use_start(1, "call_b", "calc"),
            tool_delta(0, "{\"q\":"),
            tool_delta(1, "{\"n\":"),
            tool_delta(0, "\"rust\"}"),
            tool_delta(1, "42}"),
            content_block_stop(0),
            content_block_stop(1),
            message_stop(StopReason::ToolUse),
            metadata(10, 20, None),
        ];
        let out = run(false, events);

        // First delta per block carries name; subsequent ones do not.
        let tool_events: Vec<_> = out
            .iter()
            .filter_map(|r| {
                if let Ok(ModelEvent::ToolCallDelta {
                    call_id,
                    name,
                    args_delta,
                }) = r
                {
                    Some((call_id.clone(), name.clone(), args_delta.clone()))
                } else {
                    None
                }
            })
            .collect();

        // 4 ToolCallDelta events (two per tool)
        assert_eq!(tool_events.len(), 4);

        // Index 0 → first two
        assert_eq!(tool_events[0].0, "call_a");
        assert_eq!(tool_events[0].1.as_deref(), Some("search"));
        assert_eq!(tool_events[0].2, "{\"q\":");

        assert_eq!(tool_events[1].0, "call_b");
        assert_eq!(tool_events[1].1.as_deref(), Some("calc"));
        assert_eq!(tool_events[1].2, "{\"n\":");

        assert_eq!(tool_events[2].0, "call_a");
        assert!(tool_events[2].1.is_none(), "name should not repeat");
        assert_eq!(tool_events[2].2, "\"rust\"}");

        assert_eq!(tool_events[3].0, "call_b");
        assert!(tool_events[3].1.is_none(), "name should not repeat");
        assert_eq!(tool_events[3].2, "42}");

        // Finish reason = ToolCalls
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::ToolCalls
        ));
    }

    /// Reasoning content delta → ReasoningDelta.
    #[test]
    fn reasoning_delta_emits_reasoning_event() {
        let events = vec![
            reasoning_delta(0, "let me think"),
            message_stop(StopReason::EndTurn),
            metadata(5, 3, None),
        ];
        let out = run(false, events);
        match out[0].as_ref().unwrap() {
            ModelEvent::ReasoningDelta { text } => assert_eq!(text, "let me think"),
            other => panic!("expected ReasoningDelta, got {other:?}"),
        }
    }

    /// A signature delta alone emits no event, with the flag on or off.
    #[test]
    fn signature_delta_alone_emits_no_event_until_stop() {
        assert!(run(false, vec![reasoning_signature(0, "SIG_FAKE_1")]).is_empty());
        assert!(run_claude(vec![reasoning_signature(0, "SIG_FAKE_1")]).is_empty());
    }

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
            metadata(5, 3, None),
        ]
    }

    fn block_text(index: u32, text: &str, signature: &str) -> BedrockData {
        BedrockData::Block {
            index,
            block: ReasoningBlock::ReasoningText {
                text: text.to_owned(),
                signature: signature.to_owned(),
            },
        }
    }

    fn sonnet_expectation() -> Vec<(BedrockData, Option<String>)> {
        vec![
            (block_text(0, "", "SIG_FAKE_1"), None),
            (BedrockData::Text { index: 1, bytes: 2 }, None),
            (BedrockData::ToolUse { index: 2 }, Some("t1".to_owned())),
        ]
    }

    #[test]
    fn sonnet_shape_keeps_block_text_and_tool_use() {
        let out = run_claude(sonnet_shape());
        assert_eq!(data_of(&out), sonnet_expectation());
        let deltas: Vec<_> = out
            .iter()
            .filter_map(|e| match e {
                Ok(ModelEvent::ReasoningDelta { text }) => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec![String::new()]);
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::ToolCalls
        ));
    }

    #[test]
    fn haiku_shape_joins_many_text_deltas() {
        let mut events: Vec<_> = (0..25).map(|_| reasoning_delta(0, "ab")).collect();
        events.extend([
            reasoning_signature(0, "SIG_FAKE_1"),
            content_block_stop(0),
            text_delta(1, "Hi"),
            content_block_stop(1),
            tool_use_start(2, "t1", "lookup"),
            tool_delta(2, "{}"),
            content_block_stop(2),
            message_stop(StopReason::ToolUse),
            metadata(5, 3, None),
        ]);
        let out = run_claude(events);
        let data = data_of(&out);
        assert_eq!(data[0].0, block_text(0, &"ab".repeat(25), "SIG_FAKE_1"));
        let n = out
            .iter()
            .filter(|e| matches!(e, Ok(ModelEvent::ReasoningDelta { .. })))
            .count();
        assert_eq!(n, 25);
    }

    #[test]
    fn redacted_blocks_then_tool_use() {
        let mut events = Vec::new();
        for i in 0..3 {
            events.push(reasoning_redacted(i, b"FAKE_REDACTED_1"));
            events.push(content_block_stop(i));
        }
        events.extend([
            tool_use_start(3, "t1", "lookup"),
            tool_delta(3, "{}"),
            content_block_stop(3),
        ]);
        let data = data_of(&run_claude(events));
        let redacted = |i| {
            (
                BedrockData::Block {
                    index: i,
                    block: ReasoningBlock::Redacted {
                        data: "RkFLRV9SRURBQ1RFRF8x".to_owned(),
                    },
                },
                None,
            )
        };
        assert_eq!(
            data,
            vec![
                redacted(0),
                redacted(1),
                redacted(2),
                (BedrockData::ToolUse { index: 3 }, Some("t1".to_owned())),
            ]
        );
    }

    #[test]
    fn text_around_reasoning_records_two_counts() {
        let events = vec![
            text_delta(0, "A"),
            content_block_stop(0),
            reasoning_delta(1, "r"),
            reasoning_signature(1, "SIG_FAKE_1"),
            content_block_stop(1),
            text_delta(2, "BC"),
            content_block_stop(2),
        ];
        let data: Vec<_> = data_of(&run_claude(events))
            .into_iter()
            .map(|(d, _)| d)
            .collect();
        assert_eq!(
            data,
            vec![
                block_text(1, "r", "SIG_FAKE_1"),
                BedrockData::Text { index: 0, bytes: 1 },
                BedrockData::Text { index: 2, bytes: 2 },
            ]
        );
    }

    #[test]
    fn reasoning_without_signature_writes_nothing() {
        let events = vec![
            reasoning_delta(0, "thinking"),
            content_block_stop(0),
            text_delta(1, "Hi"),
            content_block_stop(1),
        ];
        assert!(data_of(&run_claude(events)).is_empty());
    }

    #[test]
    fn reasoning_without_stop_is_not_kept() {
        let events = vec![
            reasoning_delta(0, "thinking"),
            reasoning_signature(0, "SIG_FAKE_1"),
            message_stop(StopReason::EndTurn),
            metadata(5, 3, None),
        ];
        let out = run_claude(events);
        assert!(data_of(&out).is_empty());
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { .. }
        ));
    }

    #[test]
    fn mixed_reasoning_and_redacted_is_not_kept() {
        let events = vec![
            reasoning_signature(0, "SIG_FAKE_1"),
            reasoning_redacted(0, b"FAKE_REDACTED_1"),
            content_block_stop(0),
        ];
        assert!(data_of(&run_claude(events)).is_empty());
    }

    #[test]
    fn repeated_stop_adds_nothing() {
        let mut events = sonnet_shape();
        // Insert the repeated stops before the message stop.
        let tail = events.split_off(8);
        events.push(content_block_stop(2));
        events.push(content_block_stop(1));
        events.extend(tail);
        assert_eq!(data_of(&run_claude(events)), sonnet_expectation());
    }

    #[test]
    fn tool_use_without_input_delta_gets_position_after_name() {
        let events = vec![
            reasoning_delta(0, "r"),
            reasoning_signature(0, "SIG_FAKE_1"),
            content_block_stop(0),
            tool_use_start(1, "t1", "ping"),
            content_block_stop(1),
        ];
        let out = run_claude(events);
        let name_pos = out
            .iter()
            .position(|e| {
                matches!(
                    e,
                    Ok(ModelEvent::ToolCallDelta { name: Some(n), .. }) if n == "ping"
                )
            })
            .expect("name delta");
        let pos_pos = out
            .iter()
            .position(|e| {
                matches!(
                    e,
                    Ok(ModelEvent::ProviderData { call_id: Some(c), .. }) if c == "t1"
                )
            })
            .expect("tool use position");
        assert!(name_pos < pos_pos);
    }

    #[test]
    fn no_reasoning_writes_no_provider_data() {
        let events = || {
            vec![
                text_delta(0, "Hi"),
                content_block_stop(0),
                tool_use_start(1, "t1", "lookup"),
                tool_delta(1, "{}"),
                content_block_stop(1),
                message_stop(StopReason::ToolUse),
                metadata(5, 3, None),
            ]
        };
        let claude = run_claude(events());
        assert!(!claude
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::ProviderData { .. }))));
        let plain = run(false, events());
        assert_eq!(format!("{claude:?}"), format!("{plain:?}"));
    }

    #[test]
    fn interleaved_reasoning_keeps_each_block() {
        let events = vec![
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
        ];
        assert_eq!(
            data_of(&run_claude(events)),
            vec![
                (block_text(0, "a", "SIG_FAKE_1"), None),
                (BedrockData::ToolUse { index: 1 }, Some("t1".to_owned())),
                (block_text(2, "b", "SIG_FAKE_2"), None),
                (BedrockData::ToolUse { index: 3 }, Some("t2".to_owned())),
            ]
        );
    }

    #[test]
    fn unclosed_tool_call_gets_its_position_at_the_terminal() {
        let events = vec![
            reasoning_delta(0, "a"),
            reasoning_signature(0, "SIG_FAKE_1"),
            content_block_stop(0),
            tool_use_start(1, "tA", "lookup"),
            tool_delta(1, "{}"),
            reasoning_delta(2, "b"),
            reasoning_signature(2, "SIG_FAKE_2"),
            content_block_stop(2),
            tool_use_start(3, "tB", "lookup"),
            tool_delta(3, "{}"),
            content_block_stop(3),
            message_stop(StopReason::ToolUse),
            metadata(1, 1, None),
        ];
        let out = run_claude(events);
        let mut positions: Vec<(u32, String)> = data_of(&out)
            .into_iter()
            .filter_map(|(d, id)| match d {
                BedrockData::ToolUse { index } => Some((index, id.expect("call id"))),
                _ => None,
            })
            .collect();
        positions.sort();
        assert_eq!(positions, vec![(1, "tA".to_owned()), (3, "tB".to_owned())]);
        // The record of the unclosed call comes before the terminal Finish.
        let last_data = out
            .iter()
            .rposition(|e| matches!(e, Ok(ModelEvent::ProviderData { .. })))
            .expect("a provider data event");
        let finish = out
            .iter()
            .position(|e| matches!(e, Ok(ModelEvent::Finish { .. })))
            .expect("a finish event");
        assert!(last_data < finish);
    }

    #[test]
    fn synthesized_tool_has_no_position_and_no_count() {
        let events = vec![
            reasoning_delta(0, "a"),
            reasoning_signature(0, "SIG_FAKE_1"),
            content_block_stop(0),
            tool_use_start(1, "s", SYNTHESIZED_TOOL_NAME),
            tool_delta(1, "{\"a\":1}"),
            content_block_stop(1),
        ];
        let out = run_claude_with(StreamTranslator::new(true).keep_reasoning(true), events);
        assert_eq!(
            data_of(&out),
            vec![(block_text(0, "a", "SIG_FAKE_1"), None)]
        );
    }

    #[test]
    fn other_family_keeps_nothing() {
        let out = run(false, sonnet_shape());
        assert!(!out
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::ProviderData { .. }))));
        assert!(out
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::ReasoningDelta { .. }))));
    }

    #[test]
    fn stop_after_terminal_is_ignored() {
        let events = vec![
            reasoning_delta(0, "a"),
            reasoning_signature(0, "SIG_FAKE_1"),
            message_stop(StopReason::EndTurn),
            metadata(5, 3, None),
            content_block_stop(0),
        ];
        assert!(data_of(&run_claude(events)).is_empty());
    }

    /// MaxTokens → Finish(Length).
    #[test]
    fn max_tokens_maps_to_finish_length() {
        let events = vec![message_stop(StopReason::MaxTokens), metadata(10, 100, None)];
        let out = run(false, events);
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::Length
        ));
    }

    /// GuardrailIntervened → Finish(ContentFilter).
    #[test]
    fn guardrail_intervened_maps_to_content_filter() {
        let events = vec![
            message_stop(StopReason::GuardrailIntervened),
            metadata(5, 0, None),
        ];
        let out = run(false, events);
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::ContentFilter
        ));
    }

    /// ContentFiltered → Finish(ContentFilter).
    #[test]
    fn content_filtered_maps_to_content_filter() {
        let events = vec![
            message_stop(StopReason::ContentFiltered),
            metadata(5, 0, None),
        ];
        let out = run(false, events);
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::ContentFilter
        ));
    }

    /// ModelContextWindowExceeded → Finish(Length): the output is cut at the
    /// context window limit (SMA-864).
    #[test]
    fn model_context_window_exceeded_maps_to_length() {
        let events = vec![
            message_stop(StopReason::ModelContextWindowExceeded),
            metadata(5, 0, None),
        ];
        let out = run(false, events);
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::Length
        ));
    }

    /// The malformed stop reasons map to `MalformedOutput` with the raw value
    /// (SMA-870).
    /// SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870) or 2026-11-29 (SMA-873).
    /// See the SMA-873 probe record in
    /// docs/superpowers/specs/2026-11-29-sma-873-malformed-stop-traces-design.md.
    /// The events are built by hand.
    #[test]
    fn malformed_stop_reasons_map_to_malformed_output() {
        for (wire, raw) in [
            (StopReason::MalformedModelOutput, "malformed_model_output"),
            (StopReason::MalformedToolUse, "malformed_tool_use"),
        ] {
            let out = run(false, vec![message_stop(wire), metadata(5, 0, None)]);
            assert!(matches!(
                out.last().unwrap().as_ref().unwrap(),
                ModelEvent::Finish {
                    reason: FinishReason::MalformedOutput(s)
                } if s == raw
            ));
        }
    }

    /// A malformed tool use after a finished tool block keeps the tool delta
    /// and ends with `MalformedOutput`.
    /// SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870) or 2026-11-29 (SMA-873).
    /// See the SMA-873 probe record in
    /// docs/superpowers/specs/2026-11-29-sma-873-malformed-stop-traces-design.md.
    /// The events are built by hand.
    #[test]
    fn malformed_tool_use_after_tool_block_keeps_tool_delta() {
        let out = run(
            false,
            vec![
                tool_use_start(0, "tu1", "search"),
                tool_delta(0, "{\"q\":\"x\"}"),
                content_block_stop(0),
                message_stop(StopReason::MalformedToolUse),
                metadata(5, 0, None),
            ],
        );
        assert!(out.iter().any(|r| matches!(
            r,
            Ok(ModelEvent::ToolCallDelta { call_id, .. }) if call_id == "tu1"
        )));
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish {
                reason: FinishReason::MalformedOutput(s)
            } if s == "malformed_tool_use"
        ));
    }

    /// In synthesis mode a malformed tool use is still `MalformedOutput`.
    /// SYNTHETIC: not reproduced live on 2026-11-28 (SMA-870) or 2026-11-29 (SMA-873).
    /// See the SMA-873 probe record in
    /// docs/superpowers/specs/2026-11-29-sma-873-malformed-stop-traces-design.md.
    /// The events are built by hand.
    #[test]
    fn synthesizing_malformed_tool_use_is_malformed_output() {
        let out = run(
            true,
            vec![
                tool_use_start(0, "tu_synth", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, "{\"answer\":"),
                content_block_stop(0),
                message_stop(StopReason::MalformedToolUse),
                metadata(5, 0, None),
            ],
        );
        assert!(matches!(
            out.last().unwrap(),
            Ok(ModelEvent::Finish {
                reason: FinishReason::MalformedOutput(s)
            }) if s == "malformed_tool_use"
        ));
    }

    /// synthesizing=true: the synthesized tool's input delta is remapped to TokenDelta.
    #[test]
    fn synthesizing_mode_remaps_synthesized_tool_input_to_token_delta() {
        let events = vec![
            tool_use_start(0, "tu_synth", SYNTHESIZED_TOOL_NAME),
            tool_delta(0, "{\"answer\":"),
            tool_delta(0, "42}"),
            content_block_stop(0),
            message_stop(StopReason::ToolUse),
            metadata(10, 5, None),
        ];
        let out = run(true, events);

        let token_deltas: Vec<_> = out
            .iter()
            .filter_map(|r| {
                if let Ok(ModelEvent::TokenDelta { text }) = r {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(token_deltas, vec!["{\"answer\":", "42}"]);

        // No ToolCallDelta should be emitted.
        assert!(
            !out.iter()
                .any(|r| matches!(r, Ok(ModelEvent::ToolCallDelta { .. }))),
            "no ToolCallDelta expected in synthesizing mode"
        );

        // Finish should be Stop (only synthesized tool fired).
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::Stop
        ));
    }

    /// Run a tool block with no block stop and a `tool_use` stop. This reaches
    /// the safety-net `warn!` in `finish_events`. It does no capture.
    fn drive_safety_net() -> Vec<String> {
        let mut t = StreamTranslator::new(false);
        let mut out = Vec::new();
        for ev in [
            tool_use_start(0, "tu_1", "get_balance"),
            message_stop(StopReason::ToolUse),
            metadata(10, 5, None),
        ] {
            out.extend(t.consume(ev));
        }
        tool_call_names(&out)
    }

    /// SMA-904: another thread reaches the safety-net `warn!` first. With a
    /// scoped `with_default` capture this cached `Interest::never()` and the
    /// test thread captured nothing. Run alone with `--exact` to force that
    /// order.
    #[test]
    fn safety_net_warn_is_captured_after_another_thread_registers_it() {
        test_tracing::start();
        let other = std::thread::spawn(drive_safety_net).join().unwrap();
        assert_eq!(other, vec!["get_balance".to_owned()]);
        let names = drive_safety_net();
        let events = test_tracing::captured();
        assert_eq!(names, vec!["get_balance".to_owned()]);
        assert_eq!(events.len(), 1, "captured: {events:?}");
        assert_eq!(
            events[0].0, "paigasus::bedrock::stream",
            "captured: {events:?}"
        );
        assert!(
            events[0].1.contains("unclosed tool block"),
            "captured: {events:?}"
        );
    }

    #[test]
    fn forbid_tool_calls_turns_a_tool_use_into_an_error() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        let mut out = Vec::new();
        for ev in [
            tool_use_start(0, "tu_1", "get_balance"),
            tool_delta(0, "{}"),
            message_stop(StopReason::ToolUse),
            metadata(3, 4, None),
        ] {
            out.extend(t.consume(ev));
        }
        assert_eq!(out.len(), 2, "got {out:?}");
        match &out[0] {
            Err(e) => assert!(e.to_string().contains("tool_choice is None")),
            other => panic!("expected Err first, got {other:?}"),
        }
        assert!(matches!(out[1], Ok(ModelEvent::Usage { .. })));
        assert!(!out.iter().any(|r| matches!(
            r,
            Ok(ModelEvent::Finish { .. } | ModelEvent::ToolCallDelta { .. })
        )));
    }

    /// Pins the `Model::invoke` contract: an `Err` is terminal for every event
    /// except `Usage`. A refused tool call yields `[Err, Usage]` and nothing else,
    /// and `finish()` adds no item.
    #[test]
    fn a_refused_tool_call_yields_err_then_usage_and_nothing_else() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        let mut out = Vec::new();
        for ev in [
            tool_use_start(0, "tu_1", "get_balance"),
            tool_delta(0, "{}"),
            message_stop(StopReason::ToolUse),
            metadata(3, 4, None),
        ] {
            out.extend(t.consume(ev));
        }
        assert!(t.finish().is_empty(), "finish() must add nothing");
        assert_eq!(out.len(), 2, "got {out:?}");
        assert!(out[0].is_err(), "expected Err first, got {:?}", out[0]);
        assert!(
            matches!(out[1], Ok(ModelEvent::Usage { .. })),
            "expected Usage second, got {:?}",
            out[1]
        );
    }

    #[test]
    fn forbid_tool_calls_finish_at_eof_emits_no_finish() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        let mut out = Vec::new();
        for ev in [
            tool_use_start(0, "tu_1", "get_balance"),
            message_stop(StopReason::ToolUse),
        ] {
            out.extend(t.consume(ev));
        }
        assert_eq!(out.len(), 1, "got {out:?}");
        assert!(t.finish().is_empty());
    }

    #[test]
    fn tool_use_without_forbid_is_unchanged() {
        let out = run(
            false,
            vec![
                tool_use_start(0, "tu_1", "get_balance"),
                tool_delta(0, "{}"),
                message_stop(StopReason::ToolUse),
            ],
        );
        assert!(out.iter().all(|r| r.is_ok()));
        assert!(out
            .iter()
            .any(|r| matches!(r, Ok(ModelEvent::ToolCallDelta { .. }))));
    }

    /// After SMA-847, `synthesizing` and the caller's `None` are set together
    /// only for the `JsonObject` anchor.
    #[test]
    fn forbid_tool_calls_allows_the_synthesized_anchor() {
        let mut t = StreamTranslator::new(true).forbid_tool_calls(true);
        let mut out = Vec::new();
        for ev in [
            tool_use_start(0, "tu_synth", SYNTHESIZED_TOOL_NAME),
            tool_delta(0, "{\"a\":1}"),
            message_stop(StopReason::ToolUse),
        ] {
            out.extend(t.consume(ev));
        }
        assert!(out.iter().all(|r| r.is_ok()), "got {out:?}");
        assert!(out
            .iter()
            .any(|r| matches!(r, Ok(ModelEvent::TokenDelta { .. }))));
    }

    /// synthesizing=true: synthesized tool + a real tool → ModelError::Other.
    #[test]
    fn both_tools_fired_produces_error() {
        let events = vec![
            tool_use_start(0, "tu_synth", SYNTHESIZED_TOOL_NAME),
            tool_use_start(1, "tu_real", "search"),
            message_stop(StopReason::ToolUse),
            metadata(10, 5, None),
        ];
        let out = run(true, events);

        // Should contain a ModelError::Other somewhere.
        let has_error = out.iter().any(|r| matches!(r, Err(ModelError::Other(_))));
        assert!(
            has_error,
            "expected Err(Other) for both-tools-fired; got {out:?}"
        );
        let msg = out
            .iter()
            .find_map(|r| r.as_ref().err())
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(msg.contains("model fired both a real tool"), "{msg}");
        assert!(msg.contains(SYNTHESIZED_TOOL_NAME), "{msg}");
    }

    /// Nova 1 strips leading underscores (SMA-876). The translator matches the
    /// name exactly, so the renamed block is a real tool, and the error names it.
    #[test]
    fn a_renamed_synthesized_tool_is_a_real_tool_and_the_error_names_it() {
        for returned in [
            "paigasus_structured_output__",
            LEGACY_SYNTHESIZED_TOOL_NAME,
            "search",
        ] {
            let out = run(
                true,
                vec![
                    tool_use_start(0, "tu_x", returned),
                    tool_delta(0, "{\"a\":1}"),
                    message_stop(StopReason::ToolUse),
                    metadata(10, 5, None),
                ],
            );
            let msg = out
                .iter()
                .find_map(|r| r.as_ref().err())
                .map(|e| e.to_string())
                .unwrap_or_else(|| panic!("expected an error for {returned}; got {out:?}"));
            assert!(
                msg.contains(&format!("the model called tool '{returned}' instead of")),
                "{msg}"
            );
            assert!(msg.contains(SYNTHESIZED_TOOL_NAME), "{msg}");
            assert!(!msg.contains("both"), "{msg}");
        }
    }

    /// Run a sequence through a translator with a tool-name map.
    fn run_mapped(
        synthesizing: bool,
        pairs: &[(&str, &str)],
        events: Vec<ConverseStreamOutput>,
    ) -> Vec<Result<ModelEvent, ModelError>> {
        let mut t = StreamTranslator::new(synthesizing).tool_names(
            crate::translate::tool_names::NameRestore::from_parts(pairs, vec![]),
        );
        let mut out = Vec::new();
        for ev in events {
            out.extend(t.consume(ev));
        }
        out
    }

    /// Collect the names of all `ToolCallDelta`s that have one.
    fn call_names(out: &[Result<ModelEvent, ModelError>]) -> Vec<String> {
        out.iter()
            .filter_map(|r| match r {
                Ok(ModelEvent::ToolCallDelta { name: Some(n), .. }) => Some(n.clone()),
                _ => None,
            })
            .collect()
    }

    fn finish_reason(out: &[Result<ModelEvent, ModelError>]) -> Option<FinishReason> {
        out.iter().find_map(|r| match r {
            Ok(ModelEvent::Finish { reason }) => Some(reason.clone()),
            _ => None,
        })
    }

    #[test]
    fn mapped_name_comes_out_as_the_declared_name() {
        let out = run_mapped(
            false,
            &[("x_tool", "_x_tool")],
            vec![
                tool_use_start(0, "tu_1", "x_tool"),
                tool_delta(0, "{\"a\":1}"),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(1, 1, None),
            ],
        );
        assert_eq!(call_names(&out), vec!["_x_tool".to_owned()]);
        assert_eq!(finish_reason(&out), Some(FinishReason::ToolCalls));
    }

    #[test]
    fn empty_map_keeps_the_returned_name() {
        let out = run(
            false,
            vec![
                tool_use_start(0, "tu_1", "x_tool"),
                tool_delta(0, "{\"a\":1}"),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(1, 1, None),
            ],
        );
        assert_eq!(call_names(&out), vec!["x_tool".to_owned()]);
    }

    #[test]
    fn an_exact_declared_name_is_not_mapped() {
        let out = run_mapped(
            false,
            &[("x_tool", "_x_tool")],
            vec![
                tool_use_start(0, "tu_1", "_x_tool"),
                tool_delta(0, "{\"a\":1}"),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(1, 1, None),
            ],
        );
        assert_eq!(call_names(&out), vec!["_x_tool".to_owned()]);
    }

    #[test]
    fn mapped_zero_argument_tool_on_block_stop() {
        let out = run_mapped(
            false,
            &[("get_time", "_get_time")],
            vec![
                tool_use_start(0, "tu_1", "get_time"),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(1, 1, None),
            ],
        );
        assert_eq!(call_names(&out), vec!["_get_time".to_owned()]);
    }

    #[test]
    fn mapped_zero_argument_tool_on_the_finish_safety_net() {
        let out = run_mapped(
            false,
            &[("get_time", "_get_time")],
            vec![
                tool_use_start(0, "tu_1", "get_time"),
                message_stop(StopReason::ToolUse),
                metadata(1, 1, None),
            ],
        );
        assert_eq!(call_names(&out), vec!["_get_time".to_owned()]);
        assert!(matches!(out.last(), Some(Ok(ModelEvent::Finish { .. }))));
    }

    #[test]
    fn synthesized_name_wins_over_the_map() {
        let out = run_mapped(
            true,
            &[(SYNTHESIZED_TOOL_NAME, "_paigasus_structured_output")],
            vec![
                tool_use_start(0, "tu_1", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, "{\"a\":"),
                tool_delta(0, "1}"),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(1, 1, None),
            ],
        );
        assert!(
            !out.iter()
                .any(|r| matches!(r, Ok(ModelEvent::ToolCallDelta { .. }))),
            "{out:?}"
        );
        let text: String = out
            .iter()
            .filter_map(|r| match r {
                Ok(ModelEvent::TokenDelta { text }) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "{\"a\":1}");
        assert_eq!(finish_reason(&out), Some(FinishReason::Stop));
    }

    #[test]
    fn synthesis_error_names_the_declared_tool() {
        let out = run_mapped(
            true,
            &[("x", "_x")],
            vec![
                tool_use_start(0, "tu_1", "x"),
                message_stop(StopReason::ToolUse),
                metadata(1, 1, None),
            ],
        );
        let msg = out
            .iter()
            .find_map(|r| r.as_ref().err())
            .map(|e| e.to_string())
            .unwrap_or_else(|| panic!("expected an error; got {out:?}"));
        assert!(msg.contains("'_x'"), "{msg}");
    }

    // NOTE: ConverseStreamOutput::Unknown is #[non_exhaustive] and cannot be
    // constructed outside the AWS SDK crate, so it cannot be exercised by a test
    // here; the translator handles it via the match's catch-all arm (no output).

    /// MessageStart → no events emitted.
    #[test]
    fn message_start_produces_no_events() {
        let out = run(false, vec![message_start()]);
        assert!(out.is_empty());
    }

    /// ContentBlockStop of a block that never started → no events emitted.
    #[test]
    fn content_block_stop_of_unknown_block_produces_no_events() {
        let out = run(false, vec![content_block_stop(0)]);
        assert!(out.is_empty());
    }

    // ── finish() flush tests (Fix 3) ──────────────────────────────────────────

    /// `MessageStop(EndTurn)` with NO subsequent `Metadata` event:
    /// `finish()` must yield `Finish(Stop)` — the consumer must see the
    /// terminal event even when Bedrock closes the stream without metadata.
    #[test]
    fn finish_flushes_pending_stop_reason_without_metadata() {
        let mut t = StreamTranslator::new(false);

        // Feed only MessageStop — no Metadata.
        let out = t.consume(message_stop(StopReason::EndTurn));
        assert!(
            out.is_empty(),
            "MessageStop alone must buffer, not emit immediately"
        );

        // EOF path: call finish() and expect the terminal Finish(Stop).
        let mut fin = t.finish();
        assert_eq!(fin.len(), 1, "got {fin:?}");
        let terminal = fin.remove(0);
        assert!(
            matches!(terminal, Ok(ModelEvent::Finish { ref reason }) if *reason == FinishReason::Stop),
            "expected Finish(Stop), got {terminal:?}"
        );

        // A second call must return empty (idempotent drain).
        assert!(
            t.finish().is_empty(),
            "finish() must return empty after the pending reason was drained"
        );
    }

    /// When the normal `Metadata`→`Finish` path has already fired,
    /// `finish()` must return empty (nothing left to flush).
    #[test]
    fn finish_returns_empty_after_normal_metadata_path() {
        let mut t = StreamTranslator::new(false);
        t.consume(message_stop(StopReason::EndTurn));
        // Metadata arrives — translator drains pending_stop_reason internally.
        let out = t.consume(metadata(10, 5, None));
        // out should contain Usage + Finish.
        assert_eq!(out.len(), 2);

        // finish() must now return empty — nothing is pending.
        assert!(
            t.finish().is_empty(),
            "finish() must return empty when Metadata already drained the pending reason"
        );
    }

    /// `finish()` on the both-tools-fired error path (synthesizing mode):
    /// must surface `ModelError::Other` rather than `Finish`.
    #[test]
    fn finish_surfaces_both_tools_error_without_metadata() {
        let mut t = StreamTranslator::new(true);
        // Both synthesized and real tool fire.
        t.consume(tool_use_start(0, "tu_synth", SYNTHESIZED_TOOL_NAME));
        t.consume(tool_use_start(1, "tu_real", "search"));
        // MessageStop with ToolUse — but no Metadata follows.
        let out = t.consume(message_stop(StopReason::ToolUse));
        assert!(out.is_empty(), "MessageStop alone must buffer");

        let mut fin = t.finish();
        assert_eq!(fin.len(), 1, "got {fin:?}");
        let terminal = fin.remove(0);
        assert!(
            matches!(terminal, Err(ModelError::Other(_))),
            "expected Err(Other) for both-tools-fired; got {terminal:?}"
        );
    }

    /// A text turn through `MessageStop` and `Metadata` sets `terminal_emitted`.
    #[test]
    fn terminal_emitted_is_set_by_finish() {
        let mut t = StreamTranslator::new(false);
        t.consume(message_stop(StopReason::EndTurn));
        t.consume(metadata(1, 1, None));
        assert!(t.terminal_emitted);
    }

    /// A refused tool call pushes its `Err` and sets `terminal_emitted`.
    #[test]
    fn terminal_emitted_is_set_by_refused_tool_call() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        t.consume(tool_use_start(0, "tu", "t"));
        assert!(t.terminal_emitted);
    }

    /// The both-tools `Err` is a terminal event and sets `terminal_emitted`.
    #[test]
    fn terminal_emitted_is_set_by_both_tools_error() {
        let mut t = StreamTranslator::new(true);
        let mut out = Vec::new();
        for ev in [
            tool_use_start(0, "tu_synth", SYNTHESIZED_TOOL_NAME),
            tool_use_start(1, "tu_real", "search"),
            message_stop(StopReason::ToolUse),
            metadata(1, 1, None),
        ] {
            out.extend(t.consume(ev));
        }
        assert!(matches!(out.last(), Some(Err(_))), "got {out:?}");
        assert!(t.terminal_emitted);
    }

    fn reset() -> ModelError {
        ModelError::Transport("reset".into())
    }

    #[test]
    fn gate_before_terminal_gives_the_error() {
        let mut t = StreamTranslator::new(false);
        assert!(matches!(
            t.gate_stream_error(reset()),
            Some(ModelError::Transport(_))
        ));
        assert!(t.terminal_emitted);
        assert!(!t.finish_emitted);
        assert!(t.finish().is_empty());
        assert!(
            t.gate_stream_error(reset()).is_none(),
            "the second error must be gated"
        );
    }

    #[test]
    fn gate_after_finish_gives_nothing() {
        let mut t = StreamTranslator::new(false);
        let mut out = t.consume(message_stop(StopReason::EndTurn));
        out.extend(t.consume(metadata(1, 1, None)));
        assert!(
            out.iter()
                .any(|r| matches!(r, Ok(ModelEvent::Finish { .. }))),
            "got {out:?}"
        );
        assert!(t.gate_stream_error(reset()).is_none());
    }

    #[test]
    fn gate_after_refused_tool_call_gives_nothing() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        let out = t.consume(tool_use_start(0, "tu", "t"));
        assert!(out.iter().any(|r| r.is_err()), "got {out:?}");
        assert!(t.gate_stream_error(reset()).is_none());
    }

    #[test]
    fn gate_after_message_stop_without_metadata_gives_the_error() {
        let mut t = StreamTranslator::new(false);
        t.consume(message_stop(StopReason::EndTurn));
        assert!(matches!(
            t.gate_stream_error(reset()),
            Some(ModelError::Transport(_))
        ));
        assert!(t.finish().is_empty());
        assert!(!t.finish_emitted);
    }

    #[test]
    fn gate_after_both_tools_error_gives_nothing() {
        let mut t = StreamTranslator::new(true);
        let out = feed(
            &mut t,
            vec![
                tool_use_start(0, "tu_synth", SYNTHESIZED_TOOL_NAME),
                tool_use_start(1, "tu_real", "search"),
                message_stop(StopReason::ToolUse),
                metadata(1, 1, None),
            ],
        );
        assert!(matches!(out.last(), Some(Err(_))), "got {out:?}");
        assert!(t.gate_stream_error(reset()).is_none());
    }

    #[test]
    fn usage_after_refused_tool_then_gate_gives_nothing() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        let first = t.consume(tool_use_start(0, "tu", "t"));
        assert!(first.iter().any(|r| r.is_err()), "got {first:?}");
        let usage = t.consume(metadata(3, 4, None));
        assert_eq!(usage.len(), 1, "got {usage:?}");
        assert!(matches!(usage[0], Ok(ModelEvent::Usage { .. })));
        assert!(t.gate_stream_error(reset()).is_none());
        assert!(!t.finish_emitted);
        assert!(t.finish().is_empty());
    }

    /// Collect the tool-call names and the final event of a run.
    fn tool_call_names(out: &[Result<ModelEvent, ModelError>]) -> Vec<String> {
        out.iter()
            .filter_map(|r| match r {
                Ok(ModelEvent::ToolCallDelta {
                    name: Some(name), ..
                }) => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    /// Collect the `ToolCallDelta`s of a run as `(name, args_delta)`.
    fn tool_deltas(out: &[Result<ModelEvent, ModelError>]) -> Vec<(Option<String>, String)> {
        out.iter()
            .filter_map(|r| match r {
                Ok(ModelEvent::ToolCallDelta {
                    name, args_delta, ..
                }) => Some((name.clone(), args_delta.clone())),
                _ => None,
            })
            .collect()
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Derived from
    /// tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw (SMA-860)
    /// with the one empty input delta removed.
    #[test]
    fn tool_use_without_delta_emits_name_at_block_stop() {
        let out = run(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "get_current_time"),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(matches!(
            out[0].as_ref().unwrap(),
            ModelEvent::ToolCallDelta { call_id, name: Some(n), args_delta }
                if call_id == "tu_1" && n == "get_current_time" && args_delta.is_empty()
        ));
        assert!(matches!(out[1].as_ref().unwrap(), ModelEvent::Usage { .. }));
        assert!(matches!(
            out[2].as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::ToolCalls
        ));
    }

    /// The captured shape: one empty input delta, then the stop. One name only.
    /// This is the capture zero_arg_tool_call.raw (SMA-860) as a unit test.
    #[test]
    fn captured_empty_delta_still_gives_one_name() {
        let out = run(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "get_current_time"),
                tool_delta(0, ""),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(tool_call_names(&out), vec!["get_current_time".to_owned()]);
        assert_eq!(
            tool_deltas(&out),
            vec![(Some("get_current_time".to_owned()), String::new())]
        );
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Derived from
    /// tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw (SMA-860)
    /// with the one empty input delta removed and the stop reason set to max_tokens.
    #[test]
    fn block_stop_with_max_tokens_gives_named_call_then_length() {
        let out = run(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "get_current_time"),
                content_block_stop(0),
                message_stop(StopReason::MaxTokens),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(
            tool_deltas(&out),
            vec![(Some("get_current_time".to_owned()), String::new())]
        );
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::Length
        ));
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Derived from
    /// tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw (SMA-860)
    /// with the one empty input delta removed and the tool renamed to the synthesized anchor.
    #[test]
    fn synthesized_tool_without_delta_gives_braces() {
        let out = run(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(
            !out.iter()
                .any(|r| matches!(r, Ok(ModelEvent::ToolCallDelta { .. }))),
            "{out:?}"
        );
        assert_eq!(token_texts(&out), vec!["{}"]);
        assert_braces_before_stop(&out);
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Built from the
    /// zero-delta stream with the block stop sent twice.
    #[test]
    fn repeated_block_stop_gives_one_name() {
        let out = run(
            false,
            vec![
                tool_use_start(0, "tu_1", "get_current_time"),
                content_block_stop(0),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(
            tool_deltas(&out),
            vec![(Some("get_current_time".to_owned()), String::new())]
        );
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Built from the
    /// zero-delta stream with a block stop after the terminal event.
    #[test]
    fn block_stop_after_terminal_emits_nothing() {
        let mut t = StreamTranslator::new(false);
        t.consume(tool_use_start(0, "tu_1", "get_current_time"));
        t.consume(message_stop(StopReason::ToolUse));
        t.consume(metadata(10, 5, None));
        assert!(t.terminal_emitted);
        assert!(t.consume(content_block_stop(0)).is_empty());

        let mut t = StreamTranslator::new(true);
        for ev in [
            tool_use_start(0, "tu_synth", SYNTHESIZED_TOOL_NAME),
            tool_use_start(1, "tu_real", "search"),
            message_stop(StopReason::ToolUse),
            metadata(1, 1, None),
        ] {
            t.consume(ev);
        }
        assert!(t.terminal_emitted);
        assert!(t.consume(content_block_stop(1)).is_empty());
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Built from the
    /// zero-delta stream with a second tool block that has an input delta.
    #[test]
    fn parallel_calls_one_without_delta() {
        let out = run(
            false,
            vec![
                tool_use_start(0, "tu_a", "a"),
                tool_delta(0, "{}"),
                content_block_stop(0),
                tool_use_start(1, "tu_b", "b"),
                content_block_stop(1),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(tool_call_names(&out), vec!["a".to_owned(), "b".to_owned()]);
        assert_eq!(
            tool_deltas(&out),
            vec![
                (Some("a".to_owned()), "{}".to_owned()),
                (Some("b".to_owned()), String::new()),
            ]
        );
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Built from the
    /// zero-delta stream with `tool_choice` set to `None`.
    #[test]
    fn forbid_tool_calls_block_stop_after_refusal_emits_nothing() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        let first = t.consume(tool_use_start(0, "tu_1", "t"));
        assert!(matches!(first.as_slice(), [Err(_)]), "{first:?}");
        assert!(t.consume(content_block_stop(0)).is_empty());
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Built from the
    /// zero-delta stream with an input delta sent after the block stop.
    #[test]
    fn delta_after_block_stop_carries_no_name() {
        let out = run(
            false,
            vec![
                tool_use_start(0, "tu_1", "get_current_time"),
                content_block_stop(0),
                tool_delta(0, "{}"),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(
            tool_deltas(&out),
            vec![
                (Some("get_current_time".to_owned()), String::new()),
                (None, "{}".to_owned()),
            ]
        );
    }

    /// A typed memory call on a native structured request is a normal tool
    /// call. The stream translator needs no special case for it.
    #[test]
    fn typed_memory_call_with_structured_native_request_finishes_with_tool_calls() {
        let mut t = StreamTranslator::new(false);
        let mut out = Vec::new();
        for ev in [
            tool_use_start(0, "tu_1", "memory"),
            tool_delta(0, "{\"command\":\"view\",\"path\":\"/memories\"}"),
            content_block_stop(0),
            message_stop(StopReason::ToolUse),
            metadata(10, 5, None),
        ] {
            out.extend(t.consume(ev));
        }
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        assert_eq!(tool_call_names(&out), vec!["memory".to_owned()]);
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::ToolCalls
        ));
    }

    // ── SMA-960: a call to the placeholder tool ──────────────────────────────

    /// The finish reason of a placeholder call.
    fn placeholder_malformed() -> FinishReason {
        FinishReason::MalformedOutput(
            "tool_use of the placeholder 'paigasus_structured_output'".to_owned(),
        )
    }

    /// A complete call to the placeholder tool at `idx`.
    fn placeholder_block(idx: i32) -> Vec<ConverseStreamOutput> {
        vec![
            tool_use_start(idx, "tu_p", SYNTHESIZED_TOOL_NAME),
            tool_delta(idx, "{}"),
            content_block_stop(idx),
        ]
    }

    /// A complete `memory` call at `idx`.
    fn memory_block(idx: i32) -> Vec<ConverseStreamOutput> {
        vec![
            tool_use_start(idx, "tu_1", "memory"),
            tool_delta(idx, "{\"command\":\"view\"}"),
            content_block_stop(idx),
        ]
    }

    /// The normal end of a turn with a tool call.
    fn tool_use_end() -> Vec<ConverseStreamOutput> {
        vec![message_stop(StopReason::ToolUse), metadata(10, 5, None)]
    }

    /// Drive the blocks and then the normal end. No item may be an error.
    fn run_placeholder(
        blocks: Vec<Vec<ConverseStreamOutput>>,
    ) -> Vec<Result<ModelEvent, ModelError>> {
        let mut events = blocks.concat();
        events.extend(tool_use_end());
        let out = run(false, events);
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        out
    }

    /// Assert that the run is exactly `Usage`, then the placeholder `Finish`.
    fn assert_usage_then_placeholder_finish(out: &[Result<ModelEvent, ModelError>]) {
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(matches!(out[0], Ok(ModelEvent::Usage { .. })), "{out:?}");
        assert_last_finish(out, placeholder_malformed());
    }

    #[test]
    fn placeholder_call_is_malformed_output() {
        let out = run_placeholder(vec![placeholder_block(0)]);
        assert_usage_then_placeholder_finish(&out);
    }

    #[test]
    fn placeholder_after_memory_keeps_the_memory_deltas() {
        let out = run_placeholder(vec![memory_block(0), placeholder_block(1)]);
        assert_eq!(tool_call_names(&out), vec!["memory".to_owned()]);
        assert_last_finish(&out, placeholder_malformed());
    }

    #[test]
    fn placeholder_with_an_open_named_memory_block() {
        let out = run_placeholder(vec![
            vec![
                tool_use_start(0, "tu_1", "memory"),
                tool_delta(0, "{\"command\":"),
            ],
            placeholder_block(1),
            vec![tool_delta(0, "\"view\"}"), content_block_stop(0)],
        ]);
        let deltas = tool_deltas_by_call(&out);
        assert!(deltas.iter().all(|(id, ..)| id != "tu_p"), "{out:?}");
        let args: String = deltas
            .iter()
            .filter(|(id, ..)| id == "tu_1")
            .map(|(.., args)| args.as_str())
            .collect();
        assert_eq!(args, "{\"command\":\"view\"}");
        assert_last_finish(&out, placeholder_malformed());
    }

    #[test]
    fn placeholder_with_an_open_unnamed_memory_block() {
        let out = run_placeholder(vec![
            vec![tool_use_start(0, "tu_1", "memory")],
            placeholder_block(1),
        ]);
        assert!(!has_tool_call_delta(&out), "{out:?}");
        assert_last_finish(&out, placeholder_malformed());
    }

    #[test]
    fn placeholder_that_reuses_a_memory_index() {
        let out = run_placeholder(vec![memory_block(0), placeholder_block(0)]);
        assert_eq!(
            tool_deltas_by_call(&out),
            vec![(
                "tu_1".to_owned(),
                Some("memory".to_owned()),
                "{\"command\":\"view\"}".to_owned()
            )]
        );
        assert_last_finish(&out, placeholder_malformed());
    }

    #[test]
    fn placeholder_drops_later_text_and_calls() {
        let out = run_placeholder(vec![
            placeholder_block(0),
            vec![text_delta(1, "late"), content_block_stop(1)],
            memory_block(2),
        ]);
        assert!(token_texts(&out).is_empty(), "{out:?}");
        assert!(!has_tool_call_delta(&out), "{out:?}");
        assert_last_finish(&out, placeholder_malformed());
    }

    #[test]
    fn call_after_the_placeholder_that_reuses_an_open_index_sends_no_input() {
        let out = run_placeholder(vec![
            vec![
                tool_use_start(0, "tu_1", "memory"),
                tool_delta(0, "{\"command\":"),
            ],
            placeholder_block(1),
            vec![
                tool_use_start(0, "tu_2", "memory"),
                tool_delta(0, "{\"command\":\"delete\"}"),
                content_block_stop(0),
            ],
        ]);
        // Only the delta of the first call, from before the placeholder.
        assert_eq!(
            tool_deltas_by_call(&out),
            vec![(
                "tu_1".to_owned(),
                Some("memory".to_owned()),
                "{\"command\":".to_owned()
            )]
        );
        assert_last_finish(&out, placeholder_malformed());
    }

    #[test]
    fn placeholder_after_text_is_malformed_output() {
        let out = run_placeholder(vec![
            vec![text_delta(0, "{\"a\":1}"), content_block_stop(0)],
            placeholder_block(1),
        ]);
        assert_eq!(token_texts(&out).concat(), "{\"a\":1}");
        assert_last_finish(&out, placeholder_malformed());
    }

    #[test]
    fn placeholder_wins_over_each_stop_reason() {
        for reason in [
            StopReason::ToolUse,
            StopReason::EndTurn,
            StopReason::MaxTokens,
            StopReason::StopSequence,
        ] {
            let mut events = placeholder_block(0);
            events.extend([message_stop(reason), metadata(10, 5, None)]);
            let out = run(false, events);
            assert!(out.iter().all(Result::is_ok), "{out:?}");
            assert_last_finish(&out, placeholder_malformed());
        }
    }

    #[test]
    fn placeholder_metadata_first_keeps_usage_before_finish() {
        let mut events = placeholder_block(0);
        events.extend([metadata(10, 5, None), message_stop(StopReason::ToolUse)]);
        let out = run(false, events);
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        assert_usage_then_placeholder_finish(&out);
    }

    #[test]
    fn placeholder_eof_without_message_stop_gives_no_finish() {
        let mut t = StreamTranslator::new(false);
        let mut out = feed(&mut t, placeholder_block(0));
        out.extend(t.finish());
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn placeholder_keeps_reasoning_and_adds_no_position_record() {
        let mut events = vec![
            reasoning_delta(0, "r"),
            reasoning_signature(0, "SIG_FAKE_1"),
            content_block_stop(0),
        ];
        events.extend(placeholder_block(1));
        events.extend([
            reasoning_delta(2, "s"),
            reasoning_signature(2, "SIG_FAKE_2"),
            content_block_stop(2),
        ]);
        events.extend(tool_use_end());
        let out = run_claude(events);
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        let reasoning: Vec<&str> = out
            .iter()
            .filter_map(|r| match r {
                Ok(ModelEvent::ReasoningDelta { text }) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(reasoning, ["r", "s"], "{out:?}");
        let records = data_of(&out);
        for block in [
            block_text(0, "r", "SIG_FAKE_1"),
            block_text(2, "s", "SIG_FAKE_2"),
        ] {
            assert!(records.contains(&(block, None)), "{out:?}");
        }
        assert!(
            records
                .iter()
                .all(|(_, call_id)| call_id.as_deref() != Some("tu_p")),
            "{out:?}"
        );
        assert_last_finish(&out, placeholder_malformed());
    }

    /// Regression pin: the `forbid_tool_calls` rule comes first.
    #[test]
    fn forbid_tool_calls_wins_over_the_placeholder_rule() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        let mut events = placeholder_block(0);
        events.extend(tool_use_end());
        let out = feed(&mut t, events);
        let errors: Vec<String> = out
            .iter()
            .filter_map(|r| r.as_ref().err().map(ToString::to_string))
            .collect();
        assert_eq!(errors.len(), 1, "{out:?}");
        assert!(
            errors[0].contains("the model called a tool, but tool_choice is None"),
            "{errors:?}"
        );
        assert_eq!(finish_reason(&out), None, "{out:?}");
    }

    /// Regression pin: the rule reads the restored name, so a user tool that
    /// Nova 1 returns as the placeholder name stays a normal tool call.
    #[test]
    fn mapped_user_tool_with_the_restored_name_is_a_normal_call() {
        let mut events = placeholder_block(0);
        events.extend(tool_use_end());
        let out = run_mapped(
            false,
            &[(SYNTHESIZED_TOOL_NAME, "_paigasus_structured_output")],
            events,
        );
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        assert_eq!(
            call_names(&out),
            vec!["_paigasus_structured_output".to_owned()]
        );
        assert_eq!(finish_reason(&out), Some(FinishReason::ToolCalls));
    }

    /// Assert that `ev` is a named, zero-argument `ToolCallDelta`.
    fn assert_named_delta(ev: &Result<ModelEvent, ModelError>, id: &str, tool: &str) {
        assert!(
            matches!(
                ev.as_ref().unwrap(),
                ModelEvent::ToolCallDelta { call_id, name: Some(n), args_delta }
                    if call_id == id && n == tool && args_delta.is_empty()
            ),
            "{ev:?}"
        );
    }

    /// Assert that `ev` is `Finish(ToolCalls)`.
    fn assert_finish_tool_calls(ev: &Result<ModelEvent, ModelError>) {
        assert!(
            matches!(
                ev.as_ref().unwrap(),
                ModelEvent::Finish { reason } if *reason == FinishReason::ToolCalls
            ),
            "{ev:?}"
        );
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Derived from
    /// tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw (SMA-860)
    /// with the one empty input delta removed and the block stop removed.
    #[test]
    fn net_names_unclosed_block_metadata_after_message_stop() {
        let out = run(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "get_current_time"),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(matches!(out[0].as_ref().unwrap(), ModelEvent::Usage { .. }));
        assert_named_delta(&out[1], "tu_1", "get_current_time");
        assert_finish_tool_calls(&out[2]);
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Derived from
    /// tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw (SMA-860)
    /// with the one empty input delta removed and the block stop removed, and with
    /// the metadata event moved before the message stop.
    #[test]
    fn net_names_unclosed_block_message_stop_after_metadata() {
        let out = run(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "get_current_time"),
                metadata(10, 5, None),
                message_stop(StopReason::ToolUse),
            ],
        );
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(matches!(out[0].as_ref().unwrap(), ModelEvent::Usage { .. }));
        assert_named_delta(&out[1], "tu_1", "get_current_time");
        assert_finish_tool_calls(&out[2]);
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Derived from
    /// tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw (SMA-860)
    /// with the one empty input delta removed and the block stop removed, and with
    /// the metadata event removed so the stream ends at EOF.
    #[test]
    fn net_names_unclosed_block_on_finish() {
        let mut t = StreamTranslator::new(false);
        let mut out = Vec::new();
        for ev in [
            message_start(),
            tool_use_start(0, "tu_1", "get_current_time"),
            message_stop(StopReason::ToolUse),
        ] {
            out.extend(t.consume(ev));
        }
        assert!(out.is_empty(), "{out:?}");
        let fin = t.finish();
        assert_eq!(fin.len(), 2, "{fin:?}");
        assert_named_delta(&fin[0], "tu_1", "get_current_time");
        assert_finish_tool_calls(&fin[1]);
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Derived from
    /// tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw (SMA-860)
    /// with the one empty input delta removed and the block stop removed, and with
    /// the stop reason set to max_tokens.
    #[test]
    fn net_does_not_fire_for_other_stop_reasons() {
        let out = run(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "get_current_time"),
                message_stop(StopReason::MaxTokens),
                metadata(10, 5, None),
            ],
        );
        assert!(tool_deltas(&out).is_empty(), "{out:?}");
    }

    /// HAND-AUTHORED: the existing parallel_tool_calls_emit_correct_call_ids test with the stop value changed to end_turn (SMA-878).
    #[test]
    fn end_turn_after_tool_block_gives_tool_calls() {
        let events = vec![
            tool_use_start(0, "call_a", "search"),
            tool_use_start(1, "call_b", "calc"),
            tool_delta(0, "{\"q\":"),
            tool_delta(1, "{\"n\":"),
            tool_delta(0, "\"rust\"}"),
            tool_delta(1, "42}"),
            content_block_stop(0),
            content_block_stop(1),
            message_stop(StopReason::EndTurn),
            metadata(10, 20, None),
        ];
        let out = run(false, events);
        let deltas: Vec<_> = out
            .iter()
            .filter_map(|r| match r {
                Ok(ModelEvent::ToolCallDelta { call_id, .. }) => Some(call_id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["call_a", "call_b", "call_a", "call_b"]);
        assert_finish_tool_calls(out.last().unwrap());
    }

    /// HAND-AUTHORED: a single named tool block with Metadata before MessageStop and stop value end_turn (SMA-878). No capture shows this order.
    #[test]
    fn end_turn_after_tool_block_metadata_first_gives_tool_calls() {
        let out = run(
            false,
            vec![
                tool_use_start(0, "tu_1", "get_weather"),
                tool_delta(0, r#"{"city":"Berlin"}"#),
                content_block_stop(0),
                metadata(10, 5, None),
                message_stop(StopReason::EndTurn),
            ],
        );
        assert_finish_tool_calls(out.last().unwrap());
    }

    /// HAND-AUTHORED: the existing net_names_unclosed_block_on_finish test with the stop value changed to end_turn (SMA-878).
    #[test]
    fn end_turn_after_tool_block_on_finish_gives_tool_calls() {
        let mut t = StreamTranslator::new(false);
        let mut out = Vec::new();
        for ev in [
            message_start(),
            tool_use_start(0, "tu_1", "get_current_time"),
            message_stop(StopReason::EndTurn),
        ] {
            out.extend(t.consume(ev));
        }
        assert!(out.is_empty(), "{out:?}");
        let fin = t.finish();
        assert_eq!(fin.len(), 2, "{fin:?}");
        assert_named_delta(&fin[0], "tu_1", "get_current_time");
        assert_finish_tool_calls(&fin[1]);
    }

    /// HAND-AUTHORED: the existing net_names_unclosed_block_metadata_after_message_stop test with the stop value changed to end_turn (SMA-878).
    #[test]
    fn net_names_unclosed_block_under_end_turn() {
        let out = run(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "get_current_time"),
                message_stop(StopReason::EndTurn),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(matches!(out[0].as_ref().unwrap(), ModelEvent::Usage { .. }));
        assert_named_delta(&out[1], "tu_1", "get_current_time");
        assert_finish_tool_calls(&out[2]);
    }

    /// HAND-AUTHORED: the existing forbid_tool_calls_turns_a_tool_use_into_an_error test with the stop value changed to end_turn (SMA-878).
    #[test]
    fn forbid_tool_calls_end_turn_yields_err_then_usage() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        let mut out = Vec::new();
        for ev in [
            tool_use_start(0, "tu_1", "get_balance"),
            tool_delta(0, "{}"),
            message_stop(StopReason::EndTurn),
            metadata(3, 4, None),
        ] {
            out.extend(t.consume(ev));
        }
        assert_eq!(out.len(), 2, "got {out:?}");
        match &out[0] {
            Err(e) => assert!(e.to_string().contains("tool_choice is None")),
            other => panic!("expected Err first, got {other:?}"),
        }
        assert!(matches!(out[1], Ok(ModelEvent::Usage { .. })));
        assert!(!out.iter().any(|r| matches!(
            r,
            Ok(ModelEvent::Finish { .. } | ModelEvent::ToolCallDelta { .. })
        )));
    }

    /// SYNTHETIC: shape from the SMA-876 devstral capture of 2026-11-29 (forced structured-output tool, end_turn; not committed).
    #[test]
    fn synthesizing_end_turn_with_only_synthesized_block_stays_stop() {
        let out = run(
            true,
            vec![
                tool_use_start(0, "tu_synth", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, "{\"answer\":"),
                tool_delta(0, "42}"),
                content_block_stop(0),
                message_stop(StopReason::EndTurn),
                metadata(10, 5, None),
            ],
        );
        let texts: Vec<_> = out
            .iter()
            .filter_map(|r| match r {
                Ok(ModelEvent::TokenDelta { text }) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["{\"answer\":", "42}"]);
        assert!(tool_deltas(&out).is_empty(), "{out:?}");
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::Stop
        ));
    }

    /// SYNTHETIC: a real tool block in synthesis mode ends with end_turn (SMA-878). No capture has this shape.
    #[test]
    fn synthesizing_end_turn_with_real_tool_stays_stop() {
        let out = run(
            true,
            vec![
                tool_use_start(0, "tu_1", "get_weather"),
                tool_delta(0, "{}"),
                content_block_stop(0),
                message_stop(StopReason::EndTurn),
                metadata(1, 1, None),
            ],
        );
        assert!(out.iter().all(|r| r.is_ok()), "{out:?}");
        let names: Vec<_> = tool_deltas(&out)
            .into_iter()
            .filter_map(|(n, _)| n)
            .collect();
        assert_eq!(names, vec!["get_weather".to_owned()]);
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::Stop
        ));
    }

    /// SYNTHETIC: a real tool block and the synthesized block in synthesis mode end with end_turn (SMA-878). No capture has this shape.
    #[test]
    fn synthesizing_end_turn_with_both_tools_stays_stop() {
        let out = run(
            true,
            vec![
                tool_use_start(0, "tu_1", "get_weather"),
                tool_delta(0, "{}"),
                content_block_stop(0),
                tool_use_start(1, "tu_2", SYNTHESIZED_TOOL_NAME),
                tool_delta(1, r#"{"a":1}"#),
                content_block_stop(1),
                message_stop(StopReason::EndTurn),
                metadata(1, 1, None),
            ],
        );
        assert!(out.iter().all(|r| r.is_ok()), "{out:?}");
        assert!(out
            .iter()
            .any(|r| matches!(r, Ok(ModelEvent::TokenDelta { text }) if text == r#"{"a":1}"#)));
        let names: Vec<_> = tool_deltas(&out)
            .into_iter()
            .filter_map(|(n, _)| n)
            .collect();
        assert_eq!(names, vec!["get_weather".to_owned()]);
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::Stop
        ));
    }

    /// SYNTHETIC: a closed tool block followed by stop_sequence (SMA-878). No capture has this shape.
    #[test]
    fn stop_sequence_after_tool_block_stays_stop() {
        let out = run(
            false,
            vec![
                tool_use_start(0, "tu_1", "get_weather"),
                tool_delta(0, "{}"),
                content_block_stop(0),
                message_stop(StopReason::StopSequence),
                metadata(1, 1, None),
            ],
        );
        let names: Vec<_> = tool_deltas(&out)
            .into_iter()
            .filter_map(|(n, _)| n)
            .collect();
        assert_eq!(names, vec!["get_weather".to_owned()]);
        assert!(matches!(
            out.last().unwrap().as_ref().unwrap(),
            ModelEvent::Finish { reason } if *reason == FinishReason::Stop
        ));
    }

    /// HAND-AUTHORED: the existing net_does_not_fire_for_other_stop_reasons test with the stop value changed to stop_sequence (SMA-878).
    #[test]
    fn stop_sequence_unclosed_block_emits_no_name() {
        let out = run(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "get_current_time"),
                message_stop(StopReason::StopSequence),
                metadata(10, 5, None),
            ],
        );
        assert!(tool_deltas(&out).is_empty(), "{out:?}");
    }

    /// HAND-AUTHORED: no capture shows this wire shape. No capture has two tool
    /// blocks. Built from the zero-delta stream with two blocks, opened in the
    /// order 2 then 1, and no block stops.
    #[test]
    fn net_names_two_unclosed_blocks_in_index_order() {
        let out = run(
            false,
            vec![
                message_start(),
                tool_use_start(2, "tu_2", "second"),
                tool_use_start(1, "tu_1", "first"),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(
            tool_call_names(&out),
            vec!["first".to_owned(), "second".to_owned()]
        );
        assert_eq!(out.len(), 4, "{out:?}");
        assert_named_delta(&out[1], "tu_1", "first");
        assert_named_delta(&out[2], "tu_2", "second");
        assert_finish_tool_calls(&out[3]);
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Built from the
    /// zero-delta stream with two blocks. Block 0 gets an input delta. Block 1
    /// gets none. Neither block has a stop.
    #[test]
    fn net_skips_a_block_that_already_has_its_name() {
        let out = run(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_0", "named"),
                tool_delta(0, "{}"),
                tool_use_start(1, "tu_1", "unnamed"),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        let deltas = tool_deltas(&out);
        assert_eq!(
            deltas,
            vec![
                (Some("named".to_owned()), "{}".to_owned()),
                (Some("unnamed".to_owned()), String::new()),
            ]
        );
        assert_eq!(
            tool_call_names(&out),
            vec!["named".to_owned(), "unnamed".to_owned()]
        );
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Derived from
    /// tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw (SMA-860)
    /// with the one empty input delta removed and the block stop removed, and a
    /// second `finish` call after the flush.
    #[test]
    fn finish_twice_after_net_flush_is_empty() {
        let mut t = StreamTranslator::new(false);
        for ev in [
            message_start(),
            tool_use_start(0, "tu_1", "get_current_time"),
            message_stop(StopReason::ToolUse),
        ] {
            let _ = t.consume(ev);
        }
        assert_eq!(t.finish().len(), 2);
        assert!(t.finish().is_empty());
    }

    /// HAND-AUTHORED: no capture shows this wire shape. Derived from
    /// tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw (SMA-860)
    /// with the one empty input delta removed and the block stop removed, and a
    /// block stop sent after the net flush.
    #[test]
    fn late_block_stop_after_net_flush_emits_nothing() {
        let mut t = StreamTranslator::new(false);
        for ev in [
            message_start(),
            tool_use_start(0, "tu_1", "get_current_time"),
            message_stop(StopReason::ToolUse),
            metadata(10, 5, None),
        ] {
            let _ = t.consume(ev);
        }
        assert!(t.consume(content_block_stop(0)).is_empty());
    }

    // ── terminal gate (SMA-866) ───────────────────────────────────────────────

    /// Check the `Model::invoke` ordering contract on a whole output: at most
    /// one `Finish`, no item after a `Finish`, and only `Usage` after the
    /// first `Err`.
    fn assert_contract(out: &[Result<ModelEvent, ModelError>]) {
        let finishes = out
            .iter()
            .filter(|r| matches!(r, Ok(ModelEvent::Finish { .. })))
            .count();
        assert!(finishes <= 1, "more than one Finish: {out:?}");
        if let Some(pos) = out
            .iter()
            .position(|r| matches!(r, Ok(ModelEvent::Finish { .. })))
        {
            assert_eq!(pos, out.len() - 1, "item after Finish: {out:?}");
        }
        if let Some(pos) = out.iter().position(|r| r.is_err()) {
            assert!(
                out[pos + 1..]
                    .iter()
                    .all(|r| matches!(r, Ok(ModelEvent::Usage { .. }))),
                "non-Usage item after Err: {out:?}"
            );
        }
    }

    fn feed(
        t: &mut StreamTranslator,
        events: Vec<ConverseStreamOutput>,
    ) -> Vec<Result<ModelEvent, ModelError>> {
        let mut out = Vec::new();
        for ev in events {
            out.extend(t.consume(ev));
        }
        out
    }

    fn assert_usage_then_stop(out: &[Result<ModelEvent, ModelError>]) {
        assert_contract(out);
        assert_eq!(out.len(), 2, "got {out:?}");
        assert!(
            matches!(out[0], Ok(ModelEvent::Usage { .. })),
            "got {out:?}"
        );
        assert!(
            matches!(
                out[1],
                Ok(ModelEvent::Finish {
                    reason: FinishReason::Stop
                })
            ),
            "got {out:?}"
        );
    }

    #[test]
    fn second_message_stop_after_metadata_gives_no_second_finish() {
        let mut t = StreamTranslator::new(false);
        let out = feed(
            &mut t,
            vec![
                message_stop(StopReason::EndTurn),
                metadata(1, 1, None),
                message_stop(StopReason::EndTurn),
            ],
        );
        assert_usage_then_stop(&out);
    }

    #[test]
    fn second_metadata_after_finish_gives_no_usage() {
        let mut t = StreamTranslator::new(false);
        let out = feed(
            &mut t,
            vec![
                message_stop(StopReason::EndTurn),
                metadata(1, 1, None),
                metadata(2, 2, None),
            ],
        );
        assert_usage_then_stop(&out);
    }

    #[test]
    fn metadata_first_second_metadata_gives_no_usage() {
        let mut t = StreamTranslator::new(false);
        let out = feed(
            &mut t,
            vec![
                metadata(1, 1, None),
                message_stop(StopReason::EndTurn),
                metadata(2, 2, None),
            ],
        );
        assert_usage_then_stop(&out);
    }

    #[test]
    fn metadata_first_second_message_stop_gives_no_second_finish() {
        let mut t = StreamTranslator::new(false);
        let out = feed(
            &mut t,
            vec![
                metadata(1, 1, None),
                message_stop(StopReason::EndTurn),
                message_stop(StopReason::ToolUse),
            ],
        );
        assert_usage_then_stop(&out);
    }

    #[test]
    fn refused_tool_start_after_finish_gives_no_err() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        let out = feed(
            &mut t,
            vec![
                message_stop(StopReason::EndTurn),
                metadata(1, 1, None),
                tool_use_start(0, "tu_1", "get_balance"),
            ],
        );
        assert_usage_then_stop(&out);
    }

    #[test]
    fn deltas_after_finish_give_no_item() {
        let mut t = StreamTranslator::new(false);
        let out = feed(
            &mut t,
            vec![
                message_stop(StopReason::EndTurn),
                metadata(1, 1, None),
                text_delta(0, "x"),
                tool_use_start(1, "tu_1", "search"),
                tool_delta(1, "{}"),
                reasoning_delta(2, "r"),
                content_block_stop(1),
            ],
        );
        assert_usage_then_stop(&out);
    }

    #[test]
    fn text_after_refused_tool_call_gives_no_item() {
        let mut t = StreamTranslator::new(false).forbid_tool_calls(true);
        let out = feed(
            &mut t,
            vec![
                tool_use_start(0, "tu_1", "get_balance"),
                text_delta(1, "hi"),
                content_block_stop(1),
                message_stop(StopReason::ToolUse),
                metadata(3, 4, None),
            ],
        );
        assert_contract(&out);
        assert_eq!(out.len(), 2, "got {out:?}");
        assert!(out[0].is_err(), "got {out:?}");
        assert!(
            matches!(out[1], Ok(ModelEvent::Usage { .. })),
            "got {out:?}"
        );
    }

    fn assert_usage_err_usage(out: &[Result<ModelEvent, ModelError>]) {
        assert_contract(out);
        assert_eq!(out.len(), 3, "got {out:?}");
        assert!(
            matches!(out[0], Ok(ModelEvent::Usage { .. })),
            "got {out:?}"
        );
        assert!(out[1].is_err(), "got {out:?}");
        assert!(
            matches!(out[2], Ok(ModelEvent::Usage { .. })),
            "got {out:?}"
        );
    }

    fn both_tool_starts() -> Vec<ConverseStreamOutput> {
        vec![
            tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
            tool_use_start(1, "tu_r", "search"),
        ]
    }

    /// Regression pin, not a RED test: `Usage` after an `Err` must survive (approach A).
    #[test]
    fn both_tools_err_keeps_usage_message_stop_first() {
        let mut t = StreamTranslator::new(true);
        let mut events = both_tool_starts();
        events.extend([
            message_stop(StopReason::ToolUse),
            metadata(1, 1, None),
            metadata(2, 2, None),
        ]);
        let out = feed(&mut t, events);
        assert_usage_err_usage(&out);
        assert!(t.terminal_emitted && !t.finish_emitted);
    }

    /// Regression pin, not a RED test: `Usage` after an `Err` must survive (approach A).
    #[test]
    fn both_tools_err_keeps_usage_metadata_first() {
        let mut t = StreamTranslator::new(true);
        let mut events = both_tool_starts();
        events.extend([
            metadata(1, 1, None),
            message_stop(StopReason::ToolUse),
            metadata(2, 2, None),
        ]);
        let out = feed(&mut t, events);
        assert_usage_err_usage(&out);
    }

    #[test]
    fn both_tools_err_then_second_message_stop_gives_no_second_err() {
        let mut t = StreamTranslator::new(true);
        let mut events = both_tool_starts();
        events.extend([
            message_stop(StopReason::ToolUse),
            metadata(1, 1, None),
            message_stop(StopReason::ToolUse),
        ]);
        let out = feed(&mut t, events);
        assert_contract(&out);
        assert_eq!(out.len(), 2, "got {out:?}");
        assert!(
            matches!(out[0], Ok(ModelEvent::Usage { .. })),
            "got {out:?}"
        );
        assert!(out[1].is_err(), "got {out:?}");
    }

    #[test]
    fn finish_after_terminal_returns_nothing() {
        let mut t = StreamTranslator::new(false);
        t.pending_stop_reason = Some(StopReason::EndTurn);
        t.terminal_emitted = true;
        t.finish_emitted = true;
        assert!(t.finish().is_empty());
    }

    #[test]
    fn every_short_sequence_keeps_the_contract() {
        fn alphabet() -> Vec<ConverseStreamOutput> {
            vec![
                message_stop(StopReason::EndTurn),
                message_stop(StopReason::ToolUse),
                metadata(1, 1, None),
                tool_use_start(1, "tu_1", "search"),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                text_delta(0, "x"),
                tool_delta(1, "{}"),
                content_block_stop(1),
                content_block_stop(0),
            ]
        }
        let n = alphabet().len();
        let mut total = 0;
        for len in 1..=4usize {
            let mut idx = vec![0usize; len];
            loop {
                for mode in 0..4 {
                    for gated in [false, true] {
                        let mut t = match mode {
                            0 => StreamTranslator::new(false),
                            1 => StreamTranslator::new(false).forbid_tool_calls(true),
                            2 => StreamTranslator::new(true),
                            _ => StreamTranslator::new(false).anchor_tool_choice_none(true),
                        };
                        let mut out = Vec::new();
                        for &i in &idx {
                            out.extend(t.consume(alphabet().swap_remove(i)));
                        }
                        if gated {
                            let had_terminal = out
                                .iter()
                                .any(|r| r.is_err() || matches!(r, Ok(ModelEvent::Finish { .. })));
                            let gate_result = t.gate_stream_error(reset());
                            assert_eq!(
                                gate_result.is_some(),
                                !had_terminal,
                                "gate result wrong in mode {mode} for sequence {idx:?}: {out:?}"
                            );
                            if let Some(e) = gate_result {
                                out.push(Err(e));
                            }
                        } else {
                            out.extend(t.finish());
                        }
                        let result = std::panic::catch_unwind(|| assert_contract(&out));
                        assert!(
                            result.is_ok(),
                            "contract broken in mode {mode} (gated {gated}) for sequence {idx:?}: {out:?}"
                        );
                        if mode == 0 {
                            assert!(
                                !out.iter().any(|r| matches!(
                                    r,
                                    Ok(ModelEvent::ToolCallDelta { call_id, .. }) if call_id == "tu_s"
                                )),
                                "tool call delta for the placeholder for sequence {idx:?}: {out:?}"
                            );
                        }
                        if mode == 3 {
                            assert!(
                                !out.iter()
                                    .any(|r| matches!(r, Ok(ModelEvent::ToolCallDelta { .. }))),
                                "tool call delta under the anchor rule for sequence {idx:?}: {out:?}"
                            );
                            assert!(
                                out.iter().all(|r| match r {
                                    Err(ModelError::Transport(m)) => m == "reset",
                                    Err(_) => false,
                                    Ok(_) => true,
                                }),
                                "error other than the gate error under the anchor rule for sequence {idx:?}: {out:?}"
                            );
                        }
                        total += 1;
                    }
                }
                // Advance the odometer.
                let mut pos = len;
                while pos > 0 {
                    pos -= 1;
                    idx[pos] += 1;
                    if idx[pos] < n {
                        break;
                    }
                    idx[pos] = 0;
                    if pos == 0 {
                        pos = usize::MAX;
                        break;
                    }
                }
                if pos == usize::MAX {
                    break;
                }
            }
        }
        assert_eq!(total, 2 * 4 * (9 + 81 + 729 + 6561));
    }

    // ── SMA-881: hold and restore of Nova 1 argument names ────────────────────

    /// Drive a translator that holds the input of `_x_tool` (returned as
    /// `x_tool`) and of the synthesized tool. Both have the declared
    /// arguments `_id` and `_n`.
    fn run_held(
        synth: bool,
        events: Vec<ConverseStreamOutput>,
    ) -> Vec<Result<ModelEvent, ModelError>> {
        let mut t = held_translator(synth);
        events.into_iter().flat_map(|e| t.consume(e)).collect()
    }

    /// Make the translator that `run_held` uses.
    fn held_translator(synth: bool) -> StreamTranslator {
        let id = ArgNameRestore::from_schema(
            "tool 't'",
            &serde_json::json!({"type":"object","properties":{"_id":{"type":"string"},"_n":{"type":"number"}}}),
        )
        .unwrap();
        let names = NameRestore::from_parts(
            &[("x_tool", "_x_tool")],
            vec![("_x_tool", id.clone()), (SYNTHESIZED_TOOL_NAME, id)],
        );
        StreamTranslator::new(synth).tool_names(names)
    }

    /// Parse a JSON text.
    fn json(text: &str) -> serde_json::Value {
        serde_json::from_str(text).unwrap()
    }

    /// Collect the `ToolCallDelta`s of a run as `(call_id, name, args_delta)`.
    fn tool_deltas_by_call(
        out: &[Result<ModelEvent, ModelError>],
    ) -> Vec<(String, Option<String>, String)> {
        out.iter()
            .filter_map(|r| match r {
                Ok(ModelEvent::ToolCallDelta {
                    call_id,
                    name,
                    args_delta,
                }) => Some((call_id.clone(), name.clone(), args_delta.clone())),
                _ => None,
            })
            .collect()
    }

    /// Collect the `TokenDelta` texts of a run.
    fn token_texts(out: &[Result<ModelEvent, ModelError>]) -> Vec<String> {
        out.iter()
            .filter_map(|r| match r {
                Ok(ModelEvent::TokenDelta { text }) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// Assert that the last event is `Finish` with `reason`.
    fn assert_last_finish(out: &[Result<ModelEvent, ModelError>], reason: FinishReason) {
        assert!(
            matches!(
                out.last().unwrap().as_ref().unwrap(),
                ModelEvent::Finish { reason: r } if *r == reason
            ),
            "{out:?}"
        );
    }

    /// Assert that the last two events are `TokenDelta("{}")` then `Finish(Stop)`.
    fn assert_braces_before_stop(out: &[Result<ModelEvent, ModelError>]) {
        let n = out.len();
        assert!(
            matches!(
                &out[n - 2],
                Ok(ModelEvent::TokenDelta { text }) if text == "{}"
            ),
            "{out:?}"
        );
        assert_last_finish(out, FinishReason::Stop);
    }

    /// Whether `"{}"` appears in the `TokenDelta` texts.
    fn has_braces(out: &[Result<ModelEvent, ModelError>]) -> bool {
        token_texts(out).iter().any(|t| t == "{}")
    }

    /// Run a blank synthesized call that ends with `reason`.
    fn run_blank_synth(reason: StopReason) -> Vec<Result<ModelEvent, ModelError>> {
        run(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                content_block_stop(0),
                message_stop(reason),
                metadata(10, 5, None),
            ],
        )
    }

    /// SYNTHETIC: a real tool call, then a blank synthesized block, end with
    /// `end_turn` in synthesis mode (SMA-865). No capture has this shape.
    #[test]
    fn real_tool_and_blank_synthesized_block_end_turn_gives_no_braces() {
        let out = run(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "search"),
                tool_delta(0, r#"{"q":"x"}"#),
                content_block_stop(0),
                tool_use_start(1, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(1, ""),
                content_block_stop(1),
                message_stop(StopReason::EndTurn),
                metadata(10, 5, None),
            ],
        );
        assert!(!has_braces(&out), "{out:?}");
    }

    /// HAND-AUTHORED: the blank delta shape. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn empty_synthesized_delta_gives_braces() {
        let out = run_blank_synth(StopReason::ToolUse);
        assert_eq!(token_texts(&out), vec!["", "{}"]);
        assert_braces_before_stop(&out);
    }

    /// HAND-AUTHORED: the blank delta shape on a held block. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn held_empty_synthesized_delta_gives_braces() {
        let out = run_held(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(token_texts(&out), vec!["{}"]);
        assert_braces_before_stop(&out);
    }

    /// HAND-AUTHORED: a blank synthesized block closes, then a second one
    /// starts and gets no block stop. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor, the block repeated,
    /// and the second block stop removed.
    #[test]
    fn held_restarted_blank_synthesized_without_block_stop_gives_no_braces() {
        let out = run_held(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                content_block_stop(0),
                tool_use_start(0, "tu_s2", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(!has_braces(&out), "{out:?}");
        assert_last_finish(&out, FinishReason::Stop);
    }

    /// HAND-AUTHORED: a blank synthesized block closes, then a second one
    /// starts and gets no block stop. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor, the block repeated,
    /// and the second block stop removed.
    #[test]
    fn restarted_blank_synthesized_without_block_stop_gives_no_braces() {
        let out = run(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                content_block_stop(0),
                tool_use_start(0, "tu_s2", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(!has_braces(&out), "{out:?}");
        assert_last_finish(&out, FinishReason::Stop);
    }

    /// HAND-AUTHORED: a repeated block stop on a held block. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn held_synthesized_input_with_repeated_stop_gives_no_braces() {
        let out = run_held(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, "{\"id\":\"a\"}"),
                content_block_stop(0),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(!has_braces(&out), "{out:?}");
        let texts = token_texts(&out);
        assert_eq!(
            texts.iter().filter(|t| !t.trim().is_empty()).count(),
            1,
            "{out:?}"
        );
    }

    /// HAND-AUTHORED: a held synthesized block that restarts with input after
    /// a blank stop. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn held_synthesized_restart_with_input_gives_no_braces() {
        let out = run_held(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                content_block_stop(0),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, "{\"id\":\"a\"}"),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(!has_braces(&out), "{out:?}");
        assert!(
            token_texts(&out).iter().any(|t| t.contains("_id")),
            "{out:?}"
        );
    }

    /// HAND-AUTHORED: a delta after the block stop. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn late_synthesized_delta_gives_no_braces() {
        let out = run(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                content_block_stop(0),
                tool_delta(0, "{\"a\":1}"),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(!has_braces(&out), "{out:?}");
    }

    /// HAND-AUTHORED: the max_tokens stop reason. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn blank_synthesized_with_max_tokens_gives_no_braces() {
        let out = run_blank_synth(StopReason::MaxTokens);
        assert!(!has_braces(&out), "{out:?}");
        assert_last_finish(&out, FinishReason::Length);
    }

    /// HAND-AUTHORED: the guardrail stop reason. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn blank_synthesized_with_guardrail_gives_no_braces() {
        let out = run_blank_synth(StopReason::GuardrailIntervened);
        assert!(!has_braces(&out), "{out:?}");
        assert_last_finish(&out, FinishReason::ContentFilter);
    }

    /// HAND-AUTHORED: the stop_sequence stop reason. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn blank_synthesized_with_stop_sequence_gives_no_braces() {
        let out = run_blank_synth(StopReason::StopSequence);
        assert!(!has_braces(&out), "{out:?}");
        assert_last_finish(&out, FinishReason::Stop);
    }

    /// HAND-AUTHORED: the end_turn stop reason. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn blank_synthesized_with_end_turn_gives_braces() {
        let out = run_blank_synth(StopReason::EndTurn);
        assert_eq!(token_texts(&out), vec!["", "{}"]);
        assert_braces_before_stop(&out);
    }

    /// HAND-AUTHORED: `Metadata` before `MessageStop`. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn blank_synthesized_metadata_first_gives_braces() {
        let out = run(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                content_block_stop(0),
                metadata(10, 5, None),
                message_stop(StopReason::ToolUse),
            ],
        );
        assert_eq!(token_texts(&out).iter().filter(|t| *t == "{}").count(), 1);
        assert_braces_before_stop(&out);
    }

    /// HAND-AUTHORED: a stream that ends with no `Metadata`. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn blank_synthesized_finish_without_metadata_gives_braces() {
        let mut t = StreamTranslator::new(true);
        let mut out = Vec::new();
        for ev in [
            message_start(),
            tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
            tool_delta(0, ""),
            content_block_stop(0),
            message_stop(StopReason::ToolUse),
        ] {
            out.extend(t.consume(ev));
        }
        out.extend(t.finish());
        assert_braces_before_stop(&out);
    }

    /// HAND-AUTHORED: a stream that ends with no `MessageStop`. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor.
    #[test]
    fn blank_synthesized_without_message_stop_gives_no_braces() {
        let mut t = StreamTranslator::new(true);
        let mut out = Vec::new();
        for ev in [
            message_start(),
            tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
            tool_delta(0, ""),
            content_block_stop(0),
        ] {
            out.extend(t.consume(ev));
        }
        out.extend(t.finish());
        assert!(!has_braces(&out), "{out:?}");
        assert!(
            !out.iter()
                .any(|r| matches!(r, Ok(ModelEvent::Finish { .. }))),
            "{out:?}"
        );
    }

    /// HAND-AUTHORED: a blank synthesized call with no block stop. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the block stop removed and the tool renamed to the synthesized anchor.
    #[test]
    fn blank_synthesized_without_block_stop_gives_no_braces() {
        let out = run(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(!has_braces(&out), "{out:?}");
        assert_last_finish(&out, FinishReason::Stop);
    }

    /// HAND-AUTHORED: a blank synthesized call on a held block with no block
    /// stop. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the block stop removed and the tool renamed to the synthesized anchor.
    #[test]
    fn held_blank_synthesized_without_block_stop_gives_no_braces() {
        let out = run_held(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, ""),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(!has_braces(&out), "{out:?}");
        assert_last_finish(&out, FinishReason::Stop);
    }

    /// HAND-AUTHORED: a text block, then a blank anchor. Derived from
    /// `tests/provider-stream-conformance/fixtures/bedrock/zero_arg_tool_call.raw`
    /// with the tool renamed to the synthesized anchor. The forced path keeps
    /// this shape. The native anchor shape is
    /// `anchor_rule_text_then_blank_anchor_is_malformed`.
    #[test]
    fn synthesizing_text_then_blank_anchor_gives_no_braces() {
        let mut t = StreamTranslator::new(true);
        let mut out = Vec::new();
        for ev in [
            message_start(),
            text_delta(0, "{\"a\":1}"),
            content_block_stop(0),
            tool_use_start(1, "tu_s", SYNTHESIZED_TOOL_NAME),
            tool_delta(1, ""),
            content_block_stop(1),
            message_stop(StopReason::EndTurn),
            metadata(10, 5, None),
        ] {
            out.extend(t.consume(ev));
        }
        assert_eq!(token_texts(&out).concat(), "{\"a\":1}");
        assert!(!has_braces(&out), "{out:?}");
    }

    // ── SMA-847: native anchor request with tool_choice none ─────────────────

    /// Drive a translator for the native anchor request with `tool_choice:
    /// none`. Feed every event, then call `finish()`.
    fn run_anchor_rule(
        forbid: bool,
        events: Vec<ConverseStreamOutput>,
    ) -> Vec<Result<ModelEvent, ModelError>> {
        let mut t = StreamTranslator::new(false)
            .anchor_tool_choice_none(true)
            .forbid_tool_calls(forbid);
        let mut out: Vec<_> = events.into_iter().flat_map(|e| t.consume(e)).collect();
        out.extend(t.finish());
        out
    }

    /// The finish reason of a tool call to `name` under the anchor rule.
    fn malformed(name: &str) -> FinishReason {
        FinishReason::MalformedOutput(format!("tool_use of '{name}' under tool_choice none"))
    }

    /// Whether the run has a `ToolCallDelta`.
    fn has_tool_call_delta(out: &[Result<ModelEvent, ModelError>]) -> bool {
        out.iter()
            .any(|r| matches!(r, Ok(ModelEvent::ToolCallDelta { .. })))
    }

    #[test]
    fn anchor_rule_call_to_the_anchor_is_malformed_output() {
        let out = run_anchor_rule(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, "{\"amount\":1234.56,"),
                tool_delta(0, "\"currency\":\"USD\"}"),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        assert!(token_texts(&out).is_empty(), "{out:?}");
        assert!(tool_call_names(&out).is_empty(), "{out:?}");
        assert!(!has_tool_call_delta(&out), "{out:?}");
        assert!(
            matches!(out[out.len() - 2], Ok(ModelEvent::Usage { .. })),
            "{out:?}"
        );
        assert_last_finish(&out, malformed(SYNTHESIZED_TOOL_NAME));
    }

    #[test]
    fn anchor_rule_call_to_another_tool_names_that_tool() {
        let out = run_anchor_rule(
            false,
            vec![
                tool_use_start(0, "tu_1", "get_balance"),
                tool_delta(0, "{}"),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        assert!(!has_tool_call_delta(&out), "{out:?}");
        assert!(token_texts(&out).is_empty(), "{out:?}");
        assert_last_finish(&out, malformed("get_balance"));
    }

    #[test]
    fn anchor_rule_metadata_first_keeps_usage_before_finish() {
        let out = run_anchor_rule(
            false,
            vec![
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, "{}"),
                metadata(10, 5, None),
                message_stop(StopReason::ToolUse),
            ],
        );
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        assert!(!has_tool_call_delta(&out), "{out:?}");
        assert!(
            matches!(out[out.len() - 2], Ok(ModelEvent::Usage { .. })),
            "{out:?}"
        );
        assert_last_finish(&out, malformed(SYNTHESIZED_TOOL_NAME));
    }

    /// The SMA-865 shape on the native anchor request.
    #[test]
    fn anchor_rule_text_then_blank_anchor_is_malformed() {
        let out = run_anchor_rule(
            false,
            vec![
                message_start(),
                text_delta(0, "{\"a\":1}"),
                content_block_stop(0),
                tool_use_start(1, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(1, ""),
                content_block_stop(1),
                message_stop(StopReason::EndTurn),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(token_texts(&out).concat(), "{\"a\":1}");
        assert!(!has_braces(&out), "{out:?}");
        assert_last_finish(&out, malformed(SYNTHESIZED_TOOL_NAME));
    }

    #[test]
    fn anchor_rule_drops_text_after_the_call() {
        let out = run_anchor_rule(
            false,
            vec![
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                content_block_stop(0),
                text_delta(1, "late"),
                message_stop(StopReason::EndTurn),
                metadata(10, 5, None),
            ],
        );
        assert!(token_texts(&out).is_empty(), "{out:?}");
        assert_last_finish(&out, malformed(SYNTHESIZED_TOOL_NAME));
    }

    #[test]
    fn anchor_rule_text_only_ends_with_stop() {
        let out = run_anchor_rule(
            false,
            vec![
                text_delta(0, "{\"amount\":1}"),
                content_block_stop(0),
                message_stop(StopReason::EndTurn),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(token_texts(&out).concat(), "{\"amount\":1}");
        assert_last_finish(&out, FinishReason::Stop);
    }

    #[test]
    fn anchor_rule_wins_over_forbid_tool_calls() {
        let out = run_anchor_rule(
            true,
            vec![
                tool_use_start(0, "tu_1", "get_balance"),
                tool_delta(0, "{}"),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        assert_last_finish(&out, malformed("get_balance"));
    }

    #[test]
    fn anchor_rule_eof_without_message_stop_gives_no_finish() {
        let out = run_anchor_rule(
            false,
            vec![
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, "{}"),
            ],
        );
        assert!(
            !out.iter()
                .any(|r| matches!(r, Ok(ModelEvent::Finish { .. }))),
            "{out:?}"
        );
        assert!(!has_tool_call_delta(&out), "{out:?}");
        assert!(token_texts(&out).is_empty(), "{out:?}");
    }

    /// HAND-AUTHORED: no capture splits a key across deltas. Built from the
    /// SMA-881 Nova Pro probe shape (`id` for declared `_id`).
    #[test]
    fn held_block_restores_a_key_split_across_deltas() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                tool_delta(0, r#"{"i"#),
                tool_delta(0, r#"d":"a"#),
                tool_delta(0, r#"bc"}"#),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        let deltas = tool_deltas(&out);
        assert_eq!(deltas.len(), 1, "{out:?}");
        assert_eq!(deltas[0].0.as_deref(), Some("_x_tool"));
        assert_eq!(json(&deltas[0].1), serde_json::json!({"_id":"abc"}));
        assert_last_finish(&out, FinishReason::ToolCalls);
    }

    /// HAND-AUTHORED: a held object that needs no rename goes out byte for byte.
    #[test]
    fn held_block_with_no_rename_is_byte_identical() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                tool_delta(0, r#"{"_id":"a","#),
                tool_delta(0, r#""_n":4.50}"#),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        let deltas = tool_deltas(&out);
        assert_eq!(deltas.len(), 1, "{out:?}");
        assert_eq!(deltas[0].1, r#"{"_id":"a","_n":4.50}"#);
    }

    /// HAND-AUTHORED: a tool with no argument map streams its deltas at once.
    #[test]
    fn unheld_block_streams_deltas_at_once() {
        let mut t = held_translator(false);
        let _ = t.consume(message_start());
        let _ = t.consume(tool_use_start(0, "tu_1", "other"));
        let first = t.consume(tool_delta(0, r#"{"a":"#));
        assert_eq!(
            tool_deltas(&first),
            vec![(Some("other".to_owned()), r#"{"a":"#.to_owned())]
        );
        let mut out = first;
        for ev in [
            tool_delta(0, "1}"),
            content_block_stop(0),
            message_stop(StopReason::ToolUse),
            metadata(10, 5, None),
        ] {
            out.extend(t.consume(ev));
        }
        assert_eq!(tool_deltas(&out).len(), 2, "{out:?}");
    }

    /// HAND-AUTHORED: two parallel calls to one held tool with interleaved deltas.
    #[test]
    fn interleaved_held_blocks_keep_their_own_args() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_0", "x_tool"),
                tool_use_start(1, "tu_1", "x_tool"),
                tool_delta(0, r#"{"id":"#),
                tool_delta(1, r#"{"id":"#),
                tool_delta(0, r#""a"}"#),
                tool_delta(1, r#""b"}"#),
                content_block_stop(0),
                content_block_stop(1),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        let deltas = tool_deltas_by_call(&out);
        assert_eq!(deltas.len(), 2, "{out:?}");
        assert_eq!(deltas[0].0, "tu_0");
        assert_eq!(json(&deltas[0].2), serde_json::json!({"_id":"a"}));
        assert_eq!(deltas[1].0, "tu_1");
        assert_eq!(json(&deltas[1].2), serde_json::json!({"_id":"b"}));
    }

    /// HAND-AUTHORED: an unheld block keeps its timing next to a held block.
    #[test]
    fn held_and_unheld_blocks_keep_their_timing() {
        let mut t = held_translator(false);
        let _ = t.consume(message_start());
        let _ = t.consume(tool_use_start(0, "tu_0", "other"));
        let _ = t.consume(tool_use_start(1, "tu_1", "x_tool"));
        let other = t.consume(tool_delta(0, "{}"));
        assert_eq!(
            tool_deltas_by_call(&other),
            vec![("tu_0".to_owned(), Some("other".to_owned()), "{}".to_owned())]
        );
        assert!(t.consume(tool_delta(1, r#"{"id":"a"}"#)).is_empty());
        assert!(t.consume(content_block_stop(0)).is_empty());
        let stop = t.consume(content_block_stop(1));
        let deltas = tool_deltas_by_call(&stop);
        assert_eq!(deltas.len(), 1, "{stop:?}");
        assert_eq!(deltas[0].0, "tu_1");
        assert_eq!(deltas[0].1.as_deref(), Some("_x_tool"));
        assert_eq!(json(&deltas[0].2), serde_json::json!({"_id":"a"}));
    }

    /// HAND-AUTHORED: a held tool whose `_` arguments are all optional can get
    /// no input delta.
    #[test]
    fn held_block_with_zero_deltas_sends_name_with_empty_args() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(
            tool_deltas(&out),
            vec![(Some("_x_tool".to_owned()), String::new())]
        );
    }

    /// HAND-AUTHORED: truncated held input under `max_tokens` goes out as is.
    #[test]
    fn held_block_truncated_under_max_tokens_sends_original_text() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                tool_delta(0, r#"{"id":"ab"#),
                content_block_stop(0),
                message_stop(StopReason::MaxTokens),
                metadata(10, 5, None),
            ],
        );
        assert_eq!(
            tool_deltas(&out),
            vec![(Some("_x_tool".to_owned()), r#"{"id":"ab"#.to_owned())]
        );
        assert_last_finish(&out, FinishReason::Length);
    }

    /// HAND-AUTHORED: a delta after the flush of a held block goes out at once.
    #[test]
    fn late_delta_after_held_flush_goes_out_without_name() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                tool_delta(0, r#"{"id":"a"}"#),
                content_block_stop(0),
                tool_delta(0, "x"),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        let deltas = tool_deltas(&out);
        assert_eq!(deltas.len(), 2, "{out:?}");
        assert_eq!(deltas[0].0.as_deref(), Some("_x_tool"));
        assert_eq!(json(&deltas[0].1), serde_json::json!({"_id":"a"}));
        assert_eq!(deltas[1], (None, "x".to_owned()));
    }

    /// HAND-AUTHORED: terminal-paths row 1 under `tool_use`, with no block stop.
    #[test]
    fn held_block_without_stop_is_flushed_before_tool_calls() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                tool_delta(0, r#"{"id":"a"}"#),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        let deltas = tool_deltas(&out);
        assert_eq!(deltas.len(), 1, "{out:?}");
        assert_eq!(deltas[0].0.as_deref(), Some("_x_tool"));
        assert_eq!(json(&deltas[0].1), serde_json::json!({"_id":"a"}));
        assert!(matches!(
            out[out.len() - 2].as_ref().unwrap(),
            ModelEvent::ToolCallDelta { .. }
        ));
        assert_last_finish(&out, FinishReason::ToolCalls);
    }

    /// HAND-AUTHORED: terminal-paths row 1 under `max_tokens`, with no block stop.
    #[test]
    fn held_block_without_stop_is_flushed_before_length() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                tool_delta(0, r#"{"id":"a"}"#),
                message_stop(StopReason::MaxTokens),
                metadata(10, 5, None),
            ],
        );
        let deltas = tool_deltas(&out);
        assert_eq!(deltas.len(), 1, "{out:?}");
        assert_eq!(deltas[0].0.as_deref(), Some("_x_tool"));
        assert_eq!(json(&deltas[0].1), serde_json::json!({"_id":"a"}));
        assert!(matches!(
            out[out.len() - 2].as_ref().unwrap(),
            ModelEvent::ToolCallDelta { .. }
        ));
        assert_last_finish(&out, FinishReason::Length);
    }

    /// HAND-AUTHORED: terminal-paths row 2. A held block with zero deltas and
    /// no block stop gets no net before `Finish(Length)`.
    #[test]
    fn held_zero_delta_block_without_stop_gets_no_net_before_length() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                message_stop(StopReason::MaxTokens),
                metadata(10, 5, None),
            ],
        );
        assert!(tool_deltas(&out).is_empty(), "{out:?}");
        assert_last_finish(&out, FinishReason::Length);
    }

    /// HAND-AUTHORED: terminal-paths row 2, named case. A held block with zero
    /// deltas and no block stop still gets its name before `Finish(ToolCalls)`.
    #[test]
    fn held_zero_delta_block_without_stop_is_named_before_tool_calls() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        let deltas = tool_deltas(&out);
        assert_eq!(deltas.len(), 1, "{out:?}");
        assert_eq!(deltas[0].0.as_deref(), Some("_x_tool"));
        assert_eq!(deltas[0].1, "");
        assert_last_finish(&out, FinishReason::ToolCalls);
    }

    /// HAND-AUTHORED: terminal-paths row 3. A held synthesized block with no
    /// block stop.
    #[test]
    fn held_synthesized_block_without_stop_is_flushed_before_stop() {
        let out = run_held(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, r#"{"id":"a"}"#),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        let texts = token_texts(&out);
        assert_eq!(texts.len(), 1, "{out:?}");
        assert_eq!(json(&texts[0]), serde_json::json!({"_id":"a"}));
        assert_last_finish(&out, FinishReason::Stop);
    }

    /// HAND-AUTHORED: a delta after the flush of a held synthesized block is a
    /// plain token delta. It is not renamed.
    #[test]
    fn late_delta_after_held_synthesized_flush_is_a_token_delta() {
        let out = run_held(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, r#"{"id":"a"}"#),
                content_block_stop(0),
                tool_delta(0, "x"),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        let texts = token_texts(&out);
        assert_eq!(texts.len(), 2, "{out:?}");
        assert_eq!(json(&texts[0]), serde_json::json!({"_id":"a"}));
        assert_eq!(texts[1], "x");
        assert!(tool_deltas(&out).is_empty(), "{out:?}");
        assert_last_finish(&out, FinishReason::Stop);
    }

    /// HAND-AUTHORED: terminal-paths row 4. EOF with no `MessageStop`.
    #[test]
    fn held_input_is_flushed_on_eof_without_message_stop() {
        let mut t = held_translator(false);
        let mut out = Vec::new();
        for ev in [
            message_start(),
            tool_use_start(0, "tu_1", "x_tool"),
            tool_delta(0, r#"{"id":"a"}"#),
        ] {
            out.extend(t.consume(ev));
        }
        assert!(out.is_empty(), "{out:?}");
        let tail = t.finish();
        let deltas = tool_deltas(&tail);
        assert_eq!(deltas.len(), 1, "{tail:?}");
        assert_eq!(deltas[0].0.as_deref(), Some("_x_tool"));
        assert_eq!(json(&deltas[0].1), serde_json::json!({"_id":"a"}));
        assert!(
            !tail
                .iter()
                .any(|r| matches!(r, Ok(ModelEvent::Finish { .. }))),
            "{tail:?}"
        );
    }

    /// HAND-AUTHORED: terminal-paths row 5. The both-tools error drops the
    /// held input.
    #[test]
    fn held_input_is_dropped_on_both_tools_error() {
        let out = run_held(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                tool_delta(0, r#"{"id":"a"}"#),
                tool_use_start(1, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(1, r#"{"id":"b"}"#),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(out.last().unwrap().is_err(), "{out:?}");
        assert!(tool_deltas(&out).is_empty(), "{out:?}");
        assert!(token_texts(&out).is_empty(), "{out:?}");
    }

    /// HAND-AUTHORED: the placeholder rule drops the held input (SMA-960).
    /// The held block gets no block stop.
    #[test]
    fn held_input_is_dropped_on_a_placeholder_call() {
        let out = run_held(
            false,
            vec![
                message_start(),
                tool_use_start(0, "tu_1", "x_tool"),
                tool_delta(0, r#"{"id":"a"}"#),
                tool_use_start(1, "tu_p", SYNTHESIZED_TOOL_NAME),
                tool_delta(1, "{}"),
                content_block_stop(1),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        assert!(!has_tool_call_delta(&out), "{out:?}");
        assert_last_finish(&out, placeholder_malformed());
    }

    /// HAND-AUTHORED: a synthesized block with a top-level `_id`, split over
    /// two deltas.
    #[test]
    fn synthesized_block_restores_keys_into_one_token_delta() {
        let out = run_held(
            true,
            vec![
                message_start(),
                tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
                tool_delta(0, r#"{"i"#),
                tool_delta(0, r#"d":"a"}"#),
                content_block_stop(0),
                message_stop(StopReason::ToolUse),
                metadata(10, 5, None),
            ],
        );
        let texts = token_texts(&out);
        assert_eq!(texts.len(), 1, "{out:?}");
        assert_eq!(json(&texts[0]), serde_json::json!({"_id":"a"}));
        assert_last_finish(&out, FinishReason::Stop);
    }
}
