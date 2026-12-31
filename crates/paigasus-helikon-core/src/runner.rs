//! The [`Runner`] trait and its carrier types.
//!
//! The runner is the durability seam (per ADR-6): swappable between
//! ephemeral tokio (`paigasus-helikon-runtime-tokio`), durable Temporal
//! (`paigasus-helikon-runtime-temporal`), and AWS AgentCore
//! (`paigasus-helikon-runtime-agentcore`).

use std::num::NonZeroUsize;
use std::time::Duration;

use async_trait::async_trait;

use crate::{
    Agent, AgentError, AgentEvent, AgentInput, ContentPart, FailureSlot, Item, RunContext,
};

/// Pluggable execution backend.
///
/// `Runner` is object-safe: all methods accept `&dyn Agent<Ctx>` rather
/// than a generic `<A: Agent<Ctx>>` parameter, which keeps the trait
/// vtable-friendly while remaining compatible with both concrete and
/// trait-object agent references.
///
/// See ADR-6 (*Library + pluggable Runner trait*).
///
/// # Example
///
/// ```
/// use async_trait::async_trait;
/// use futures_core::stream::BoxStream;
/// use futures_util::stream::empty;
/// use paigasus_helikon_core::{
///     Agent, AgentEvent, AgentInput, RunConfig, RunContext, RunError,
///     RunResult, RunResultStreaming, Runner,
/// };
///
/// struct NoopRunner;
///
/// #[async_trait]
/// impl Runner<()> for NoopRunner {
///     async fn run(
///         &self,
///         _agent: &(dyn Agent<()> + '_),
///         _ctx: RunContext<()>,
///         _input: AgentInput,
///         _config: RunConfig,
///     ) -> Result<RunResult, RunError> {
///         Ok(RunResult::default())
///     }
///
///     async fn run_streamed(
///         &self,
///         _agent: &(dyn Agent<()> + '_),
///         _ctx: RunContext<()>,
///         _input: AgentInput,
///         _config: RunConfig,
///     ) -> Result<RunResultStreaming, RunError> {
///         let stream: BoxStream<'static, AgentEvent> = Box::pin(empty());
///         Ok(RunResultStreaming::new(stream))
///     }
/// }
/// ```
#[async_trait]
pub trait Runner<Ctx>: Send + Sync
where
    Ctx: Send + Sync + 'static,
{
    /// Run the agent to completion and return the aggregated result.
    ///
    /// **With a `Session`** (always present on [`RunContext`]): the runner loads
    /// persisted history at start and seeds the conversation as
    /// [`seed_conversation`]`(history, input.messages)`, so `input` is the *new
    /// turn* — the session owns history. When `input` holds no new turn, the
    /// runner adds the user message "Continue." at the end in two cases.
    /// In the first case, the history ends with an assistant message.
    /// In the second case, the history holds only `System` items, for example
    /// after a `CompactingSession` summary. The run's events are persisted at
    /// exit. To continue with no new turn (or to retry a failed run without
    /// re-appending the user message), use [`Runner::resume`].
    ///
    /// **The returned future must be polled to completion for the run's events to
    /// be persisted.** Finalization happens inside this future, so — as with any
    /// future — dropping it early cancels the work still in flight, including the
    /// session write, and the turn is lost. A caller that cannot guarantee it will
    /// poll to completion (an HTTP handler whose client may disconnect, say) should
    /// drive the run on a detached task and await its result over a channel, rather
    /// than awaiting it inline.
    ///
    /// **Conversely, this future issues the session write before it resolves**, so
    /// callers may treat its resolution as an ordering barrier: the finalize step is
    /// ordered before `run` returns, not left in flight behind it. This is what makes
    /// "detach and await the result over a channel" a sufficient remedy for the hazard
    /// above. Note this is an ordering guarantee, not a durability one: persistence is
    /// best-effort, so an implementation may log rather than propagate an append
    /// failure, and a run that fails before the agent starts never reaches finalize at
    /// all. There are two strict cases. A run that ends with `RunDeferred` and a run
    /// that resumes deferred tool calls must not lose the write. On an append failure
    /// they return [`RunError::SessionWrite`]: the session lost the deferral, or the
    /// results of calls that may have run.
    ///
    /// **Deferred tool calls.** A run whose input has resolutions, or whose session has
    /// open deferrals ([`crate::open_deferrals`]), resumes the deferred calls. The
    /// runner validates the request with [`crate::ResumePlan::from_events`] before the
    /// agent starts. An invalid request returns [`RunError::InvalidResume`], and the
    /// runner records nothing. A runner that does not support resume must reject a run
    /// on a session with open deferrals (use [`crate::open_deferrals`]). Otherwise its
    /// run puts a user message after a `ToolCall` that has no result.
    ///
    /// **One writer per session at a time.** The host must make sure of this (for
    /// example with a lease). Two resumes of one session at the same time can both run
    /// an approved tool.
    ///
    /// **Cancellation/timeout is best-effort and loses to a genuine terminal
    /// event that already occurred.** If the run reaches a terminal
    /// (`RunCompleted`/`RunFailed`/`RunDeferred`/`RunStopped`) before — or in the same poll as — a cancel or
    /// timeout, the runner reports that real outcome (`Ok`, or the structured
    /// `Err(RunError::Agent(..))`), not `Err(RunError::Cancelled)` /
    /// `Err(RunError::Timeout)`. The cancel/timeout wins only when it aborted the
    /// run in-flight, before any terminal event. A terminal event that the agent
    /// yields with no wait after the deadline or the cancel also wins. A caller
    /// therefore cannot assume
    /// "I called `cancel()` ⇒ I get `Cancelled`".
    /// Implementors must apply this rule via [`effective_interrupt`] rather
    /// than re-deriving it; [`RunInterrupt`] names the two boundary interrupts.
    async fn run(
        &self,
        agent: &(dyn Agent<Ctx> + '_),
        ctx: RunContext<Ctx>,
        input: AgentInput,
        config: RunConfig,
    ) -> Result<RunResult, RunError>;

    /// Run the agent and return a streaming result handle.
    ///
    /// Session loading/seeding matches [`Runner::run`]. **The returned stream
    /// must be driven to its terminal for the run's events to be persisted:** a
    /// consumer that drops the stream early may skip the finalize step and leave
    /// a partial turn (or nothing) written. In the two strict cases of
    /// [`Runner::run`] (a run that defers or resumes), the `TokioRunner` replaces the
    /// terminal event with `RunFailed` ("session write failed: ...") when an append
    /// fails. It does this also when the run was cancelled or timed out. It records
    /// the error in a [`SessionWriteSlot`], so [`RunResultStreaming::collect`] returns
    /// [`RunError::SessionWrite`], as [`Runner::run`] does. The `TemporalRunner` and
    /// the HTTP runtimes do not support deferred tool calls. They have no strict
    /// case, so they do not make this replacement.
    ///
    /// The same cancellation precedence as [`Runner::run`] applies: once a real
    /// terminal event has been yielded, a late cancel/timeout does not append a
    /// second, synthetic terminal — the stream ends after the real one.
    /// Gate the synthetic terminal on [`effective_interrupt`], and build it with
    /// [`RunInterrupt::terminal_event`] rather than assembling the frame by hand.
    async fn run_streamed(
        &self,
        agent: &(dyn Agent<Ctx> + '_),
        ctx: RunContext<Ctx>,
        input: AgentInput,
        config: RunConfig,
    ) -> Result<RunResultStreaming, RunError>;

    /// Resume a run from the session's persisted history with no new input.
    ///
    /// Equivalent to [`Runner::run`] with an empty [`AgentInput`]: the runner
    /// loads the conversation from `ctx.session()` and continues it. Use this to
    /// continue a multi-turn session, or to retry a failed run without
    /// re-appending the previous turn's user message. (With a `Session` present,
    /// [`Runner::run`]'s `input` is the *new turn*; the session owns history.)
    ///
    /// When the history ends with an assistant message, or holds only
    /// [`Item::System`] items, the first request ends with the user message
    /// "Continue.". The session does not store this message. See
    /// [`seed_conversation`].
    ///
    /// The empty input has no resolutions. So on a session with open deferred
    /// tool calls, this returns [`RunError::InvalidResume`]. To resume deferred
    /// calls, use [`Runner::run`] with an input that resolves each open call.
    async fn resume(
        &self,
        agent: &(dyn Agent<Ctx> + '_),
        ctx: RunContext<Ctx>,
        config: RunConfig,
    ) -> Result<RunResult, RunError> {
        self.run(agent, ctx, AgentInput::new(), config).await
    }

    /// Streaming counterpart of [`Runner::resume`]: resumes from session
    /// history with no new input and returns a streaming result handle instead
    /// of an aggregated [`RunResult`].
    ///
    /// As with [`Runner::resume`], a session with open deferred tool calls
    /// gives [`RunError::InvalidResume`]. When the history ends with an
    /// assistant message, or holds only [`Item::System`] items, the first
    /// request ends with the user message "Continue.". The session does not
    /// store it. See [`seed_conversation`].
    async fn resume_streamed(
        &self,
        agent: &(dyn Agent<Ctx> + '_),
        ctx: RunContext<Ctx>,
        config: RunConfig,
    ) -> Result<RunResultStreaming, RunError> {
        self.run_streamed(agent, ctx, AgentInput::new(), config)
            .await
    }
}

/// Per-run configuration.
///
/// SMA-314 shipped `max_turns`; SMA-321 added `timeout` and
/// `parallel_tool_call_limit`. Cancellation is intentionally *not* a field
/// here — the canonical token lives on [`crate::RunContext`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RunConfig {
    /// `[driver-scoped]` Maximum number of model turns before the loop fails
    /// with [`crate::AgentError::MaxTurnsExceeded`]. Honored by the core loop
    /// driver, including on a bare `agent.run()` with no runner. Default `16`.
    pub max_turns: u32,
    /// `[runner-scoped]` Wall-clock deadline for the whole run. Honored ONLY by
    /// a runtime backend (e.g. `TokioRunner`); a bare `agent.run()` cannot time
    /// out (core has no timer). `None` = no deadline.
    pub timeout: Option<Duration>,
    /// `[driver-scoped]` Cap on concurrently-executing tool calls. Honored by
    /// the core loop driver. `None` = unbounded (today's behavior).
    pub parallel_tool_call_limit: Option<NonZeroUsize>,
    /// `[driver-scoped]` Maximum agent-nesting depth across **both** handoff
    /// chains and `AgentAsTool` sub-runs. Each nested agent run increments the
    /// depth; exceeding this fails with
    /// [`crate::AgentError::MaxAgentDepthExceeded`]. Default `8`.
    pub max_agent_depth: u32,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            max_turns: 16,
            timeout: None,
            parallel_tool_call_limit: None,
            max_agent_depth: 8,
        }
    }
}

impl RunConfig {
    /// Construct a default config (`max_turns = 16`).
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the wall-clock run deadline. Honored by a runtime backend (e.g. `TokioRunner`).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Cap the number of tool calls executed concurrently. Honored by the core loop driver.
    pub fn with_parallel_tool_call_limit(mut self, limit: NonZeroUsize) -> Self {
        self.parallel_tool_call_limit = Some(limit);
        self
    }

    /// Set the maximum agent-nesting depth (handoff + agent-as-tool). Honored by the core loop driver.
    pub fn with_max_agent_depth(mut self, depth: u32) -> Self {
        self.max_agent_depth = depth;
        self
    }
}

/// The aggregated outcome of a non-streaming [`Runner::run`].
///
/// Generic over the structured-output type. The default `T = String`
/// makes the common case ergonomic; structured-output callers build
/// `RunResult<MyStruct>` via [`RunResult::parse_final`].
#[derive(Debug, Default, Clone)]
#[non_exhaustive]
pub struct RunResult<T = String> {
    /// The model's final assistant output, deserialized into `T`. For
    /// the default `T = String` this is the literal text.
    ///
    /// Check `stop_reason` before you use this field. On a run that did not
    /// complete (`StopReason::Deferred` or `StopReason::Stopped`), it holds
    /// the text of the last assistant message, if any. That text is not a
    /// final answer, and it did not pass the output guardrails.
    pub final_output: T,
    /// Every [`AgentEvent`] emitted during the run, in order. In a run with a
    /// `ParallelAgent` or a `GraphAgent`, the [`AgentEvent::BranchChanged`]
    /// markers are here too. A [`crate::BranchTracker`] gives the path of each
    /// event.
    pub events: Vec<AgentEvent>,
    /// Aggregated token usage across every turn of the run.
    pub usage: TokenUsage,
    /// The usage of the last model call of the run. `None` when the run made
    /// no model call. The input tokens of the last call show how full the
    /// context window was at the end of the run. All fields are zero when the
    /// provider did not report usage for that call. Workflow agents
    /// (Sequential, Parallel, Loop) forward the usage of their sub-agents. For
    /// them the value is the usage of the model call that finished last. For a
    /// `ParallelAgent` that is the call that finished last in any branch.
    pub last_call_usage: Option<TokenUsage>,
    /// Why the run stopped. A deferred run carries the pending tool calls. A
    /// run that the turn checkpoint stopped carries the stop reason.
    ///
    /// When output redaction is on, the args of these calls are the redacted
    /// copy. Do not use them to run or to hash a call. The stored
    /// `SessionEvent::ToolDeferred` events hold the raw effective args. They
    /// are the source of truth for the resume.
    pub stop_reason: crate::StopReason,
}

impl RunResult<String> {
    /// Deserialize `final_output` into `T`, producing a typed
    /// [`RunResult`].
    ///
    /// The `T: JsonSchema` bound is the marker that the caller has
    /// configured structured output upstream — without it,
    /// `parse_final` is just a JSON parse over unstructured text.
    ///
    /// Check `stop_reason` first: a deferred or stopped run has no final
    /// output to parse. The parsed result keeps `stop_reason`.
    pub fn parse_final<T>(self) -> Result<RunResult<T>, serde_json::Error>
    where
        T: serde::de::DeserializeOwned + schemars::JsonSchema,
    {
        let final_output = serde_json::from_str::<T>(&self.final_output)?;
        Ok(RunResult {
            final_output,
            events: self.events,
            usage: self.usage,
            last_call_usage: self.last_call_usage,
            stop_reason: self.stop_reason,
        })
    }
}

/// Streaming counterpart of [`RunResult`].
///
/// Wraps the unified [`crate::AgentEvent`] stream emitted by an agent
/// and offers an `async fn collect` that drains the stream into a
/// `RunResult<String>`. Callers may consume `events` directly for raw
/// streaming.
pub struct RunResultStreaming {
    /// The event stream produced by the agent's run.
    pub events: futures_core::stream::BoxStream<'static, crate::AgentEvent>,
    /// Side-channel carrying the run's terminal structured [`AgentError`], when
    /// a runner wired one in via [`RunResultStreaming::with_failure`]. Read only
    /// after the stream is fully drained. `None` for a bare
    /// [`RunResultStreaming::new`], in which case `collect` falls back to the
    /// string error from [`AgentEvent::RunFailed`].
    failure: Option<FailureSlot>,
    /// Side-channel carrying a lost session write, when a runner wired one in
    /// via [`RunResultStreaming::with_session_write`].
    session_write: Option<SessionWriteSlot>,
    /// Side-channel carrying a typed [`RunError`], when a runner wired one in
    /// via [`RunResultStreaming::with_run_error`].
    run_error: Option<RunErrorSlot>,
}

/// A shared slot where a runner records a session write that failed.
///
/// A run that defers or resumes deferred tool calls must not lose its write.
/// When the append fails, the runner records the error here and ends the
/// stream with `RunFailed`. Then [`RunResultStreaming::collect`] returns
/// [`RunError::SessionWrite`] with the recorded error, before any other
/// result.
#[derive(Clone, Default)]
pub struct SessionWriteSlot(std::sync::Arc<std::sync::Mutex<Option<crate::SessionError>>>);

impl SessionWriteSlot {
    /// Make an empty slot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the error of a failed session write.
    pub fn set(&self, err: crate::SessionError) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
    }

    /// Take the recorded error, if any.
    pub(crate) fn take(&self) -> Option<crate::SessionError> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

impl std::fmt::Debug for SessionWriteSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set = self.0.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        f.debug_struct("SessionWriteSlot")
            .field("error", &set)
            .finish()
    }
}

/// A shared slot where a runner records a typed error of a run.
///
/// A [`FailureSlot`] holds only an [`AgentError`]. A runner that must report a
/// different [`RunError`] records it here and ends the stream with `RunFailed`.
/// See [`RunResultStreaming::with_run_error`].
#[derive(Clone, Default)]
pub struct RunErrorSlot(std::sync::Arc<std::sync::Mutex<Option<RunError>>>);

impl RunErrorSlot {
    /// Make an empty slot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the error of a failed run.
    pub fn set(&self, err: RunError) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
    }

    /// Take the recorded error, if any.
    pub(crate) fn take(&self) -> Option<RunError> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

impl std::fmt::Debug for RunErrorSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set = self.0.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        f.debug_struct("RunErrorSlot").field("error", &set).finish()
    }
}

impl RunResultStreaming {
    /// Wrap an event stream with no structured-error side-channel. `collect`
    /// then surfaces failures as the opaque string from `RunFailed`.
    pub fn new(events: futures_core::stream::BoxStream<'static, crate::AgentEvent>) -> Self {
        Self {
            events,
            failure: None,
            session_write: None,
            run_error: None,
        }
    }

    /// Attach the slot where the runner records a failed session write.
    ///
    /// After the stream is drained, a recorded error wins over every other
    /// result: [`RunResultStreaming::collect`] returns
    /// [`RunError::SessionWrite`], and [`RunResultStreaming::collect_typed`]
    /// returns [`AgentError::Session`] with the recorded error.
    #[must_use]
    pub fn with_session_write(mut self, slot: SessionWriteSlot) -> Self {
        self.session_write = Some(slot);
        self
    }

    /// Attach the slot where the runner records a typed [`RunError`].
    ///
    /// `collect` and `collect_typed` read the slot only after a
    /// [`AgentEvent::RunFailed`] event. The first of these results wins:
    ///
    /// 1. A lost session write (see [`RunResultStreaming::with_session_write`]).
    /// 2. The error in this slot.
    /// 3. The error of the agent (see [`RunResultStreaming::with_failure`]).
    /// 4. In `collect_typed` only, [`AgentError::InvalidStructuredOutput`] from
    ///    its event.
    /// 5. The text of the `RunFailed` event.
    ///
    /// [`RunResultStreaming::collect`] returns the recorded error unchanged.
    /// [`RunResultStreaming::collect_typed`] returns the inner error of
    /// [`RunError::Agent`], [`RunError::SessionWrite`] and [`RunError::Other`].
    /// It returns each other variant as an [`AgentError::Other`] that holds the
    /// [`RunError`].
    #[must_use]
    pub fn with_run_error(mut self, slot: RunErrorSlot) -> Self {
        self.run_error = Some(slot);
        self
    }

    /// Take a recorded run error. Call only after the stream is drained.
    fn take_run_error(&self) -> Option<RunError> {
        self.run_error.as_ref().and_then(RunErrorSlot::take)
    }

    /// Take a recorded session-write error. Call only after the stream is drained.
    fn take_session_write(&self) -> Option<crate::SessionError> {
        self.session_write.as_ref().and_then(SessionWriteSlot::take)
    }

    /// Wrap an event stream together with the [`FailureSlot`] the agent records
    /// its terminal structured [`AgentError`] into, so `collect` /
    /// `collect_typed` surface `RunError::Agent` / the real `AgentError` instead
    /// of the opaque string.
    pub fn with_failure(
        events: futures_core::stream::BoxStream<'static, crate::AgentEvent>,
        failure: FailureSlot,
    ) -> Self {
        Self {
            events,
            failure: Some(failure),
            session_write: None,
            run_error: None,
        }
    }

    /// Drain the stream and aggregate into a `RunResult<String>`.
    ///
    /// `final_output` is the concatenated text from the *last*
    /// `AgentEvent::MessageOutput { item: AssistantMessage }`. In multi-turn
    /// flows, each new assistant message resets `final_output`, ensuring
    /// the result is the terminal assistant output, not intermediate text.
    /// Structured-output callers go through `RunResult::<String>::parse_final::<T>()`
    /// (SMA-313).
    ///
    /// A terminal `AgentEvent::RunDeferred` sets `stop_reason` to
    /// `StopReason::Deferred`, and a terminal `AgentEvent::RunStopped` sets it
    /// to `StopReason::Stopped`. Both return `Ok` with the usage of the
    /// terminal event, unless the runner recorded a failed strict session write
    /// (see [`RunResultStreaming::with_session_write`]). A recorded write error
    /// wins: `collect` then returns `Err(RunError::SessionWrite)`.
    ///
    /// A failed run gives a [`RunError`]. The sources of this error have an
    /// order, which is on [`RunResultStreaming::with_run_error`].
    pub async fn collect(mut self) -> Result<RunResult, RunError> {
        use futures_util::stream::StreamExt;
        let mut events = Vec::new();
        let mut final_output = String::new();
        let mut usage = crate::TokenUsage::default();
        let mut last_call_usage: Option<crate::TokenUsage> = None;
        let mut stop_reason = crate::StopReason::Completed;
        // Capture the RunFailed string but keep draining: state-machine failures
        // record their structured error AFTER yielding RunFailed, so the slot is
        // only guaranteed populated once the stream ends.
        let mut failed: Option<String> = None;

        while let Some(ev) = self.events.next().await {
            match &ev {
                // A message with only provider data has no text. Skip it, so it
                // does not clear the text of an earlier message.
                crate::AgentEvent::MessageOutput {
                    item: item @ crate::Item::AssistantMessage { content, .. },
                } if !item.is_provider_data_only() => {
                    final_output.clear();
                    for part in content {
                        if let crate::ContentPart::Text { text } = part {
                            final_output.push_str(text);
                        }
                    }
                }
                crate::AgentEvent::ModelUsage { usage: u } => last_call_usage = Some(*u),
                crate::AgentEvent::RunCompleted { usage: u } => usage = *u,
                crate::AgentEvent::RunDeferred { calls, usage: u } => {
                    usage = *u;
                    stop_reason = crate::StopReason::Deferred {
                        calls: calls.clone(),
                    };
                }
                crate::AgentEvent::RunStopped { reason, usage: u } => {
                    usage = *u;
                    stop_reason = crate::StopReason::Stopped {
                        reason: reason.clone(),
                    };
                }
                crate::AgentEvent::RunFailed { error } => {
                    failed = Some(error.clone());
                }
                _ => {}
            }
            events.push(ev);
        }

        if let Some(e) = self.take_session_write() {
            return Err(RunError::SessionWrite(e));
        }
        if let Some(err_msg) = failed {
            if let Some(err) = self.take_run_error() {
                return Err(err);
            }
            if let Some(err) = self.failure.as_ref().and_then(FailureSlot::take) {
                return Err(RunError::Agent(err));
            }
            return Err(RunError::Other(anyhow::anyhow!(err_msg)));
        }

        Ok(RunResult {
            final_output,
            events,
            usage,
            last_call_usage,
            stop_reason,
        })
    }

    /// Drain the stream and deserialize the terminal assistant text into `T`.
    ///
    /// The terminal output is the concatenated text of the last
    /// [`AgentEvent::MessageOutput`]. On a correctly configured structured run
    /// the agent loop has already validated that text against `T`, so the parse
    /// here is expected to succeed; if it fails (e.g. `collect_typed` is called
    /// on a plain-text run), the parse error surfaces as [`AgentError::Other`].
    /// A failed run gives an [`AgentError`]. The sources of this error have an
    /// order, which is on [`RunResultStreaming::with_run_error`]. An error that
    /// a runner recorded comes before the error of the agent. If no slot has an
    /// error, an [`AgentEvent::StructuredOutputFailed`] event gives
    /// [`AgentError::InvalidStructuredOutput`], and else the text of
    /// [`AgentEvent::RunFailed`] gives [`AgentError::Other`].
    ///
    /// A run that did not complete (a terminal [`AgentEvent::RunDeferred`] or
    /// [`AgentEvent::RunStopped`]) returns [`AgentError::Incomplete`] with its
    /// stop reason.
    pub async fn collect_typed<T>(mut self) -> Result<RunResult<T>, AgentError>
    where
        T: serde::de::DeserializeOwned,
    {
        use futures_util::stream::StreamExt;
        let mut events = Vec::new();
        let mut final_text = String::new();
        let mut usage = crate::TokenUsage::default();
        let mut last_call_usage: Option<crate::TokenUsage> = None;
        let mut stop_reason = crate::StopReason::Completed;
        let mut structured_err: Option<(Vec<String>, String)> = None;
        let mut failed: Option<String> = None;

        while let Some(ev) = self.events.next().await {
            match &ev {
                // See `collect`: a provider-data-only message has no text.
                AgentEvent::MessageOutput {
                    item: item @ Item::AssistantMessage { content, .. },
                } if !item.is_provider_data_only() => {
                    final_text.clear();
                    for part in content {
                        if let ContentPart::Text { text } = part {
                            final_text.push_str(text);
                        }
                    }
                }
                AgentEvent::ModelUsage { usage: u } => last_call_usage = Some(*u),
                AgentEvent::RunCompleted { usage: u } => usage = *u,
                AgentEvent::RunDeferred { calls, usage: u } => {
                    usage = *u;
                    stop_reason = crate::StopReason::Deferred {
                        calls: calls.clone(),
                    };
                }
                AgentEvent::RunStopped { reason, usage: u } => {
                    usage = *u;
                    stop_reason = crate::StopReason::Stopped {
                        reason: reason.clone(),
                    };
                }
                AgentEvent::StructuredOutputFailed {
                    schema_errors,
                    final_text: ft,
                } => {
                    structured_err = Some((schema_errors.clone(), ft.clone()));
                }
                AgentEvent::RunFailed { error } => {
                    failed = Some(error.clone());
                }
                _ => {}
            }
            events.push(ev);
        }

        if let Some(e) = self.take_session_write() {
            return Err(AgentError::Session(e));
        }
        if let Some(err_msg) = failed {
            // A typed error of the runner comes before the error of the agent.
            if let Some(err) = self.take_run_error() {
                return Err(match err {
                    RunError::Agent(e) => e,
                    RunError::SessionWrite(e) => AgentError::Session(e),
                    RunError::Other(e) => AgentError::Other(e),
                    other => AgentError::Other(anyhow::Error::new(other)),
                });
            }
            // Primary: the structured side-channel (populated post-drain).
            if let Some(err) = self.failure.as_ref().and_then(FailureSlot::take) {
                return Err(err);
            }
            // Fallback 1: reconstruct InvalidStructuredOutput from its event.
            if let Some((schema_errors, final_text)) = structured_err {
                return Err(AgentError::InvalidStructuredOutput {
                    schema_errors,
                    final_text,
                });
            }
            // Fallback 2: the opaque string.
            return Err(AgentError::Other(anyhow::anyhow!(err_msg)));
        }

        if stop_reason != crate::StopReason::Completed {
            return Err(AgentError::Incomplete { stop_reason });
        }

        let final_output = serde_json::from_str::<T>(final_text.trim()).map_err(|e| {
            AgentError::Other(anyhow::anyhow!(
                "collect_typed: failed to deserialize final output: {e}"
            ))
        })?;
        Ok(RunResult {
            final_output,
            events,
            usage,
            last_call_usage,
            stop_reason,
        })
    }
}

/// Token usage aggregated across all turns of a run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub struct TokenUsage {
    /// Prompt tokens billed for this run.
    ///
    /// `input_tokens` counts every prompt token, cached tokens included.
    /// `cached_input_tokens` (cache reads) and `cache_creation_input_tokens`
    /// (cache writes) are parts of `input_tokens`. The uncached part is
    /// `input_tokens - cached_input_tokens - cache_creation_input_tokens`.
    pub input_tokens: u64,
    /// Completion tokens billed for this run.
    pub output_tokens: u64,
    /// Tokens served from prompt cache (OpenAI prompt-caching, Anthropic
    /// prompt-caching). Counted as `input_tokens` by the provider; this
    /// field is informational.
    pub cached_input_tokens: u64,
    /// Tokens that the provider wrote to its prompt cache. A part of
    /// `input_tokens`. Zero when the provider does not report cache writes.
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    /// Reasoning tokens billed (OpenAI o-series, Anthropic extended
    /// thinking).
    pub reasoning_tokens: u64,
    /// Provider-reported total. May differ from
    /// `input_tokens + output_tokens` when the provider excludes cached or
    /// reasoning tokens from the billed total. Preserve the provider's
    /// value; do not recompute it.
    pub total_tokens: u64,
}

impl TokenUsage {
    /// Add another usage record (per-turn aggregation across a run).
    ///
    /// `total_tokens` is summed alongside the other fields rather than
    /// recomputed from them, preserving each turn's provider-reported total.
    pub fn add(&mut self, other: TokenUsage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
        self.cache_creation_input_tokens += other.cache_creation_input_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
        self.total_tokens += other.total_tokens;
    }
}

/// Errors raised by [`Runner`] methods.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RunError {
    /// The underlying agent failed.
    #[error("agent failed: {0}")]
    Agent(#[from] AgentError),

    /// The runner hit the configured maximum iteration count.
    #[error("max iterations reached")]
    MaxIterations,

    /// The run was cancelled (e.g. via [`crate::CancellationToken`]).
    #[error("cancelled")]
    Cancelled,

    /// The run exceeded its configured [`RunConfig::timeout`].
    #[error("run timed out")]
    Timeout,

    /// The resume request is invalid.
    #[error("invalid resume: {0}")]
    InvalidResume(#[from] crate::InvalidResume),

    /// A session write failed.
    ///
    /// This error does not prove that the session stored nothing. A session
    /// can store the events and then fail. For example, `CompactingSession`
    /// appends the events and then returns the error of a failed compaction.
    /// The host must read the session to see its state before it recovers.
    #[error("session write failed: {0}")]
    SessionWrite(#[source] crate::SessionError),

    /// Escape hatch.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Why a runner's control boundary aborted a run before its natural end.
///
/// A runner that wraps the agent's event stream with cancellation and/or a
/// deadline observes at most one of these. Whether it actually *wins* — that
/// is, overrides the run's own outcome — is decided by [`effective_interrupt`],
/// never by the runner on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RunInterrupt {
    /// The run's [`crate::CancellationToken`] fired.
    Cancelled,
    /// The run exceeded its [`RunConfig::timeout`].
    TimedOut,
}

impl RunInterrupt {
    /// The [`RunError`] this interrupt surfaces at the runner boundary.
    #[must_use]
    pub fn run_error(self) -> RunError {
        // No wildcard arm: `#[non_exhaustive]` does not apply inside the
        // defining crate, so a new variant breaks this match at compile time —
        // which is the point.
        match self {
            Self::Cancelled => RunError::Cancelled,
            Self::TimedOut => RunError::Timeout,
        }
    }

    /// Canonical `error` text for the terminal [`crate::AgentEvent::RunFailed`]
    /// a streaming runner synthesizes when this interrupt wins.
    ///
    /// This is the text alone. Use [`RunInterrupt::terminal_event`] when you
    /// need the whole frame — a runner should not assemble one by hand.
    #[must_use]
    pub fn terminal_message(self) -> &'static str {
        match self {
            Self::Cancelled => "run cancelled",
            Self::TimedOut => "run timed out",
        }
    }

    /// The terminal [`AgentEvent`] a streaming runner yields when this interrupt
    /// wins — see [`effective_interrupt`].
    ///
    /// Renders through [`RunInterrupt::terminal_message`], so a runner never
    /// assembles the frame itself and every runner emits identical bytes for the
    /// same interrupt. There is deliberately no second `match self` here: one
    /// wildcard-free match per rendering is what makes the `#[non_exhaustive]`
    /// compile-break guard worth anything.
    #[must_use]
    pub fn terminal_event(self) -> AgentEvent {
        AgentEvent::RunFailed {
            error: self.terminal_message().to_owned(),
        }
    }
}

/// Delegates to [`RunInterrupt::run_error`], which stays the canonical,
/// documented name for this mapping.
///
/// The `.into()` form is for runner implementations reporting an interrupt that
/// won at the control boundary:
///
/// ```
/// use paigasus_helikon_core::{effective_interrupt, RunError, RunInterrupt};
///
/// fn report(interrupt: Option<RunInterrupt>, saw_terminal: bool) -> Result<(), RunError> {
///     if let Some(i) = effective_interrupt(interrupt, saw_terminal) {
///         return Err(i.into());
///     }
///     Ok(())
/// }
///
/// // The interrupt aborted the run in-flight: it wins and converts.
/// assert!(matches!(
///     report(Some(RunInterrupt::TimedOut), false),
///     Err(RunError::Timeout)
/// ));
/// // A genuine terminal already occurred: the interrupt loses.
/// assert!(report(Some(RunInterrupt::TimedOut), true).is_ok());
/// ```
impl From<RunInterrupt> for RunError {
    fn from(interrupt: RunInterrupt) -> Self {
        interrupt.run_error()
    }
}

/// Apply the runner-boundary precedence rule: **a genuine terminal event beats
/// a late cancel/timeout.**
///
/// `interrupt` is what the runner's control boundary observed (`None` if it
/// never fired). `saw_terminal` is whether the run produced a genuine
/// terminal event — see [`crate::AgentEvent::is_terminal`]. Returns the
/// interrupt only when it *wins*: when it aborted the run in-flight, before any
/// terminal.
///
/// This is the executable form of the contract [`Runner::run`] states in prose.
/// It exists so that every `Runner` — third-party implementations especially,
/// which are its main audience — applies one shared rule instead of re-deriving
/// it. The window it closes: a cancel that fires *after* the terminal already
/// went out (during a suspending `OnRunComplete` hook, say) must not
/// retroactively turn a completed run into a cancelled one.
///
/// ```
/// use paigasus_helikon_core::{effective_interrupt, RunInterrupt};
///
/// // Aborted in-flight: the interrupt wins.
/// assert_eq!(
///     effective_interrupt(Some(RunInterrupt::Cancelled), false),
///     Some(RunInterrupt::Cancelled)
/// );
/// // A terminal already occurred: the interrupt loses.
/// assert_eq!(effective_interrupt(Some(RunInterrupt::Cancelled), true), None);
/// ```
#[must_use]
pub fn effective_interrupt(
    interrupt: Option<RunInterrupt>,
    saw_terminal: bool,
) -> Option<RunInterrupt> {
    if saw_terminal {
        None
    } else {
        interrupt
    }
}

/// Text of the user message that [`seed_conversation`] adds.
const CONTINUE_TEXT: &str = "Continue.";

/// Build the seed conversation of a run from the session history and the new input.
///
/// The result is `history` followed by `input`. When the run has no new turn
/// and the conversation would end on an assistant message, or holds no turn at
/// all, the function adds the user message "Continue." at the end. Providers
/// need a conversation that ends with a user message.
///
/// The function adds the message when all of these are true:
///
/// 1. `input` has no turn item. A turn item is any item except an
///    [`Item::System`] and except a user message whose parts are all blank text.
/// 2. The combined list is not empty.
/// 3. The last turn item of the combined list is an [`Item::AssistantMessage`],
///    or the combined list has no turn item.
///
/// The session does not store the added message. A runner must build its seed
/// conversation with this function, and must not build `history ++ input`
/// itself.
///
/// ```
/// use paigasus_helikon_core::{seed_conversation, ContentPart, Item};
///
/// let answer = Item::AssistantMessage {
///     content: vec![ContentPart::Text { text: "Done.".into() }],
///     agent: None,
/// };
/// let seed = seed_conversation(vec![answer], vec![]);
/// assert_eq!(seed.len(), 2);
/// assert!(matches!(seed[1], Item::UserMessage { .. }));
/// ```
#[must_use]
pub fn seed_conversation(history: Vec<Item>, input: Vec<Item>) -> Vec<Item> {
    fn is_turn_item(item: &Item) -> bool {
        match item {
            Item::System { .. } => false,
            Item::UserMessage { content } => !content
                .iter()
                .all(|part| matches!(part, ContentPart::Text { text } if text.trim().is_empty())),
            _ => true,
        }
    }

    let input_has_turn = input.iter().any(is_turn_item);
    let mut conversation = history;
    conversation.extend(input);
    if input_has_turn || conversation.is_empty() {
        return conversation;
    }
    let ends_on_assistant = match conversation.iter().rev().find(|item| is_turn_item(item)) {
        Some(last) => matches!(last, Item::AssistantMessage { .. }),
        None => true,
    };
    if ends_on_assistant {
        tracing::debug!(
            target: "paigasus::core::runner",
            "added a continue message: the history ends with an assistant message or holds no turn"
        );
        conversation.push(Item::UserMessage {
            content: vec![ContentPart::Text {
                text: CONTINUE_TEXT.into(),
            }],
        });
    }
    conversation
}

#[cfg(test)]
mod seed_tests {
    use super::*;

    fn text(t: &str) -> Vec<ContentPart> {
        vec![ContentPart::Text { text: t.into() }]
    }
    fn user(t: &str) -> Item {
        Item::UserMessage { content: text(t) }
    }
    fn asst(t: &str) -> Item {
        Item::AssistantMessage {
            content: text(t),
            agent: None,
        }
    }
    fn sys(t: &str) -> Item {
        Item::System { content: text(t) }
    }
    fn cont() -> Item {
        user("Continue.")
    }
    fn call(id: &str) -> Item {
        Item::ToolCall {
            call_id: id.into(),
            name: "t".into(),
            args: serde_json::json!({}),
        }
    }
    fn result(id: &str) -> Item {
        Item::ToolResult {
            call_id: id.into(),
            content: text("ok"),
        }
    }
    // `Item` has no `PartialEq`: compare through the JSON form.
    fn json(items: &[Item]) -> serde_json::Value {
        serde_json::to_value(items).unwrap()
    }
    fn assert_seed(history: Vec<Item>, input: Vec<Item>, expected: Vec<Item>) {
        assert_eq!(json(&seed_conversation(history, input)), json(&expected));
    }

    #[test]
    fn empty_gives_empty() {
        assert!(seed_conversation(vec![], vec![]).is_empty());
    }

    #[test]
    fn history_ending_with_user_is_unchanged() {
        assert_seed(vec![user("q")], vec![], vec![user("q")]);
    }

    #[test]
    fn history_ending_with_tool_call_or_result_is_unchanged() {
        let a = vec![user("q"), call("c1")];
        assert_seed(a.clone(), vec![], a);
        let b = vec![user("q"), call("c1"), result("c1")];
        assert_seed(b.clone(), vec![], b);
    }

    #[test]
    fn assistant_history_gets_continue() {
        assert_seed(
            vec![user("q"), asst("a")],
            vec![],
            vec![user("q"), asst("a"), cont()],
        );
    }

    #[test]
    fn trailing_system_items_are_skipped() {
        assert_seed(
            vec![sys("i"), user("q"), asst("a"), sys("x")],
            vec![],
            vec![sys("i"), user("q"), asst("a"), sys("x"), cont()],
        );
    }

    #[test]
    fn summary_only_history_gets_continue() {
        assert_seed(vec![sys("summary")], vec![], vec![sys("summary"), cont()]);
    }

    #[test]
    fn reasoning_only_assistant_gets_continue() {
        let r = Item::AssistantMessage {
            content: vec![ContentPart::Reasoning { text: "r".into() }],
            agent: None,
        };
        assert_seed(
            vec![user("q"), r.clone()],
            vec![],
            vec![user("q"), r, cont()],
        );
    }

    #[test]
    fn empty_content_user_input_counts_as_no_input() {
        assert_seed(
            vec![user("q"), asst("a")],
            vec![Item::UserMessage { content: vec![] }],
            vec![
                user("q"),
                asst("a"),
                Item::UserMessage { content: vec![] },
                cont(),
            ],
        );
    }

    #[test]
    fn user_input_gets_no_continue() {
        assert_seed(
            vec![user("q"), asst("a")],
            vec![user("n")],
            vec![user("q"), asst("a"), user("n")],
        );
    }

    #[test]
    fn prefill_input_is_unchanged() {
        assert_seed(
            vec![user("q")],
            vec![asst("pre")],
            vec![user("q"), asst("pre")],
        );
    }

    #[test]
    fn system_only_input_counts_as_no_input() {
        assert_seed(
            vec![user("q"), asst("a")],
            vec![sys("s")],
            vec![user("q"), asst("a"), sys("s"), cont()],
        );
    }

    #[test]
    fn blank_user_input_counts_as_no_input() {
        assert_seed(
            vec![user("q"), asst("a")],
            vec![user("  ")],
            vec![user("q"), asst("a"), user("  "), cont()],
        );
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;
    use crate::{CancellationToken, HookRegistry, MemorySession, Session, TracerHandle};
    use std::sync::{Arc, Mutex};

    // Runner that records how many input messages its run/run_streamed saw.
    #[derive(Default)]
    struct CapturingRunner {
        last_len: Arc<Mutex<Option<usize>>>,
    }

    #[async_trait]
    impl Runner<()> for CapturingRunner {
        async fn run(
            &self,
            _agent: &(dyn Agent<()> + '_),
            _ctx: RunContext<()>,
            input: AgentInput,
            _config: RunConfig,
        ) -> Result<RunResult, RunError> {
            *self.last_len.lock().unwrap() = Some(input.messages.len());
            Ok(RunResult::default())
        }
        async fn run_streamed(
            &self,
            _agent: &(dyn Agent<()> + '_),
            _ctx: RunContext<()>,
            input: AgentInput,
            _config: RunConfig,
        ) -> Result<RunResultStreaming, RunError> {
            *self.last_len.lock().unwrap() = Some(input.messages.len());
            let s: futures_core::stream::BoxStream<'static, AgentEvent> =
                Box::pin(futures_util::stream::empty());
            Ok(RunResultStreaming::new(s))
        }
    }

    struct DummyAgent;
    #[async_trait]
    impl Agent<()> for DummyAgent {
        fn name(&self) -> &str {
            "dummy"
        }
        fn description(&self) -> &str {
            "dummy"
        }
        async fn run(
            &self,
            _ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<futures_core::stream::BoxStream<'static, AgentEvent>, AgentError> {
            Ok(Box::pin(futures_util::stream::empty()))
        }
    }

    fn ctx() -> RunContext<()> {
        RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
    }

    #[tokio::test]
    async fn resume_delegates_to_run_with_empty_input() {
        let r = CapturingRunner::default();
        r.resume(&DummyAgent, ctx(), RunConfig::default())
            .await
            .unwrap();
        assert_eq!(*r.last_len.lock().unwrap(), Some(0));
    }

    #[tokio::test]
    async fn resume_streamed_delegates_with_empty_input() {
        let r = CapturingRunner::default();
        let _ = r
            .resume_streamed(&DummyAgent, ctx(), RunConfig::default())
            .await
            .unwrap();
        assert_eq!(*r.last_len.lock().unwrap(), Some(0));
    }
}

#[cfg(test)]
mod runconfig_tests {
    use super::*;

    #[test]
    fn run_error_timeout_displays() {
        assert_eq!(RunError::Timeout.to_string(), "run timed out");
    }

    #[test]
    fn run_config_defaults_and_builders() {
        let c = RunConfig::default();
        assert_eq!(c.max_turns, 16);
        assert!(c.timeout.is_none());
        assert!(c.parallel_tool_call_limit.is_none());
        assert_eq!(c.max_agent_depth, 8);

        let c = RunConfig::new()
            .with_timeout(std::time::Duration::from_secs(5))
            .with_parallel_tool_call_limit(std::num::NonZeroUsize::new(3).unwrap());
        assert_eq!(c.timeout, Some(std::time::Duration::from_secs(5)));
        assert_eq!(c.parallel_tool_call_limit, std::num::NonZeroUsize::new(3));

        let c = RunConfig::new().with_max_agent_depth(3);
        assert_eq!(c.max_agent_depth, 3);
    }
}

#[cfg(test)]
mod interrupt_tests {
    use super::*;

    /// The complete truth table for the precedence rule:
    /// `{None, Cancelled, TimedOut} × {saw_terminal, !saw_terminal}`.
    #[test]
    fn interrupt_wins_only_when_no_terminal_was_seen() {
        assert_eq!(effective_interrupt(None, false), None);
        assert_eq!(effective_interrupt(None, true), None);

        assert_eq!(
            effective_interrupt(Some(RunInterrupt::Cancelled), false),
            Some(RunInterrupt::Cancelled),
            "a cancel that aborted the run in-flight must win"
        );
        assert_eq!(
            effective_interrupt(Some(RunInterrupt::Cancelled), true),
            None,
            "a genuine terminal must beat a late cancel"
        );

        assert_eq!(
            effective_interrupt(Some(RunInterrupt::TimedOut), false),
            Some(RunInterrupt::TimedOut),
            "a deadline that aborted the run in-flight must win"
        );
        assert_eq!(
            effective_interrupt(Some(RunInterrupt::TimedOut), true),
            None,
            "a genuine terminal must beat a late timeout"
        );
    }

    #[test]
    fn run_error_rendering() {
        assert!(matches!(
            RunInterrupt::Cancelled.run_error(),
            RunError::Cancelled
        ));
        assert!(matches!(
            RunInterrupt::TimedOut.run_error(),
            RunError::Timeout
        ));
    }

    #[test]
    fn terminal_message_rendering() {
        assert_eq!(RunInterrupt::Cancelled.terminal_message(), "run cancelled");
        assert_eq!(RunInterrupt::TimedOut.terminal_message(), "run timed out");
    }

    /// `terminal_message` and `RunError`'s `Display` deliberately do NOT agree
    /// on every variant: `TimedOut` renders identically through both, while
    /// `Cancelled` is `"run cancelled"` here versus `RunError::Cancelled`'s
    /// `"cancelled"`. Pin both facts, so a future edit to either rendering has
    /// to confront the asymmetry rather than assume it away.
    #[test]
    fn terminal_message_versus_run_error_display() {
        assert_eq!(
            RunInterrupt::TimedOut.terminal_message(),
            RunError::Timeout.to_string(),
            "TimedOut must render identically through both paths"
        );
        assert_ne!(
            RunInterrupt::Cancelled.terminal_message(),
            RunError::Cancelled.to_string(),
            "Cancelled deliberately differs: the synthesized terminal frame says \
             \"run cancelled\", RunError's Display says \"cancelled\""
        );
    }

    /// Every [`RunInterrupt`] variant, as the shared fixture for the tests
    /// below. Mirrors `agent.rs`'s `terminal_tests::every_variant`.
    ///
    /// `_exhaustive`'s `match` is deliberately wildcard-free: `#[non_exhaustive]`
    /// has no effect inside the defining crate, so adding a variant fails to
    /// compile *here* — one place — until someone makes an explicit decision.
    /// It cannot by itself force the new variant into the returned vec; that is
    /// what `every_interrupt_covers_the_whole_enum` is the second nudge for.
    fn every_interrupt() -> Vec<RunInterrupt> {
        fn _exhaustive(i: RunInterrupt) {
            match i {
                RunInterrupt::Cancelled | RunInterrupt::TimedOut => {}
            }
        }
        vec![RunInterrupt::Cancelled, RunInterrupt::TimedOut]
    }

    #[test]
    fn every_interrupt_covers_the_whole_enum() {
        // Distinct discriminants, not length: a plain count would also pass for
        // two copies of the same variant.
        let discriminants: std::collections::HashSet<_> = every_interrupt()
            .iter()
            .map(std::mem::discriminant)
            .collect();
        assert_eq!(
            discriminants.len(),
            2,
            "every_interrupt() must construct one instance of each distinct RunInterrupt variant"
        );
    }

    /// `terminal_event` must agree with `terminal_message` by construction.
    /// Asserted against the accessor, never a restated literal — the literals
    /// are already pinned by `terminal_message_rendering`.
    #[test]
    fn terminal_event_agrees_with_terminal_message() {
        for i in every_interrupt() {
            match i.terminal_event() {
                AgentEvent::RunFailed { error } => {
                    assert_eq!(error, i.terminal_message());
                }
                other => panic!("{i:?}: terminal_event must be RunFailed, got {other:?}"),
            }
        }
    }

    /// The synthesized frame must be classified terminal by the very predicate
    /// runners use to compute `saw_terminal` for [`effective_interrupt`].
    #[test]
    fn terminal_event_is_terminal() {
        for i in every_interrupt() {
            assert!(
                i.terminal_event().is_terminal(),
                "{i:?}: the synthesized frame must satisfy AgentEvent::is_terminal"
            );
        }
    }

    /// `From` must delegate to `run_error`, not re-derive the mapping.
    ///
    /// `RunError` is not `PartialEq` (its `Agent`/`Other` payloads are not), and
    /// `Display` would compare rendered text rather than the mapping — so compare
    /// discriminants, which is exactly what the delegation is responsible for.
    #[test]
    fn from_delegates_to_run_error() {
        for i in every_interrupt() {
            assert_eq!(
                std::mem::discriminant(&RunError::from(i)),
                std::mem::discriminant(&i.run_error()),
                "{i:?}: From must agree with run_error"
            );
        }
    }
}

#[cfg(test)]
mod deferral_result_tests {
    use super::*;
    use crate::{InvalidResume, PendingToolCall, SessionError, StopReason};

    fn call() -> PendingToolCall {
        PendingToolCall::new("d1", "c1", "pay", serde_json::json!({}), "Pay?", vec![])
    }

    fn assistant(text: &str) -> AgentEvent {
        AgentEvent::MessageOutput {
            item: crate::Item::AssistantMessage {
                content: vec![crate::ContentPart::Text { text: text.into() }],
                agent: None,
            },
        }
    }

    fn streaming(events: Vec<AgentEvent>) -> RunResultStreaming {
        RunResultStreaming::new(Box::pin(futures_util::stream::iter(events)))
    }

    #[tokio::test]
    async fn collect_maps_run_deferred_to_ok_with_stop_reason() {
        let c = call();
        let usage = TokenUsage {
            input_tokens: 5,
            ..Default::default()
        };
        let r = streaming(vec![
            assistant("asking"),
            AgentEvent::RunDeferred {
                calls: vec![c.clone()],
                usage,
            },
        ])
        .collect()
        .await
        .expect("a deferred run is Ok");
        assert_eq!(r.final_output, "asking");
        assert_eq!(r.usage.input_tokens, 5);
        assert_eq!(r.stop_reason, StopReason::Deferred { calls: vec![c] });
    }

    #[tokio::test]
    async fn collect_without_terminal_is_completed() {
        let r = streaming(vec![assistant("hi")]).collect().await.unwrap();
        assert_eq!(r.stop_reason, StopReason::Completed);
    }

    #[test]
    fn parse_final_copies_stop_reason() {
        let r = RunResult {
            final_output: "1".to_owned(),
            stop_reason: StopReason::Deferred {
                calls: vec![call()],
            },
            ..Default::default()
        };
        let typed = r.parse_final::<u32>().unwrap();
        assert_eq!(typed.final_output, 1);
        assert!(matches!(typed.stop_reason, StopReason::Deferred { .. }));
    }

    #[test]
    fn run_error_new_variants_render() {
        assert_eq!(
            RunError::from(InvalidResume::NoOpenDeferrals).to_string(),
            "invalid resume: the session has no open deferred tool calls"
        );
        assert!(RunError::SessionWrite(SessionError::Unavailable)
            .to_string()
            .starts_with("session write failed: "));
    }

    #[tokio::test]
    async fn collect_returns_a_recorded_session_write_before_the_agent_error() {
        let failure = FailureSlot::new();
        failure.set(AgentError::Other(anyhow::anyhow!("agent broke")));
        let slot = SessionWriteSlot::new();
        slot.set(SessionError::Unavailable);
        let r = RunResultStreaming::with_failure(
            Box::pin(futures_util::stream::iter(vec![AgentEvent::RunFailed {
                error: "session write failed: session backend unavailable".to_owned(),
            }])),
            failure,
        )
        .with_session_write(slot)
        .collect()
        .await;
        assert!(
            matches!(r, Err(RunError::SessionWrite(SessionError::Unavailable))),
            "{r:?}"
        );
    }

    #[derive(Debug, thiserror::Error)]
    #[error("marker")]
    struct Marker;

    /// A failed run with `err` in the run-error slot and an agent failure.
    fn failed_with(err: RunError) -> RunResultStreaming {
        let slot = RunErrorSlot::new();
        slot.set(err);
        let failure = FailureSlot::new();
        failure.set(AgentError::Other(anyhow::anyhow!("agent broke")));
        RunResultStreaming::with_failure(
            Box::pin(futures_util::stream::iter(vec![AgentEvent::RunFailed {
                error: "text".to_owned(),
            }])),
            failure,
        )
        .with_run_error(slot)
    }

    #[tokio::test]
    async fn collect_returns_a_recorded_run_error_unchanged() {
        let r = failed_with(RunError::Other(anyhow::Error::new(Marker)))
            .collect()
            .await;
        match r {
            Err(RunError::Other(e)) => assert!(e.is::<Marker>(), "{e:?}"),
            other => panic!("expected RunError::Other(Marker), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn collect_typed_unwraps_a_recorded_run_error() {
        async fn typed(err: RunError) -> AgentError {
            failed_with(err)
                .collect_typed::<String>()
                .await
                .expect_err("the run failed")
        }

        match typed(RunError::Other(anyhow::Error::new(Marker))).await {
            AgentError::Other(e) => assert!(e.is::<Marker>(), "{e:?}"),
            other => panic!("expected AgentError::Other(Marker), got {other:?}"),
        }
        match typed(RunError::Agent(AgentError::MaxTurnsExceeded(3))).await {
            AgentError::MaxTurnsExceeded(3) => {}
            other => panic!("expected MaxTurnsExceeded(3), got {other:?}"),
        }
        match typed(RunError::SessionWrite(SessionError::Unavailable)).await {
            AgentError::Session(SessionError::Unavailable) => {}
            other => panic!("expected AgentError::Session(Unavailable), got {other:?}"),
        }
        match typed(RunError::Timeout).await {
            AgentError::Other(e) => assert!(
                matches!(e.downcast_ref::<RunError>(), Some(RunError::Timeout)),
                "{e:?}"
            ),
            other => panic!("expected AgentError::Other(Timeout), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_lost_session_write_wins_over_a_run_error() {
        let slot = SessionWriteSlot::new();
        slot.set(SessionError::Unavailable);
        let r = failed_with(RunError::Timeout)
            .with_session_write(slot)
            .collect()
            .await;
        assert!(
            matches!(r, Err(RunError::SessionWrite(SessionError::Unavailable))),
            "{r:?}"
        );
    }

    #[tokio::test]
    async fn a_run_error_wins_over_a_structured_output_failure() {
        let slot = RunErrorSlot::new();
        slot.set(RunError::Other(anyhow::Error::new(Marker)));
        let r = streaming(vec![
            AgentEvent::StructuredOutputFailed {
                schema_errors: vec!["bad".to_owned()],
                final_text: "{}".to_owned(),
            },
            AgentEvent::RunFailed {
                error: "text".to_owned(),
            },
        ])
        .with_run_error(slot)
        .collect_typed::<String>()
        .await;
        match r {
            Err(AgentError::Other(e)) => assert!(e.is::<Marker>(), "{e:?}"),
            other => panic!("expected AgentError::Other(Marker), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_run_error_without_run_failed_is_ignored() {
        let slot = RunErrorSlot::new();
        slot.set(RunError::Timeout);
        let r = streaming(vec![assistant("hi")])
            .with_run_error(slot)
            .collect()
            .await
            .expect("ok");
        assert_eq!(r.final_output, "hi");
    }

    #[tokio::test]
    async fn an_empty_run_error_slot_changes_nothing() {
        let failure = FailureSlot::new();
        failure.set(AgentError::Other(anyhow::anyhow!("agent broke")));
        let r = RunResultStreaming::with_failure(
            Box::pin(futures_util::stream::iter(vec![AgentEvent::RunFailed {
                error: "text".to_owned(),
            }])),
            failure,
        )
        .with_run_error(RunErrorSlot::new())
        .collect()
        .await;
        assert!(matches!(r, Err(RunError::Agent(_))), "{r:?}");
    }

    #[tokio::test]
    async fn collect_typed_reports_a_recorded_session_write() {
        let slot = SessionWriteSlot::new();
        slot.set(SessionError::Unavailable);
        let r = streaming(vec![AgentEvent::RunFailed {
            error: "x".to_owned(),
        }])
        .with_session_write(slot)
        .collect_typed::<String>()
        .await;
        match r {
            Err(AgentError::Session(SessionError::Unavailable)) => {}
            other => panic!("expected AgentError::Session(Unavailable), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn collect_without_a_recorded_session_write_is_unchanged() {
        let r = streaming(vec![assistant("hi")])
            .with_session_write(SessionWriteSlot::new())
            .collect()
            .await
            .expect("ok");
        assert_eq!(r.final_output, "hi");
    }

    #[tokio::test]
    async fn collect_typed_skips_provider_data_only_message() {
        #[derive(Debug, serde::Deserialize)]
        struct Out {
            ok: bool,
        }
        let data = AgentEvent::MessageOutput {
            item: crate::Item::AssistantMessage {
                content: vec![crate::ContentPart::ProviderData {
                    provider: "gemini".to_owned(),
                    call_id: Some("call_1".to_owned()),
                    data: serde_json::json!({ "index": 0 }),
                }],
                agent: None,
            },
        };
        let r = streaming(vec![
            assistant("{\"ok\":true}"),
            data,
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ])
        .collect_typed::<Out>()
        .await
        .expect("typed output parses");
        assert!(r.final_output.ok);
    }
}
