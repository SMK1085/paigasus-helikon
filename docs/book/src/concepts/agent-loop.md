# Agent Loop & State Machine

The agent loop is an explicit `enum LoopState`, driven by a pure `transition` function and surfaced as a typed `AgentEvent` stream. The state machine is *data*: `transition` is `async`-free, allocation-light, and never touches IO. An async driver runs the side effects between transitions. This is what makes the loop resumable — a durable runner can persist the state plus the conversation and rehydrate at any transition boundary.

All of this lives in [`paigasus-helikon-core`](https://github.com/SMK1085/paigasus-helikon/tree/main/crates/paigasus-helikon-core).

## The state machine

`LoopState` has one variant per high-level phase:

- `CallingModel { turn, usage }` — about to invoke the model for `turn`.
- `ExecutingTools { calls, turn, usage }` — the model requested tool calls; run them concurrently.
- `ApplyingHandoff { target, transcript, usage }` — delegate to another agent, threading the transcript.
- `Finalizing { turn, usage }` — a constrained turn that asks the model to emit the configured `output_type`.
- `RepairingOutput { turn, usage }` — the one allowed repair turn after a failed structured-output validation.
- `Compacting` — a reserved phase, not yet driven.
- `NeedsApproval { pending }` — terminal. The run stops here when a tool call is deferred. See [Deferred tool calls](./permissions-guardrails-hooks.md#deferred-tool-calls).
- `Done(FinalOutput)` — terminal success.
- `Failed(AgentError)` — terminal failure.

`transition` is the whole machine:

```rust
pub fn transition(
    state: &LoopState,
    input: TransitionInput,
    ctx: &TransitionCtx<'_>,
) -> TransitionOutcome;
```

It takes the current state, the most recent `TransitionInput` (`Start`, `ModelResponse`, or `ToolResults`), and a `TransitionCtx` (the tool defs, `ModelSettings`, `max_turns`, the accumulated `conversation`, the optional `OutputType`, and any handoff descriptors). It returns a `TransitionOutcome`:

```rust
pub struct TransitionOutcome {
    pub next_state: LoopState,
    pub events: Vec<AgentEvent>,
    pub next_action: NextAction,
    pub conversation_appends: Vec<Item>,
}
```

`next_action` tells the driver what side effect to run before the next step:

- `CallModel { request }` — call the model, feed the result back as `TransitionInput::ModelResponse`.
- `ExecuteTools { calls }` — fan out the tool calls, feed outcomes back as `TransitionInput::ToolResults`.
- `Handoff` — read the target/transcript from `ApplyingHandoff` and run the target agent.
- `Terminate` — the state is terminal; stop driving.

A typical run walks `CallingModel → ExecutingTools → CallingModel → … → Done`. Each tool round bumps `turn`; reaching `RunConfig::max_turns` fails the run with `AgentError::MaxTurnsExceeded`. With an `output_type` configured, the loop adds a `Finalizing` (and, on a validation miss, one `RepairingOutput`) turn before `Done`. An agent with an output type, no tools and no handoffs starts with the finalizing turn. An agent with handoffs first gets a normal turn with its transfer tools, as an agent with tools does. After a text answer, the loop adds a user message to the finalizing request. The message asks for the final answer as JSON and gives the name of the schema. Some models reject a request that ends with an assistant message. The message is not an event, and the session does not store it. `RunConfig::max_turns` applies at the `CallingModel` boundary, not to the `Finalizing` call. Thus an agent can finalize after its normal turn reaches the limit. See [Structured Output](./structured-output-builder.md) for that path.

On a `CallingModel` turn, the items decide. If the turn holds a tool call and ends with `FinishReason::Stop` or `FinishReason::ToolCalls`, the loop runs the tool call. Some models end a tool call with a natural stop, for example Devstral on Bedrock with a forced tool choice. The exceptions follow.

An agent can have no tools and no handoffs. If a complete model turn of such an agent holds a tool call, the loop fails the run with `AgentError::ToolCallsWithoutTools { tool_names }`. The tool call does not run. A cut turn, a malformed turn and a turn under `ToolChoice::None` keep their own errors, which the next paragraphs describe. The text is "the agent has no tools and no handoffs, but the model called tools, so the tool calls were not run".

On the Temporal runtime, `AgentError::ToolCallsWithoutTools` arrives as `AgentError::Other` with the same text.

An agent with tools or handoffs does not fail in this way. For an unknown name, it gives the result `unknown tool: <name>`. If the same turn holds a valid transfer call, the handoff runs first, and the unknown call gets no result. The run continues if another turn is available. If the next turn reaches `RunConfig::max_turns`, the run fails with `AgentError::MaxTurnsExceeded` and makes no more model calls.

The run also fails with `AgentError::UnknownToolCallsRepeated { turns, tool_names }` after 3 model turns in sequence that hold only unknown tool calls. The last tool calls do not run. The limit is fixed. An agent with an output type, no tools and no handoffs does not change. On the Temporal runtime, `AgentError::UnknownToolCallsRepeated` arrives as `AgentError::Other` with the same text.

New input, a handoff, a turn-checkpoint `Inject` with at least one part and a turn with a known tool call reset the count. An empty `Inject` adds no item, so it does not reset the count. The Temporal runtime ignores the turn checkpoint. A run with no new input, for example `Runner::resume`, continues the count when the history ends with a tool result. When the history ends with an assistant message, the runner adds the user message "Continue.", so the count starts again.

A model turn can end with `FinishReason::Length` or `FinishReason::ContentFilter` and still hold tool calls. The provider cut that turn, so the tool call arguments can be incomplete. The loop fails the run with `AgentError::ToolCallsNotRun`. No tool call and no handoff from that turn runs. A stream that ended early with tool calls and no `Finish` event fails in the same way, with `finish_reason: None`. A custom `Model` must emit `Finish`.

A model turn can also end with `FinishReason::MalformedOutput`. The provider reports that the model made malformed output or a bad tool call. The loop never runs the tool calls of that turn. If the turn has tool calls, the run fails with `AgentError::ToolCallsNotRun`. If the turn has no tool calls, the run fails with `AgentError::MalformedModelTurn`. To detect a malformed turn, match both errors.

An agent can set `ToolChoice::None` in `ModelSettings::tool_choice`. The model must then not call a tool. If a model turn holds a tool call anyway, the loop fails the run with `AgentError::ToolCallsForbidden { tool_names, .. }`. For a complete turn, it does not matter if the turn ends with `Stop` or `ToolCalls`. No tool call runs. A handoff call does not run either. A turn with no tool call is not affected. To detect a refused or unrun tool call, match these errors:

- `AgentError::ToolCallsForbidden` for a complete turn from most providers.
- `AgentError::Model(ModelError::Other(..))` for Bedrock. Bedrock refuses in its stream with the text "the model called a tool, but tool_choice is None". On Temporal, this refusal arrives as a failure of the `call_model` activity. The refusal happens inside the model stream, so no tool-call turn reaches the workflow.
- `AgentError::ToolCallsNotRun` for a `Length`, `ContentFilter` or `MalformedOutput` turn.
- `AgentError::ToolCallsNotRun { finish_reason: None, .. }` or `AgentError::Other` for a stream with no `Finish` event, tool call arguments that are not complete JSON, or ambiguous tool calls.
- `AgentError::ToolCallsWithoutTools` for an agent with no tools and no handoffs, when `tool_choice` is not `ToolChoice::None`. With `ToolChoice::None`, the loop gives `ToolCallsForbidden` instead.
- `AgentError::Other` on the Temporal runtime. Temporal maps `ToolCallsForbidden`, `ToolCallsNotRun`, `ToolCallsWithoutTools` and `UnknownToolCallsRepeated` to `AgentError::Other`, and keeps the text of the original error.

A finalizing turn for an output type is different. The loop clears `tool_choice` on that turn. A tool call on that turn does not run either. If the driver can reassemble the tool call, the loop sends one repair turn. If the repair turn is valid, the run completes. If the repair turn reaches validation and is invalid, the run fails with `AgentError::InvalidStructuredOutput`. Sometimes the driver cannot reassemble a tool call on either turn, for example because the arguments are not complete JSON. Then the run fails with `AgentError::ToolCallsNotRun` or `AgentError::Other`, and the loop sends no repair turn.

A streaming client can already have received the tool call deltas before `RunFailed`.

A structured-output finalizing turn goes to the repair turn instead, if its tool call arguments parse (see [Structured Output](./structured-output-builder.md)). On the structured-output finalizing and repair turns, the failure arrives as `AgentError::InvalidStructuredOutput`. On the Temporal runtime, both errors arrive as `AgentError::Other` with the same text, and a turn with broken tool call arguments fails inside the `call_model` activity.

## The event stream

`Agent::run` returns a `BoxStream<'static, AgentEvent>`. The outer `Result` only covers failure to *start* the stream; a fatal error mid-run arrives as an `AgentEvent::RunFailed` inside the stream, not as an `Err`.

`AgentEvent` is a single, serializable enum spanning lifecycle, raw deltas, post-aggregation semantic items, transitions, control signals, and terminal outcomes. The variants:

- Lifecycle: `RunStarted { agent }`, `TurnStarted { turn }`.
- Source: `BranchChanged { path }`. It names the branch of a `ParallelAgent` or the node of a `GraphAgent` that sends the events after it. A run without these agents has no such event. See [Events of parallel branches](#events-of-parallel-branches).
- Usage: `ModelUsage { usage }`. The loop emits it once for each model response. It comes after the raw deltas of that response and before its semantic items (`MessageOutput`, `ToolCallItem`, ...) and its terminal event. `usage` is the usage of that one call. The AG-UI endpoints send no frame for it.
- Raw deltas (for low-latency UIs): `TokenDelta { text }`, `ReasoningDelta { text }`, `ToolCallDelta { call_id, name, args_delta }`.
  A provider whose wire format splits a tool name across several deltas buffers
  the fragments, so `name` is `Some` on the first delta the provider can
  establish the whole name from — usually the one carrying the first arguments
  chunk — and `None` on the rest. In those providers, a tool call that never
  carries arguments has its name emitted at end-of-stream.
- Semantic items (carry a full `Item`): `MessageOutput { item }`, `ToolCallItem { item }`, `ToolOutputItem { item }`, `HandoffItem { from, to }`.
- Transitions: `AgentUpdated { agent }`.
- Control: `GuardrailTriggered { kind, info }`, `ApprovalRequested { call_id, tool, args }` (the `args` are the effective arguments; they are redacted when output redaction is on), `PermissionDenied { tool, reason }`, `RepairStarted { attempt }`, `StructuredOutputFailed { schema_errors, final_text }`, `UserMessageInjected { content }`.
- Terminal: `RunCompleted { usage }`, `RunFailed { error }`, `RunDeferred { calls, usage }`, `RunStopped { reason, usage }`. A run ends with exactly one of these. `RunDeferred` means the run stopped on tool calls that wait for a host decision. `RunStopped` means the host stopped the run at a turn boundary through the turn checkpoint. A cancelled run can end its stream with no terminal event. The loop does this when the token fired before a turn starts, a model call, each tool call (and its hook and authorization), a handoff or a resume call. It does this also after a tool batch and after a resume batch that ran while the token fired. It does this also when a model turn streamed with no `Finish` event. It does this also when the model call or its stream returned an error after the token fired. A runner such as `TokioRunner` reports this as `RunError::Cancelled`. If you wrap the `Agent::run` stream in `RunResultStreaming` with no runner, `RunResultStreaming::collect` returns `Ok`.

The raw `TokenDelta` / `ToolCallDelta` events stream as the provider emits them; the `MessageOutput` / `ToolCallItem` / `ToolOutputItem` events carry the same content re-aggregated into a complete `Item` once the turn settles.

A Gemini 3 turn that has only tool calls also yields a `MessageOutput`. Its message holds only provider data (see `Item::is_provider_data_only()`). It has no text. The core runner, the workflow agents, the CLI, AG-UI and the HTTP DTO text output skip such a message. A custom consumer that prints text must skip it too. A tool-only turn on `claude-sonnet-5-5` in which the model thinks gives the same kind of `MessageOutput`, also on Bedrock with thinking turned on, because the thinking text of that model is empty. Adaptive thinking thinks only on some prompts.

## Driving a run to completion

The common case: call `run`, then drain the stream into a `RunResult` with `RunResultStreaming`.

```rust
use paigasus_helikon::core::{
    Agent, AgentInput, LlmAgent, RunContext, RunResultStreaming,
};
use paigasus_helikon::openai::OpenAiModel;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let agent = LlmAgent::builder::<()>()
        .name("budget-assistant")
        .model(OpenAiModel::responses("gpt-6-luna").build()?)
        .instructions("You are a budgeting assistant.")
        .build();

    let ctx: RunContext<()> = RunContext::ephemeral(());

    let input = AgentInput::from_user_text("How am I doing on my dining budget this month?");

    let stream = agent.run(ctx, input).await?;
    let result = RunResultStreaming::new(stream).collect().await?;

    println!("{}", result.final_output);
    Ok(())
}
```

`RunResultStreaming::new(stream).collect().await?` drains every event, returning a `RunResult` whose `final_output: String` is the concatenated text of the *last* `MessageOutput` assistant message, alongside the full `events` vector and aggregated `usage`. A terminal `RunFailed` surfaces as `Err(RunError)`. For structured output, use `collect_typed::<T>()` instead. A run that ends with `RunDeferred` has no completed answer. For such a run, `collect` returns a `RunResult` with `StopReason::Deferred { calls }` in `stop_reason`. Its `final_output` can be non-empty: it keeps the text of an earlier `MessageOutput`, for example "I will ask for approval". That text is not a completed answer. Check `stop_reason` before you use `final_output`. Do not expect an empty string. `collect_typed` returns `AgentError::Incomplete`. A run that ends with `RunStopped` also has no completed answer. For such a run, `collect` returns `StopReason::Stopped { reason }` in `stop_reason`, and `collect_typed` returns `AgentError::Incomplete`. `RunResult.stop_reason` is `StopReason::Completed` for a run that finished.

## Consuming events live

To react as the run unfolds — for example streaming tokens to a console — match on the stream directly instead of collecting:

```rust
use futures_util::StreamExt;
use paigasus_helikon::core::AgentEvent;

let mut stream = agent.run(ctx, input).await?;
while let Some(event) = stream.next().await {
    match event {
        AgentEvent::TokenDelta { text } => print!("{text}"),
        AgentEvent::RunFailed { error } => anyhow::bail!("run failed: {error}"),
        _ => {}
    }
}
```

You can drain the stream yourself and still build a `RunResult` later, or mix the two — `RunResultStreaming::collect` is just one consumer of the same `AgentEvent` stream.

### Events of parallel branches

A `ParallelAgent` and a `GraphAgent` run branches at the same time, so the deltas of two branches can alternate in the stream. The marker `BranchChanged { path }` names the source of all events after it, until the next marker. A path element is the branch key or the node name, for example `["research", "web"]` for a parallel agent in a branch. The empty path is the run itself. On the wire, the marker is `{"type":"branch_changed","path":["research","web"]}`.

`BranchTracker` folds the markers into the path of each event. This example prints each delta with its branch:

```rust
use futures_util::StreamExt;
use paigasus_helikon::core::{AgentEvent, BranchTracker};

let mut stream = agent.run(ctx, input).await?;
let mut branch = BranchTracker::new();
while let Some(event) = stream.next().await {
    if branch.observe(&event) {
        continue; // a marker, and not an event of a branch
    }
    if let AgentEvent::TokenDelta { text } = event {
        println!("[{}] {text}", branch.path().join("/"));
    }
}
```

- Use a new `BranchTracker` for each run, because a cancelled run can end at the path of a branch. This applies also to a WebSocket that carries many runs.
- An event at a path means that all branches below that path ended. The same branch can start again later, for example in a `LoopAgent`.
- The branch keys and the node names are visible to each client that gets the events.
- A custom agent that merges a `ParallelAgent` or a `GraphAgent` with other agents must add its own path element to the markers. The rustdoc of `AgentEvent::BranchChanged` has the full contract and an example.
- A Rust client with an earlier version of the crate cannot parse a `branch_changed` event. Update the client before the server.

## Tuning the loop

`RunConfig` controls the run; pass it through a `Runner`, or set it on the agent via the builder. The knobs:

- `max_turns: u32` — model turns before the loop fails with `MaxTurnsExceeded`. Default `16`. Honored by the core loop driver, including a bare `agent.run()`.
- `parallel_tool_call_limit: Option<NonZeroUsize>` — cap on concurrently-executing tool calls. `None` = unbounded. Honored by the core loop driver.
- `max_agent_depth: u32` — maximum agent-nesting depth across handoff chains and agent-as-tool sub-runs. Default `8`; exceeding it fails with `MaxAgentDepthExceeded`.
- `timeout: Option<Duration>` — wall-clock deadline for the whole run. Honored *only* by a runtime backend such as the [`runtime-tokio`](../reference/crates.md) runner; a bare `agent.run()` has no timer and cannot time out.

The builders are chainable:

```rust
use std::num::NonZeroUsize;
use std::time::Duration;
use paigasus_helikon::core::RunConfig;

let config = RunConfig::new()
    .with_timeout(Duration::from_secs(30))
    .with_parallel_tool_call_limit(NonZeroUsize::new(4).unwrap())
    .with_max_agent_depth(4);
```

Cancellation is *not* a `RunConfig` field — the canonical `CancellationToken` lives on `RunContext`. A terminal event wins over a cancel. The loop ends the run with no terminal event at each point where it checks the token (see the list under "The event stream"). When the run ends with no terminal event and the token fired, a runner reports `RunError::Cancelled`. The exception is a resumed run whose strict session write fails. Then `TokioRunner` reports `RunError::SessionWrite`, and the stream of `run_streamed` ends with a `RunFailed` event for the lost write. This rule also applies when the token fired before the run started. Some steps run before the first check, for example the `OnRunStart` hook and the input guardrails. A step that ends the run with a terminal event still wins. Examples are a guardrail tripwire, an `OnRunStart` deny, `MaxTurnsExceeded` and `RunDeferred`. A cancel after the `Finish` event of the final text turn leaves the run `Completed` only if the agent emits `RunCompleted` before the runner sees the cancel. The agent emits `RunCompleted` after the model stream ends and the output guardrails return, so a cancel while one of these steps is pending ends the run as `RunError::Cancelled`.

A cancel stops each model call, tool call (with its `PreToolUse` hook and its authorization), handoff and workflow child that has not started. A tool batch that ran while the token fired counts as cut. A terminal event that the run already emitted wins over a later cancel. Each check sees a cancel only when the check runs. A cancel from another task after a check passed does not stop the step that follows the check. A tool call that the loop skips gets the result "tool call did not complete (run cancelled/timed out)" in the session that a runner records. A deferred call of a cut batch gets the same result. A resume call that did not run gets "tool call did not run: the run ended before the resume completed". The `tool.execute` span of a call that a cancel check skipped has `paigasus.tool.not_run = true`. A deferred call and a denied call do not have it.

These steps still run after a cancel: the `OnRunStart` hooks and the input guardrails (before the first check), `PostToolUse` and redaction of a tool that started (only if `tool.invoke` returns before a runner drops the stream), the output guardrails after `Finish`, the `OnSubagentStop` hooks, and `OnRunComplete` after a terminal event. `ParallelAgent` and `GraphAgent` can skip `OnSubagentStop` after a cancel. They also drop a child that is not ready. So `OnRunComplete` and `PostToolUse` of that child can also be skipped.

`MaxTurnsExceeded` and `RunDeferred` win only if no cancel came during the batch. A cut last-turn batch ends `Cancelled`, not `MaxTurnsExceeded`. A cut deferral batch ends `Cancelled` and leaves no open deferral. A later resolution of its `deferral_id` gets `RunError::InvalidResume`. A consumer that cancels after the batch, while it handles `ToolOutputItem` or `ApprovalRequested`, still gets `MaxTurnsExceeded` or `RunDeferred`. A tool that cancels its own `ToolContext` token does not end the run. The cancel also does not reach the other calls of the batch or their sub-runs.

A model turn and a workflow child each give a completion signal. A tool gives none. So the outcome depends on the step. A cancel during the final text turn can still end `Completed`, if the model sends `Finish`. A cancel during a tool batch always ends `Cancelled`. A cancel during the last workflow child can still end with the workflow's own terminal event. A cancel during an earlier child ends the run as `Cancelled`. Timeout stays best-effort: a genuine terminal event that already occurred wins over a late timeout.

`TokioRunner` gives the agent a child of the caller's token. A timeout fires the token of the agent, so models and tools see a cancel at the deadline. It does not fire the caller's token. A cancel from inside the run, for example from a hook, still fires the caller's token. After a cancel or at the deadline, the runner stores the events that the agent yields with no wait, for example the flush of a `ParallelAgent` or a `GraphAgent`. A terminal event among them wins over the cancel or the timeout.

## Turn-boundary checkpoint

A host can talk to a run while the run is in progress. For this, set a `TurnCheckpoint<Ctx>` on the `RunContext`. The loop calls it at each turn boundary. The checkpoint is optional. A `RunContext` without a checkpoint behaves as before.

A turn boundary is the point after the tool results of a turn and before the next model call. These points are not boundaries: the first model call, a structured-output final turn, a repair turn, a turn that ends the run with a final answer, and a turn that ends the run with `RunDeferred`. A handoff child loop has its own boundaries.

The checkpoint returns one `CheckpointDecision`:

- `Continue` — call the model as normal.
- `Inject(Vec<ContentPart>)` — add the parts as one user message, then call the model.
- `Stop { reason }` — end the run at this boundary.

```rust
use async_trait::async_trait;
use paigasus_helikon::core::{
    CheckpointDecision, ContentPart, RunContext, TurnBoundary, TurnCheckpoint,
};
use std::sync::{Arc, Mutex};

/// Hands out the newest message of a host inbox at each boundary.
struct InboxCheckpoint {
    inbox: Mutex<Vec<String>>,
}

#[async_trait]
impl TurnCheckpoint<()> for InboxCheckpoint {
    async fn at_boundary(
        &self,
        _ctx: &RunContext<()>,
        _boundary: &TurnBoundary,
    ) -> CheckpointDecision {
        match self.inbox.lock().unwrap().last().cloned() {
            Some(text) => CheckpointDecision::Inject(vec![ContentPart::Text { text }]),
            None => CheckpointDecision::Continue,
        }
    }
}

let checkpoint = Arc::new(InboxCheckpoint {
    inbox: Mutex::new(vec!["Use the savings account.".to_owned()]),
});
let ctx = RunContext::ephemeral(()).with_turn_checkpoint(checkpoint);
```

The checkpoint does not remove the item from the inbox. The host removes it when it sees `UserMessageInjected` in the event stream (see "Commit rule" below). If a guardrail rejects the item, or a cancel ends the run first, the item stays in the inbox. This example needs `Runner::run_streamed`. The stream gives `UserMessageInjected` to the host before the loop reaches the next boundary. `Runner::run` returns the events only when the run ends, so with `run` this checkpoint injects the same item again at each boundary.

### Event order

At a boundary, the loop emits the `ToolOutputItem` events of all tool results first. Then the checkpoint runs. On `Inject`, the loop emits `UserMessageInjected { content }`. Then it emits `TurnStarted` for the next turn. The injected user message always comes after the tool results. It never comes between a tool call and its result.

### Inject rules

- The parts must be user parts: `Text`, `Image` or `Audio`. A `ToolUse`, `ToolResult` or `Reasoning` part fails the run with `AgentError::InvalidInjection`.
- `Inject` with an empty list is the same as `Continue`.
- The input guardrails check the text of the injected content. A guardrail cannot check image or audio parts.
- A guardrail that returns an error (`Err`) counts as a tripwire. The run stops in the same way. An outage of a moderation service therefore stops every run that injects content.
- A guardrail tripwire ends the run with `RunStopped`, not with `RunFailed`. The loop does not emit `UserMessageInjected`. It does not store the rejected content.
- An injected message is one user message. A host with several waiting items merges them into one `Vec<ContentPart>`.
- `SessionRecorder` stores the message as a `SessionEvent::UserMessage`. Later runs of the session see it as a normal user message.

### Commit rule

The run owns the injected content only after `UserMessageInjected` is in the event stream. Before that event, the host owns the content. After that event, the host must not inject the content again. This is true also if the run ends before the model answers.

### Stop rules

`Stop` ends the run with `AgentEvent::RunStopped { reason, usage }` and `StopReason::Stopped`. It is not a failure. All tool calls of the last turn have results. The output guardrails do not run, and no final turn runs. `RunResultStreaming::collect` returns `Ok` with `stop_reason` set to `StopReason::Stopped { reason }` and with the `usage` of `RunStopped`. `final_output` keeps the text of the last assistant message, if there is one. That text is not a final answer, and it did not pass the output guardrails. `collect_typed` returns `AgentError::Incomplete { stop_reason }`.

A guardrail stop has a `GuardrailTriggered` event before `RunStopped`, and no `UserMessageInjected` between them. The text of `reason` alone does not identify a guardrail stop.

`Stop` is best effort. A run that ends with a final answer has no next boundary. A `Stop` decision cannot apply to it. The checkpoint does not run when the next turn would exceed `RunConfig::max_turns`. In that case the run fails with `AgentError::MaxTurnsExceeded`.

### Rules for the checkpoint code

1. Injected content has the trust of a user message. It has more trust than a tool result.
2. Do not write to `ctx.session()` from the checkpoint. The recorder appends the events of the run when the run ends.
3. The wait in `at_boundary` counts against `RunConfig::timeout`. The loop has no separate timeout for it.
4. The runner can drop the stream while `at_boundary` waits. Then the future is dropped. Write `at_boundary` so that it is cancel-safe.
5. Do not cancel the run from the checkpoint. A cancel ends the run as `Cancelled`. Return `Stop` instead.
6. `TokioRunner` stores the session on a best-effort basis. If the store fails, the injected content can be missing from the session, although `UserMessageInjected` was in the stream. A host that needs a guarantee must check the stored session before it delivers the content again.

### Where the checkpoint does not run

- `TemporalRunner` ignores the checkpoint and logs a warning.
- The HTTP runtimes (axum, actix and agentcore) clear the checkpoint on the context that they build. They log a warning if one was set.
- Workflow, swarm and graph sub-agents do not call the checkpoint.
- `AgentAsTool` sub-runs do not call the checkpoint.
- The checkpoint does not run inside a tool call or before the first model call of a run.
