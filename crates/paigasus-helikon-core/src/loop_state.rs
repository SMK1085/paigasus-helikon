//! Explicit state machine for the agent loop.
//!
//! Per ADR *"Explicit `LoopState` enum, not a callback maze"*, the
//! state machine is data: a pure [`transition`] function takes the
//! current state plus the most recent input and returns the next
//! state, the events to emit, and the side effect to perform. Durable
//! runners (Temporal, AgentCore in later tickets) reuse the same
//! function with their own driver.

use crate::{
    AgentError, AgentEvent, ContentPart, FinishReason, Item, ModelRequest, ModelSettings,
    ResponseFormat, TokenUsage, ToolChoice, ToolDef,
};

/// The explicit, observable state of the agent loop.
///
/// One variant per high-level phase. Does **not** derive `Clone`:
/// `Failed(AgentError)` wraps `anyhow::Error` (not `Clone`). The
/// transition function takes input and returns outcome by value; tests
/// use `assert_matches!` on `next_state` instead of equality.
#[derive(Debug)]
#[non_exhaustive]
pub enum LoopState {
    /// About to call the model for turn `turn`.
    CallingModel {
        /// Zero-indexed turn counter.
        turn: u32,
        /// Cumulative token usage of all model turns completed before turn
        /// `turn` (SMA-402); `default()` at turn 0. Folded forward on every
        /// transition; the terminal `Done` / `RunCompleted` carry the grand total.
        usage: TokenUsage,
    },
    /// The model produced tool calls; about to execute them. `turn` is
    /// the turn that produced the calls — the next [`LoopState::CallingModel`]
    /// state will be `turn + 1`.
    ExecutingTools {
        /// The tool calls to execute concurrently.
        calls: Vec<ToolCallRequest>,
        /// The turn that produced these calls.
        turn: u32,
        /// Cumulative token usage of all model turns completed so far —
        /// including the turn that produced these calls (SMA-402). Carried
        /// forward unchanged across tool execution (tools add no tokens).
        usage: TokenUsage,
    },
    /// Handing off to another agent; carries the threaded transcript and the
    /// cumulative usage of all turns completed before the handoff (SMA-324).
    ApplyingHandoff {
        /// Name of the target agent.
        target: String,
        /// Conversation transcript to hand off.
        transcript: Vec<Item>,
        /// Cumulative usage of turns completed before the handoff.
        usage: TokenUsage,
    },
    /// Compacting session history. **Not driveable in SMA-314.**
    Compacting,
    /// Terminal: the run stopped on deferred tool calls that need a later
    /// decision. The full data of each call travels in
    /// [`AgentEvent::RunDeferred`]. Any input on this state fails.
    NeedsApproval {
        /// The tool calls awaiting approval.
        pending: Vec<ToolCallRequest>,
    },
    /// Constrained finalizing turn: the model is asked to emit the
    /// structured output for the configured `output_type`.
    Finalizing {
        /// The turn index that produced this finalizing request.
        turn: u32,
        /// Cumulative token usage of all model turns completed so far,
        /// including the turn that triggered finalizing (SMA-402).
        usage: TokenUsage,
    },
    /// The one allowed repair turn after a failed finalizing validation.
    RepairingOutput {
        /// The turn index of the finalizing turn being repaired.
        turn: u32,
        /// Cumulative token usage of all model turns completed so far,
        /// including the failed finalizing turn (SMA-402).
        usage: TokenUsage,
    },
    /// Terminal: run completed successfully.
    Done(FinalOutput),
    /// Terminal: run failed.
    Failed(AgentError),
}

/// One tool call the model has requested. Pure data.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolCallRequest {
    /// The provider-assigned call id (echoed back in `Item::ToolResult`).
    pub call_id: String,
    /// Tool name (matches [`crate::Tool::name`]).
    pub name: String,
    /// JSON-encoded arguments object.
    pub args: serde_json::Value,
}

/// Outcome of one tool execution. Errors are stringified so the
/// outcome implements `Clone` — `ToolError` carries `anyhow::Error`,
/// which is not `Clone`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolCallOutcome {
    /// The call id this outcome corresponds to.
    pub call_id: String,
    /// Either the tool's content output or a stringified error.
    pub result: Result<Vec<ContentPart>, String>,
}

/// Final assistant content + aggregated token usage at termination.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct FinalOutput {
    /// The terminal assistant content.
    pub content: Vec<ContentPart>,
    /// Aggregated token usage across all turns.
    pub usage: TokenUsage,
}

impl FinalOutput {
    /// Concatenate all `ContentPart::Text` parts. This is the
    /// canonical rendering that feeds `RunResult.final_output` when
    /// `T = String`.
    pub fn as_text(&self) -> String {
        self.content
            .iter()
            .filter_map(|p| match p {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

/// Data fed *into* the next [`transition`] call.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum TransitionInput {
    /// Seeds the loop with the initial conversation.
    Start {
        /// The user's input messages.
        messages: Vec<Item>,
    },
    /// One model turn aggregated.
    ModelResponse {
        /// Items produced this turn (assistant message + tool calls).
        items: Vec<Item>,
        /// Token usage for this turn.
        usage: TokenUsage,
        /// Why the model stopped emitting tokens.
        finish_reason: FinishReason,
    },
    /// All tool calls for one turn have completed.
    ToolResults {
        /// Per-call outcomes.
        outcomes: Vec<ToolCallOutcome>,
    },
    /// The tool calls of one turn have completed, and one or more calls were
    /// deferred. The run stops at this turn boundary.
    ToolResultsWithDeferrals {
        /// Per-call outcomes of the calls that ran (or failed), in call order.
        outcomes: Vec<ToolCallOutcome>,
        /// The deferred calls. `deferred` are the event copies, already redacted.
        deferred: Vec<crate::PendingToolCall>,
    },
}

/// Side effect the async driver must run before the next transition.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum NextAction {
    /// Call the model with this request; produce a `ModelResponse`.
    CallModel {
        /// The request to send.
        request: ModelRequest,
    },
    /// Execute these tool calls concurrently; produce a `ToolResults`, or a
    /// `ToolResultsWithDeferrals` when one or more calls were deferred.
    ExecuteTools {
        /// The calls to fan out.
        calls: Vec<ToolCallRequest>,
    },
    /// The current state is terminal; stop driving.
    Terminate,
    /// Delegate to a handoff target. The driver reads the target, transcript,
    /// and pre-handoff usage from the [`LoopState::ApplyingHandoff`] state.
    Handoff,
}

/// What [`transition`] needs to know about the agent and config for
/// one step. Doesn't carry user `Ctx` — that's the driver's concern.
pub struct TransitionCtx<'a> {
    /// Tool definitions available this run. Pass the same tools that the
    /// driver executes. When `tools` and `handoffs` are both empty, a
    /// tool call on a complete `CallingModel` turn fails the run with
    /// [`AgentError::ToolCallsWithoutTools`].
    ///
    /// [`transition`] reads the earlier tool turns in `conversation` to count
    /// turns with only unknown tool calls. After 3 such turns in sequence the
    /// run fails with [`AgentError::UnknownToolCallsRepeated`]. The driver
    /// must append the items of the current turn before it calls
    /// [`transition`], and must keep the `ToolResult` items, with the
    /// `unknown tool: <name>` text of the executors, in the conversation.
    pub tools: &'a [ToolDef],
    /// Provider-tuning knobs. These settings also drive the
    /// `ToolChoice::None` rule, so a driver must pass the settings it built
    /// the model request with.
    pub model_settings: &'a ModelSettings,
    /// Maximum number of turns before the loop fails.
    pub max_turns: u32,
    /// The driver's accumulated conversation so far. The driver
    /// appends incoming items before calling [`transition`] and passes
    /// the slice in — [`transition`] reads but never mutates.
    ///
    /// [`transition`] reads the earlier tool turns in `conversation` to count
    /// turns with only unknown tool calls. After 3 such turns in sequence the
    /// run fails with [`AgentError::UnknownToolCallsRepeated`]. The driver
    /// must append the items of the current turn before it calls
    /// [`transition`], and must keep the `ToolResult` items, with the
    /// `unknown tool: <name>` text of the executors, in the conversation.
    pub conversation: &'a [Item],
    /// Structured-output type, when the agent configured one. Drives the
    /// constrained finalizing turn and output validation.
    pub output: Option<&'a crate::OutputType>,
    /// Synthetic transfer-tool descriptors, one per handoff candidate. Empty
    /// when the agent has no handoffs. Pass the same handoffs that the driver
    /// executes. When `tools` and `handoffs` are both empty, a tool call on
    /// a complete `CallingModel` turn fails the run with
    /// [`AgentError::ToolCallsWithoutTools`].
    pub handoffs: &'a [crate::HandoffDef],
}

/// One transition step's result. Not `Clone` (carries `LoopState`).
#[derive(Debug)]
pub struct TransitionOutcome {
    /// The state after this step.
    pub next_state: LoopState,
    /// Events to yield through the driver's event stream.
    pub events: Vec<AgentEvent>,
    /// Side effect the driver must run before the next step.
    pub next_action: NextAction,
    /// Items the driver must append to its owned conversation before the
    /// next step (e.g. a finalizing or repair message). Empty in most arms.
    pub conversation_appends: Vec<Item>,
}

/// Pure state-machine step. **No async, no tokio, no IO.**
///
/// Given the current state and the most recent input, produce the
/// next state, the events to emit, and the side effect to perform.
/// Resumable by construction: a durable runner can persist
/// [`LoopState`] plus the accumulated conversation and rehydrate the
/// loop at any transition boundary.
pub fn transition(
    state: &LoopState,
    input: TransitionInput,
    ctx: &TransitionCtx<'_>,
) -> TransitionOutcome {
    let model_usage = match &input {
        TransitionInput::ModelResponse { usage, .. } => Some(*usage),
        _ => None,
    };
    let mut outcome = transition_inner(state, input, ctx);
    if let Some(usage) = model_usage {
        outcome.events.insert(0, AgentEvent::ModelUsage { usage });
    }
    outcome
}

fn transition_inner(
    state: &LoopState,
    input: TransitionInput,
    ctx: &TransitionCtx<'_>,
) -> TransitionOutcome {
    match (state, input) {
        // Max turns reached at the CallingModel boundary → fail fast.
        (LoopState::CallingModel { turn, .. }, _) if *turn >= ctx.max_turns => TransitionOutcome {
            next_state: LoopState::Failed(AgentError::MaxTurnsExceeded(ctx.max_turns)),
            events: vec![AgentEvent::RunFailed {
                error: format!("max turns ({}) exceeded", ctx.max_turns),
            }],
            next_action: NextAction::Terminate,
            conversation_appends: Vec::new(),
        },
        // Start seeds the loop: emit TurnStarted, request CallModel.
        (LoopState::CallingModel { turn, usage: prior }, TransitionInput::Start { .. })
            if *turn < ctx.max_turns =>
        {
            match ctx.output {
                Some(out) if ctx.tools.is_empty() && ctx.handoffs.is_empty() => {
                    let request = ModelRequest {
                        messages: ctx.conversation.to_vec(),
                        tools: Vec::new(),
                        model_settings: constrained_settings(ctx.model_settings, out),
                    };
                    TransitionOutcome {
                        next_state: LoopState::Finalizing {
                            turn: *turn,
                            usage: *prior,
                        },
                        events: vec![AgentEvent::TurnStarted { turn: *turn }],
                        next_action: NextAction::CallModel { request },
                        conversation_appends: Vec::new(),
                    }
                }
                _ => {
                    let request = ModelRequest {
                        messages: ctx.conversation.to_vec(),
                        tools: turn_tools(ctx),
                        model_settings: ctx.model_settings.clone(),
                    };
                    TransitionOutcome {
                        next_state: LoopState::CallingModel {
                            turn: *turn,
                            usage: *prior,
                        },
                        events: vec![AgentEvent::TurnStarted { turn: *turn }],
                        next_action: NextAction::CallModel { request },
                        conversation_appends: Vec::new(),
                    }
                }
            }
        }
        // A turn that ends with malformed output must not run its tool calls
        // and is not a valid final answer. Fail the run. With a tool call the
        // error names the calls that did not run; without one it says the turn
        // was malformed.
        (
            LoopState::CallingModel { .. },
            TransitionInput::ModelResponse {
                items,
                finish_reason: reason @ FinishReason::MalformedOutput(_),
                ..
            },
        ) => {
            let tool_names = tool_call_names(&items);
            let err = if tool_names.is_empty() {
                AgentError::MalformedModelTurn {
                    finish_reason: reason,
                }
            } else {
                AgentError::ToolCallsNotRun {
                    finish_reason: Some(reason),
                    tool_names,
                }
            };
            fail_turn(&items, err)
        }
        // A turn cut by the token limit or the content filter must not run
        // its tool calls: the arguments may be truncated. The turn is one
        // unit, so a handoff call is held back too. Fail the run instead.
        (
            LoopState::CallingModel { .. },
            TransitionInput::ModelResponse {
                items,
                finish_reason: reason @ (FinishReason::Length | FinishReason::ContentFilter),
                ..
            },
        ) if items.iter().any(|i| matches!(i, Item::ToolCall { .. })) => {
            let err = AgentError::ToolCallsNotRun {
                finish_reason: Some(reason),
                tool_names: tool_call_names(&items),
            };
            fail_turn(&items, err)
        }
        // `ToolChoice::None` means the model must not call a tool. If it does,
        // fail the run and run no call. A handoff call is a tool call, so it is
        // blocked too: the turn is one unit. Invariant: the request for this
        // turn was built from `ctx.model_settings`. A per-turn override must
        // keep the request and `ctx.model_settings` equal.
        (LoopState::CallingModel { .. }, TransitionInput::ModelResponse { items, .. })
            if ctx.model_settings.tool_choice == Some(ToolChoice::None)
                && items.iter().any(|i| matches!(i, Item::ToolCall { .. })) =>
        {
            let err = AgentError::ToolCallsForbidden {
                tool_names: tool_call_names(&items),
            };
            fail_turn(&items, err)
        }
        // An agent with no tools and no handoffs cannot run a tool call. Fail
        // the run and run no call. Invariant: the driver passes the same tools
        // and handoffs to `TransitionCtx` that it executes. An agent with an
        // output type, no tools and no handoffs never reaches this arm: its
        // `Start` goes to `Finalizing`.
        (LoopState::CallingModel { .. }, TransitionInput::ModelResponse { items, .. })
            if ctx.tools.is_empty()
                && ctx.handoffs.is_empty()
                && items.iter().any(|i| matches!(i, Item::ToolCall { .. })) =>
        {
            let err = AgentError::ToolCallsWithoutTools {
                tool_names: tool_call_names(&items),
            };
            fail_turn(&items, err)
        }
        // The model called only unknown tools on 3 turns in sequence. Fail the
        // run and run no call. Invariant: the driver appends the current turn to
        // `ctx.conversation` before it calls `transition()`, and keeps the
        // `ToolResult` items with the text of the executors. If it does not, the
        // count stays at 1 and this arm never fires.
        (LoopState::CallingModel { .. }, TransitionInput::ModelResponse { items, .. })
            if unknown_only_turns(&items, ctx) >= UNKNOWN_TOOL_TURN_LIMIT =>
        {
            let err = AgentError::UnknownToolCallsRepeated {
                turns: UNKNOWN_TOOL_TURN_LIMIT,
                tool_names: tool_call_names(&items),
            };
            fail_turn(&items, err)
        }
        // Model produced tool calls → fan out to ExecutingTools.
        (
            LoopState::CallingModel { turn, usage: prior },
            TransitionInput::ModelResponse { items, usage, .. },
        ) if items.iter().any(|i| matches!(i, Item::ToolCall { .. })) => {
            // Handoff takes precedence over regular tool calls (first wins).
            if let Some(target) = items.iter().find_map(|i| match i {
                Item::ToolCall { name, .. } => ctx
                    .handoffs
                    .iter()
                    .find(|h| &h.tool_name == name)
                    .map(|h| h.target.clone()),
                _ => None,
            }) {
                let total = accumulate(*prior, usage);
                let mut events: Vec<AgentEvent> = Vec::new();
                for item in &items {
                    match item {
                        Item::AssistantMessage { .. } => {
                            events.push(AgentEvent::MessageOutput { item: item.clone() });
                        }
                        Item::ToolCall { name, .. }
                            if ctx.handoffs.iter().any(|h| &h.tool_name == name) =>
                        {
                            events.push(AgentEvent::ToolCallItem { item: item.clone() });
                        }
                        _ => {}
                    }
                }
                return TransitionOutcome {
                    next_state: LoopState::ApplyingHandoff {
                        target,
                        transcript: thread_handoff_transcript(ctx.conversation),
                        usage: total,
                    },
                    events,
                    next_action: NextAction::Handoff,
                    conversation_appends: Vec::new(),
                };
            }
            // (existing ExecutingTools logic continues unchanged below)
            let mut events: Vec<AgentEvent> = Vec::new();
            let mut calls: Vec<ToolCallRequest> = Vec::new();
            for item in &items {
                match item {
                    Item::AssistantMessage { .. } => {
                        events.push(AgentEvent::MessageOutput { item: item.clone() });
                    }
                    Item::ToolCall {
                        call_id,
                        name,
                        args,
                    } => {
                        events.push(AgentEvent::ToolCallItem { item: item.clone() });
                        calls.push(ToolCallRequest {
                            call_id: call_id.clone(),
                            name: name.clone(),
                            args: args.clone(),
                        });
                    }
                    _ => {}
                }
            }
            TransitionOutcome {
                next_state: LoopState::ExecutingTools {
                    calls: calls.clone(),
                    turn: *turn,
                    usage: accumulate(*prior, usage),
                },
                events,
                next_action: NextAction::ExecuteTools { calls },
                conversation_appends: Vec::new(),
            }
        }
        // Model produced a response with no tool calls → either issue a
        // constrained finalizing turn (output set) or terminate (no output).
        (
            LoopState::CallingModel { turn, usage: prior },
            TransitionInput::ModelResponse { items, usage, .. },
        ) if !items.iter().any(|i| matches!(i, Item::ToolCall { .. })) => {
            let total = accumulate(*prior, usage);
            let mut events: Vec<AgentEvent> = items
                .iter()
                .filter(|i| matches!(i, Item::AssistantMessage { .. }))
                .cloned()
                .map(|item| AgentEvent::MessageOutput { item })
                .collect();

            match ctx.output {
                Some(out) => {
                    // Phase 2: issue one constrained finalizing turn (real tools
                    // withdrawn; the prior unconstrained answer stays in context).
                    // The finalizing call is a distinct model invocation, so it
                    // gets its own turn number (the unconstrained turn already
                    // emitted `TurnStarted { turn }`).
                    // The request ends with a user message, because some models
                    // reject a request that ends with an assistant message. The
                    // driver also appends the message to its conversation, so a
                    // repair request does not hold two assistant messages in a row.
                    let finalizing_turn = *turn + 1;
                    let msg = finalizing_message(&out.name);
                    let mut messages = ctx.conversation.to_vec();
                    messages.push(msg.clone());
                    let request = ModelRequest {
                        messages,
                        tools: Vec::new(),
                        model_settings: constrained_settings(ctx.model_settings, out),
                    };
                    events.push(AgentEvent::TurnStarted {
                        turn: finalizing_turn,
                    });
                    TransitionOutcome {
                        next_state: LoopState::Finalizing {
                            turn: finalizing_turn,
                            usage: total,
                        },
                        events,
                        next_action: NextAction::CallModel { request },
                        conversation_appends: vec![msg],
                    }
                }
                None => {
                    let content = last_assistant_content(&items);
                    events.push(AgentEvent::RunCompleted { usage: total });
                    TransitionOutcome {
                        next_state: LoopState::Done(FinalOutput {
                            content,
                            usage: total,
                        }),
                        events,
                        next_action: NextAction::Terminate,
                        conversation_appends: Vec::new(),
                    }
                }
            }
        }
        // Tool results with deferred calls → stop at this turn boundary. This
        // arm comes before any max-turns check: the deferral wins over
        // `MaxTurnsExceeded`, and a resume gets a new turn budget.
        (
            LoopState::ExecutingTools {
                calls,
                usage: prior,
                ..
            },
            TransitionInput::ToolResultsWithDeferrals { outcomes, deferred },
        ) => {
            let mut events: Vec<AgentEvent> = outcomes
                .into_iter()
                .map(|o| AgentEvent::ToolOutputItem {
                    item: Item::ToolResult {
                        call_id: o.call_id,
                        content: o
                            .result
                            .unwrap_or_else(|e| vec![ContentPart::Text { text: e }]),
                    },
                })
                .collect();
            events.extend(deferred.iter().map(|p| AgentEvent::ApprovalRequested {
                call_id: p.call_id().to_owned(),
                tool: p.tool().to_owned(),
                args: p.args().clone(),
            }));
            let pending: Vec<ToolCallRequest> = calls
                .iter()
                .filter(|c| deferred.iter().any(|p| p.call_id() == c.call_id))
                .cloned()
                .collect();
            events.push(AgentEvent::RunDeferred {
                calls: deferred,
                usage: *prior,
            });
            TransitionOutcome {
                next_state: LoopState::NeedsApproval { pending },
                events,
                next_action: NextAction::Terminate,
                conversation_appends: Vec::new(),
            }
        }
        // Tool results complete → bump turn and ask the model again.
        (
            LoopState::ExecutingTools {
                turn, usage: prior, ..
            },
            TransitionInput::ToolResults { outcomes },
        ) => {
            let next_turn = turn + 1;
            let mut events: Vec<AgentEvent> = outcomes
                .into_iter()
                .map(|o| AgentEvent::ToolOutputItem {
                    item: Item::ToolResult {
                        call_id: o.call_id,
                        content: o
                            .result
                            .unwrap_or_else(|e| vec![ContentPart::Text { text: e }]),
                    },
                })
                .collect();
            if next_turn >= ctx.max_turns {
                events.push(AgentEvent::RunFailed {
                    error: format!("max turns ({}) exceeded", ctx.max_turns),
                });
                return TransitionOutcome {
                    next_state: LoopState::Failed(AgentError::MaxTurnsExceeded(ctx.max_turns)),
                    events,
                    next_action: NextAction::Terminate,
                    conversation_appends: Vec::new(),
                };
            }
            events.push(AgentEvent::TurnStarted { turn: next_turn });
            let request = ModelRequest {
                messages: ctx.conversation.to_vec(),
                tools: turn_tools(ctx),
                model_settings: ctx.model_settings.clone(),
            };
            TransitionOutcome {
                next_state: LoopState::CallingModel {
                    turn: next_turn,
                    usage: *prior,
                },
                events,
                next_action: NextAction::CallModel { request },
                conversation_appends: Vec::new(),
            }
        }
        // Finalizing: validate the model's structured output.
        (
            LoopState::Finalizing { turn, usage: prior },
            TransitionInput::ModelResponse {
                items,
                usage,
                finish_reason,
            },
        ) => {
            let Some(out) = ctx.output else {
                return TransitionOutcome {
                    next_state: LoopState::Failed(AgentError::Other(anyhow::anyhow!(
                        "Finalizing state without output type"
                    ))),
                    events: vec![AgentEvent::RunFailed {
                        error: "internal: Finalizing without output type".to_owned(),
                    }],
                    next_action: NextAction::Terminate,
                    conversation_appends: Vec::new(),
                };
            };
            let total = accumulate(*prior, usage);
            let mut events: Vec<AgentEvent> = items
                .iter()
                .filter(|i| matches!(i, Item::AssistantMessage { .. }))
                .cloned()
                .map(|item| AgentEvent::MessageOutput { item })
                .collect();
            let content = last_assistant_content(&items);
            let has_tool_call = items.iter().any(|i| matches!(i, Item::ToolCall { .. }));

            let mut errors: Vec<String> = Vec::new();
            errors.extend(malformed_error(&finish_reason));
            if has_tool_call {
                errors.push("model called a tool on the constrained finalizing turn".to_owned());
            }
            let validation = if errors.is_empty() {
                validate_terminal(out, &content)
            } else {
                Err(errors)
            };

            match validation {
                Ok(()) => {
                    events.push(AgentEvent::RunCompleted { usage: total });
                    TransitionOutcome {
                        next_state: LoopState::Done(FinalOutput {
                            content,
                            usage: total,
                        }),
                        events,
                        next_action: NextAction::Terminate,
                        conversation_appends: Vec::new(),
                    }
                }
                Err(schema_errors) => {
                    let msg = repair_message(&out.name, &schema_errors);
                    let mut messages = ctx.conversation.to_vec();
                    messages.push(msg.clone());
                    let request = ModelRequest {
                        messages,
                        tools: Vec::new(),
                        model_settings: constrained_settings(ctx.model_settings, out),
                    };
                    events.push(AgentEvent::RepairStarted { attempt: 1 });
                    TransitionOutcome {
                        next_state: LoopState::RepairingOutput {
                            turn: *turn,
                            usage: total,
                        },
                        events,
                        next_action: NextAction::CallModel { request },
                        conversation_appends: vec![msg],
                    }
                }
            }
        }
        // RepairingOutput: one allowed repair turn — success → Done, failure → Failed.
        (
            LoopState::RepairingOutput { usage: prior, .. },
            TransitionInput::ModelResponse {
                items,
                usage,
                finish_reason,
            },
        ) => {
            let Some(out) = ctx.output else {
                return TransitionOutcome {
                    next_state: LoopState::Failed(AgentError::Other(anyhow::anyhow!(
                        "RepairingOutput state without output type"
                    ))),
                    events: vec![AgentEvent::RunFailed {
                        error: "internal: RepairingOutput without output type".to_owned(),
                    }],
                    next_action: NextAction::Terminate,
                    conversation_appends: Vec::new(),
                };
            };
            let total = accumulate(*prior, usage);
            let mut events: Vec<AgentEvent> = items
                .iter()
                .filter(|i| matches!(i, Item::AssistantMessage { .. }))
                .cloned()
                .map(|item| AgentEvent::MessageOutput { item })
                .collect();
            let content = last_assistant_content(&items);
            let has_tool_call = items.iter().any(|i| matches!(i, Item::ToolCall { .. }));

            let mut errors: Vec<String> = Vec::new();
            errors.extend(malformed_error(&finish_reason));
            if has_tool_call {
                errors.push("model called a tool on the repair turn".to_owned());
            }
            let validation = if errors.is_empty() {
                validate_terminal(out, &content)
            } else {
                Err(errors)
            };

            match validation {
                Ok(()) => {
                    events.push(AgentEvent::RunCompleted { usage: total });
                    TransitionOutcome {
                        next_state: LoopState::Done(FinalOutput {
                            content,
                            usage: total,
                        }),
                        events,
                        next_action: NextAction::Terminate,
                        conversation_appends: Vec::new(),
                    }
                }
                Err(schema_errors) => {
                    let final_text = flatten_text(&content);
                    events.push(AgentEvent::StructuredOutputFailed {
                        schema_errors: schema_errors.clone(),
                        final_text: final_text.clone(),
                    });
                    events.push(AgentEvent::RunFailed {
                        error: "invalid structured output after one repair attempt".to_owned(),
                    });
                    TransitionOutcome {
                        next_state: LoopState::Failed(AgentError::InvalidStructuredOutput {
                            schema_errors,
                            final_text,
                        }),
                        events,
                        next_action: NextAction::Terminate,
                        conversation_appends: Vec::new(),
                    }
                }
            }
        }
        // The unreachable `Compacting` variant surfaces NotImplemented and Terminates.
        // Any input on the terminal `NeedsApproval` falls to the catch-all below.
        (LoopState::Compacting, _) => not_implemented("compaction"),
        // Other cases land in subsequent tasks.
        (s, i) => TransitionOutcome {
            next_state: LoopState::Failed(AgentError::Other(anyhow::anyhow!(
                "invalid transition: {s:?} ← {i:?}"
            ))),
            events: vec![AgentEvent::RunFailed {
                error: format!("invalid transition: {s:?} ← {i:?}"),
            }],
            next_action: NextAction::Terminate,
            conversation_appends: Vec::new(),
        },
    }
}

/// Helper to surface `NotImplemented` for deferred-variant transitions.
fn not_implemented(feature: &'static str) -> TransitionOutcome {
    TransitionOutcome {
        next_state: LoopState::Failed(AgentError::NotImplemented { feature }),
        events: vec![AgentEvent::RunFailed {
            error: format!("not yet implemented: {feature}"),
        }],
        next_action: NextAction::Terminate,
        conversation_appends: Vec::new(),
    }
}

/// Fold one turn's final usage into the running cross-turn total (SMA-402).
/// `TokenUsage` is `Copy`; returns the new cumulative total.
fn accumulate(prior: TokenUsage, this_turn: TokenUsage) -> TokenUsage {
    let mut total = prior;
    total.add(this_turn);
    total
}

/// Build constrained model settings for a finalizing/repair turn: inject the
/// `output_type`-derived `response_format` (raw schema, strict mode) and clear
/// any caller tool_choice (Anthropic forces its own synthesized tool).
fn constrained_settings(base: &ModelSettings, output: &crate::OutputType) -> ModelSettings {
    let mut s = base.clone();
    s.response_format = Some(ResponseFormat::JsonSchema {
        name: output.name.clone(),
        schema: output.schema.as_value().clone(),
        strict: true,
    });
    s.tool_choice = None;
    s
}

/// Concatenate `ContentPart::Text` parts (the structured output arrives as text
/// on both providers).
fn flatten_text(content: &[ContentPart]) -> String {
    content
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

/// The number of turns in sequence with only unknown tool calls after which
/// the run fails with `AgentError::UnknownToolCallsRepeated`.
const UNKNOWN_TOOL_TURN_LIMIT: u32 = 3;

/// True when the earlier call `call_id` named `name` got the executors' result
/// for an unknown tool: exactly one text part, `unknown tool: <name>`.
///
/// `results` is the group of `ToolResult` items that directly follows the
/// call's own turn. Only that group is searched, because call ids can repeat
/// across turns. No matching result in the group means the call is known.
fn is_recorded_unknown(results: &[Item], call_id: &str, name: &str) -> bool {
    results.iter().any(|i| match i {
        Item::ToolResult {
            call_id: id,
            content,
        } if id == call_id => {
            matches!(
                content.as_slice(),
                [ContentPart::Text { text }] if *text == format!("unknown tool: {name}")
            )
        }
        _ => false,
    })
}

/// The number of model turns in sequence, at the end of the conversation, in
/// which every tool call is unknown. The current turn (`items`) counts. The
/// result is 0 when `items` holds no tool call or a known call, else 1 to
/// `UNKNOWN_TOOL_TURN_LIMIT`.
///
/// A call of the current turn is known when `ctx.tools` or `ctx.handoffs` name
/// it. A call of an earlier turn is unknown only when its recorded
/// `ToolResult`, in the result group that directly follows its turn, is the
/// executors' unknown-tool text. The walk fails open: a
/// conversation that does not end with the current turn gives 1.
fn unknown_only_turns(items: &[Item], ctx: &TransitionCtx<'_>) -> u32 {
    let mut any_call = false;
    for item in items {
        if let Item::ToolCall { name, .. } = item {
            any_call = true;
            let known = ctx.tools.iter().any(|t| &t.name == name)
                || ctx.handoffs.iter().any(|h| &h.tool_name == name);
            if known {
                return 0;
            }
        }
    }
    if !any_call {
        return 0;
    }
    let conv = ctx.conversation;
    // The current turn is the segment after the last `ToolResult`.
    let Some(last_result) = conv
        .iter()
        .rposition(|i| matches!(i, Item::ToolResult { .. }))
    else {
        return 1;
    };
    let trailing = &conv[last_result + 1..];
    let is_input = |i: &Item| matches!(i, Item::UserMessage { .. } | Item::System { .. });
    if trailing.iter().any(is_input) {
        return 1;
    }
    // The trailing segment must hold the calls of the current turn. If it does
    // not, the driver did not append the current turn. Fail open.
    let call_ids = |items: &[Item]| -> Vec<String> {
        items
            .iter()
            .filter_map(|i| match i {
                Item::ToolCall { call_id, .. } => Some(call_id.clone()),
                _ => None,
            })
            .collect()
    };
    if call_ids(trailing) != call_ids(items) {
        return 1;
    }
    let earlier = &conv[..=last_result];
    // Split `earlier` into segments. Each segment ends before a group of
    // consecutive `ToolResult` items.
    let mut segments: Vec<(&[Item], &[Item])> = Vec::new();
    let mut start = 0;
    let mut idx = 0;
    while idx < earlier.len() {
        if matches!(earlier[idx], Item::ToolResult { .. }) {
            let results_start = idx;
            while idx < earlier.len() && matches!(earlier[idx], Item::ToolResult { .. }) {
                idx += 1;
            }
            segments.push((&earlier[start..results_start], &earlier[results_start..idx]));
            start = idx;
        } else {
            idx += 1;
        }
    }
    let mut count = 1;
    for (segment, results) in segments.iter().rev() {
        if count >= UNKNOWN_TOOL_TURN_LIMIT {
            break;
        }
        let mut has_call = false;
        for item in *segment {
            if let Item::ToolCall { call_id, name, .. } = item {
                has_call = true;
                if !is_recorded_unknown(results, call_id, name) {
                    return count;
                }
            }
        }
        if !has_call {
            break;
        }
        count += 1;
        if segment.iter().any(is_input) {
            break;
        }
    }
    count.min(UNKNOWN_TOOL_TURN_LIMIT)
}

/// Names of the tool calls in a model turn, in order.
fn tool_call_names(items: &[Item]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            Item::ToolCall { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

/// Fail the run for a model turn: emit its assistant messages, then
/// `RunFailed`. No tool call runs and no item joins the conversation.
fn fail_turn(items: &[Item], err: AgentError) -> TransitionOutcome {
    let mut events: Vec<AgentEvent> = items
        .iter()
        .filter(|i| matches!(i, Item::AssistantMessage { .. }))
        .cloned()
        .map(|item| AgentEvent::MessageOutput { item })
        .collect();
    events.push(AgentEvent::RunFailed {
        error: err.to_string(),
    });
    TransitionOutcome {
        next_state: LoopState::Failed(err),
        events,
        next_action: NextAction::Terminate,
        conversation_appends: Vec::new(),
    }
}

/// The error text for a provider-reported malformed turn, or `None`.
fn malformed_error(finish_reason: &FinishReason) -> Option<String> {
    match finish_reason {
        FinishReason::MalformedOutput(raw) => {
            Some(format!("the provider reported malformed output ({raw})"))
        }
        _ => None,
    }
}

/// Parse + validate terminal text against the output type.
/// `Ok(())` on success; `Err(schema_errors)` otherwise (non-JSON included).
fn validate_terminal(
    output: &crate::OutputType,
    content: &[ContentPart],
) -> Result<(), Vec<String>> {
    let text = flatten_text(content);
    let value: serde_json::Value = match serde_json::from_str(text.trim()) {
        Ok(v) => v,
        Err(e) => return Err(vec![format!("response was not valid JSON: {e}")]),
    };
    output.validate(&value)
}

/// The user message that asks for the final answer as JSON. It names the
/// schema only. The schema itself goes in `response_format`.
fn finalizing_message(name: &str) -> Item {
    let text = format!(
        "Give your final answer as a JSON value that matches the `{name}` schema. \
         Reply with ONLY the JSON value — no prose, no code fences."
    );
    Item::UserMessage {
        content: vec![ContentPart::Text { text }],
    }
}

/// Synthesize the one repair instruction sent back to the model.
fn repair_message(name: &str, errors: &[String]) -> Item {
    let text = format!(
        "Your previous response did not match the required `{name}` schema. \
         Errors: {}. Reply with ONLY a JSON value matching the schema — \
         no prose, no code fences.",
        errors.join("; ")
    );
    Item::UserMessage {
        content: vec![ContentPart::Text { text }],
    }
}

/// The last `AssistantMessage` content in a list of items.
fn last_assistant_content(items: &[Item]) -> Vec<ContentPart> {
    items
        .iter()
        .rev()
        .find_map(|i| match i {
            Item::AssistantMessage { content, .. } => Some(content.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The synthetic `ToolDef` the model sees for one handoff (no arguments — the
/// conversation is the payload).
fn handoff_tool_def(def: &crate::HandoffDef) -> ToolDef {
    ToolDef::new(
        def.tool_name.clone(),
        def.description.clone(),
        serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    )
}

/// Real tools + synthetic transfer tools, for an unconstrained model turn.
fn turn_tools(ctx: &TransitionCtx<'_>) -> Vec<ToolDef> {
    let mut tools = ctx.tools.to_vec();
    tools.extend(ctx.handoffs.iter().map(handoff_tool_def));
    tools
}

/// Thread the parent transcript for a handoff target: drop the leading
/// `System` and **all** tool calls/results (they reference tools the target
/// does not define), keep user + assistant-text items, and append a transfer
/// note so the target has routing context and the transcript is never empty.
pub(crate) fn thread_handoff_transcript(conversation: &[Item]) -> Vec<Item> {
    let mut out: Vec<Item> = conversation
        .iter()
        .filter(|i| {
            !matches!(
                i,
                Item::System { .. } | Item::ToolCall { .. } | Item::ToolResult { .. }
            )
        })
        .cloned()
        .collect();
    out.push(Item::UserMessage {
        content: vec![ContentPart::Text {
            text: "You are now handling a transferred conversation. \
                   Continue assisting the user."
                .to_owned(),
        }],
    });
    out
}
